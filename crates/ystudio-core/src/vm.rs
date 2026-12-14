//! The Hyper-V test virtual machine that live install tests run in.
//!
//! A Windows 11 VM is built once from volume-license media the user provides,
//! brought up to date, and saved as the [`CLEAN_CHECKPOINT`]. Every live test
//! restores that checkpoint first, so each recipe installs on a clean machine
//! and nothing it does reaches this computer. Maintenance installs Windows
//! updates and replaces the checkpoint.
//!
//! Every Hyper-V operation needs administrator rights, so the Studio performs
//! them through its elevated worker (see `elevation`), one UAC prompt per run.
//! What is here runs unelevated: the settings, the record of the built VM
//! ([`VmState`], written by the worker after a build or maintenance), which
//! machine a live test uses ([`default_target`]), and a read-only check of this
//! computer ([`check_spec`]).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::process::ProcessSpec;
pub use crate::tenant::{Check, CheckLevel};

pub mod iso;

pub const CHECK_SCRIPT: &str = include_str!("vm/check.ps1");
const CHECK_FILE: &str = "Studio-VmCheck.ps1";
/// The checkpoint every live test starts from.
pub const CLEAN_CHECKPOINT: &str = "YDS-Clean";
/// Windows 11's own minimums.
pub const MIN_CPUS: u32 = 2;
pub const MIN_MEMORY_GB: u32 = 4;
pub const MIN_DISK_GB: u32 = 64;

/// How the test VM is built and used. Nothing here touches Hyper-V until the
/// user builds the VM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VmSettings {
    /// Live tests use the VM once it is ready. Off: the VM is a per-run choice
    /// and tests run on this computer unless the user picks it.
    pub prefer: bool,
    /// The Hyper-V name of the VM.
    pub name: String,
    /// The Windows 11 volume-license ISO the VM is built from.
    pub media: Option<PathBuf>,
    /// The image the VM is built from, by its name in the ISO: volume-license
    /// media carries several editions.
    pub edition: String,
    /// Where the VM's configuration and virtual disk are kept.
    pub folder: PathBuf,
    pub cpus: u32,
    pub memory_gb: u32,
    /// The virtual disk's maximum size; it is dynamically expanding.
    pub disk_gb: u32,
    /// The internal switch the VM reaches the internet through, by NAT.
    pub switch_name: String,
    /// The NAT network, in CIDR notation. It must not overlap a network this computer uses.
    pub nat_prefix: String,
    /// After a failed test, keep a checkpoint of the VM as the test left it.
    pub keep_failed: bool,
    /// Suggest maintenance when the clean checkpoint is older than this.
    pub stale_days: u32,
}

impl Default for VmSettings {
    fn default() -> Self {
        Self {
            prefer: true,
            name: "YDS-Test".into(),
            media: None,
            edition: DEFAULT_EDITION.into(),
            folder: default_folder(),
            cpus: 4,
            memory_gb: 8,
            disk_gb: 80,
            switch_name: "YDS-NAT".into(),
            nat_prefix: "192.168.250.0/24".into(),
            keep_failed: false,
            stale_days: 7,
        }
    }
}

/// `%ProgramData%\YardstickStudio\VMs`.
pub fn default_folder() -> PathBuf {
    std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")).join("YardstickStudio").join("VMs")
}

impl VmSettings {
    /// What is wrong with these settings, for the user. Empty when they can be used.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = name_problem(&self.name) {
            out.push(p);
        }
        if let Some(p) = name_problem(&self.switch_name).map(|p| p.replace("VM name", "switch name")) {
            out.push(p);
        }
        match &self.media {
            None => out.push("Choose the Windows 11 ISO the VM is built from.".into()),
            Some(m) if !m.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso")) => out.push(format!("'{}' is not an ISO file.", m.display())),
            Some(_) => {}
        }
        if self.edition.trim().is_empty() {
            out.push("Choose the Windows edition the VM is built from.".into());
        }
        if !self.folder.is_absolute() {
            out.push("The VM folder must be a full path, such as C:\\ProgramData\\YardstickStudio\\VMs.".into());
        }
        if self.cpus < MIN_CPUS {
            out.push(format!("Windows 11 needs at least {MIN_CPUS} processors."));
        }
        if self.memory_gb < MIN_MEMORY_GB {
            out.push(format!("Windows 11 needs at least {MIN_MEMORY_GB} GB of memory."));
        }
        if self.disk_gb < MIN_DISK_GB {
            out.push(format!("Windows 11 needs a disk of at least {MIN_DISK_GB} GB."));
        }
        if let Err(e) = parse_prefix(&self.nat_prefix) {
            out.push(e);
        }
        out
    }
}

/// Hyper-V accepts more, but these names also become file and adapter names.
fn name_problem(name: &str) -> Option<String> {
    let ok = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (!ok).then(|| format!("The VM name '{name}' may use only letters, digits, '-' and '_' (up to 64 characters)."))
}

/// A private IPv4 network in CIDR notation, `/16` to `/29`: (address, prefix length).
pub fn parse_prefix(cidr: &str) -> Result<([u8; 4], u8), String> {
    let bad = || format!("'{cidr}' is not a private network such as 192.168.250.0/24.");
    let (addr, len) = cidr.trim().split_once('/').ok_or_else(bad)?;
    let len: u8 = len.parse().map_err(|_| bad())?;
    let parts: Vec<u8> = addr.split('.').map(|p| p.parse::<u8>()).collect::<Result<_, _>>().map_err(|_| bad())?;
    let [a, b, c, d] = parts[..] else { return Err(bad()) };
    let private = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
    if !private || !(16..=29).contains(&len) {
        return Err(bad());
    }
    let host_bits = u32::from_be_bytes([a, b, c, d]) & (u32::MAX >> len);
    if host_bits != 0 {
        return Err(format!("'{cidr}' has host bits set; the network address is {}.", network_of([a, b, c, d], len)));
    }
    Ok(([a, b, c, d], len))
}

fn network_of(addr: [u8; 4], len: u8) -> String {
    let n = u32::from_be_bytes(addr) & !(u32::MAX >> len);
    let [a, b, c, d] = n.to_be_bytes();
    format!("{a}.{b}.{c}.{d}/{len}")
}

/// What the worker recorded about the VM it built, in
/// `%APPDATA%\YardstickStudio\vm\state.json`. Missing until a build finishes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct VmState {
    pub vm_name: String,
    /// Hyper-V's id for the VM, so a renamed or replaced VM is noticed.
    pub vm_id: String,
    /// The checkpoint tests start from.
    pub checkpoint: String,
    /// When that checkpoint was taken, in seconds since 1970 (UTC).
    pub checkpoint_unix: u64,
    /// The guest's Windows build, such as `26200.7171`.
    pub os_build: String,
    pub edition: String,
}

impl VmState {
    pub fn default_path() -> PathBuf {
        work_dir().join("state.json")
    }

    /// `None` when no VM has been built (or the record is unreadable).
    pub fn load_from(path: &Path) -> Option<Self> {
        crate::read_text(path).ok().and_then(|t| serde_json::from_str(&t).ok())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Built, with a clean checkpoint, and still the VM the settings name.
    pub fn ready(&self, settings: &VmSettings) -> bool {
        !self.vm_id.is_empty() && self.checkpoint == CLEAN_CHECKPOINT && self.checkpoint_unix > 0 && self.vm_name.eq_ignore_ascii_case(&settings.name)
    }

    /// Whole days since the clean checkpoint was taken.
    pub fn age_days(&self, now: SystemTime) -> u64 {
        let now = now.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        now.saturating_sub(self.checkpoint_unix) / 86_400
    }

    /// The checkpoint is older than the settings allow, so maintenance is due.
    pub fn stale(&self, settings: &VmSettings, now: SystemTime) -> bool {
        settings.stale_days > 0 && self.age_days(now) >= u64::from(settings.stale_days)
    }

    /// The checkpoint's time, UTC.
    pub fn checkpoint_time(&self) -> String {
        crate::intake::utc_timestamp(UNIX_EPOCH + std::time::Duration::from_secs(self.checkpoint_unix))
    }
}

/// Where a live install test runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestTarget {
    ThisComputer,
    Vm,
}

/// Which machine a live test uses unless the user picks the other one: the VM
/// once it is ready, if the settings prefer it.
pub fn default_target(settings: &VmSettings, state: Option<&VmState>) -> TestTarget {
    match state {
        Some(s) if settings.prefer && s.ready(settings) => TestTarget::Vm,
        _ => TestTarget::ThisComputer,
    }
}

/// `%APPDATA%\YardstickStudio\vm`: the VM record and the check's files.
pub fn work_dir() -> PathBuf {
    crate::settings::Settings::default_path().parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir).join("vm")
}

/// A prepared check: the process and the file it writes its report to.
pub struct CheckRun {
    pub spec: ProcessSpec,
    pub result: PathBuf,
}

/// Builds the read-only check of this computer: Hyper-V, rights, processors,
/// memory, disk space, the media and the NAT network. It runs unelevated and
/// changes nothing. `dir` receives the script, its input and its result.
pub fn check_spec(settings: &VmSettings, pwsh: &Path, dir: &Path) -> Result<CheckRun> {
    let dir = dir.join("check");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(CHECK_FILE);
    let input = dir.join("input.json");
    let result = dir.join("result.json");
    let _ = std::fs::remove_file(&result);
    std::fs::write(&script, CHECK_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let payload = serde_json::json!({
        "name": settings.name,
        "media": settings.media.as_ref().map(|m| m.to_string_lossy().into_owned()).unwrap_or_default(),
        "folder": settings.folder.to_string_lossy(),
        "cpus": settings.cpus,
        "memoryGb": settings.memory_gb,
        "diskGb": settings.disk_gb,
        "switchName": settings.switch_name,
        "natPrefix": settings.nat_prefix,
    });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    let spec = ProcessSpec::new("Test VM check", pwsh, &dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .args(["-ResultPath"])
        .arg(result.to_string_lossy())
        .env("NO_COLOR", "1");
    Ok(CheckRun { spec, result })
}

/// This computer, as the check saw it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HostInfo {
    pub os: String,
    pub logical_processors: u32,
    pub free_memory_gb: f64,
    pub free_disk_gb: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CheckReport {
    pub ok: bool,
    pub host: HostInfo,
    pub checks: Vec<Check>,
}

impl CheckReport {
    pub fn read(path: &Path) -> Result<Self> {
        let text = crate::read_text(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).context("the VM check wrote an unreadable report")
    }

    /// The VM can be built here: the check finished and nothing failed.
    pub fn passed(&self) -> bool {
        self.ok && !self.checks.iter().any(|c| c.level == CheckLevel::Fail)
    }

    pub fn summary(&self) -> String {
        match self.checks.iter().find(|c| c.level == CheckLevel::Fail) {
            Some(f) => f.detail.clone(),
            None if self.ok => "This computer can run the test VM.".into(),
            None => "The check did not finish.".into(),
        }
    }
}

pub const BUILD_SCRIPT: &str = include_str!("vm/build.ps1");
const BUILD_FILE: &str = "Studio-VmBuild.ps1";
/// The edition chosen until the user picks another: Intune's policies all apply to it.
pub const DEFAULT_EDITION: &str = "Windows 11 Enterprise";
/// The line a VM script ends with: this prefix, then its result as JSON.
pub const RESULT_PREFIX: &str = "YDS-RESULT ";

/// `%ProgramData%\YardstickStudio\Worker`: where the elevated worker keeps the
/// scripts it runs and the VM's credential. Locked to SYSTEM and Administrators
/// by [`secure_dir`], so an unelevated process cannot swap a script between the
/// worker writing it and running it.
pub fn worker_dir() -> PathBuf {
    default_folder().parent().map(Path::to_path_buf).unwrap_or_else(default_folder).join("Worker")
}

/// The guest administrator's credential (DPAPI, this user only), in `worker_dir`.
pub fn credential_path(worker_dir: &Path, vm_name: &str) -> PathBuf {
    worker_dir.join(format!("{vm_name}-credential.xml"))
}

/// The guest's computer name: the VM name cut to NetBIOS's 15 characters, without `_`.
pub fn computer_name(vm_name: &str) -> String {
    let name: String = vm_name.chars().map(|c| if c == '_' { '-' } else { c }).take(15).collect();
    let name = name.trim_matches('-');
    if name.is_empty() { "YDS-TEST".into() } else { name.to_string() }
}

/// Windows PowerShell 5.1, which the VM scripts use: its DISM and Hyper-V
/// modules are the ones Windows ships.
pub fn windows_powershell() -> PathBuf {
    system32().join(r"WindowsPowerShell\v1.0\powershell.exe")
}

fn system32() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("System32")
}

/// Builds the elevated command that builds the VM. Only the elevated worker
/// calls this, with `dir` inside a [`secure_dir`]; the script and its input are
/// written there. Refuses settings that cannot be used.
/// `replace_id` is the recorded VM's Hyper-V id when this is a rebuild: the
/// script removes that VM (and only that one) first.
pub fn build_spec(settings: &VmSettings, dir: &Path, credential: &Path, replace_id: Option<&str>) -> Result<ProcessSpec> {
    ensure_usable(settings, "build the test VM")?;
    let media = settings.media.as_deref().unwrap_or(Path::new(""));
    if !media.is_file() {
        bail!("The Windows media '{}' was not found.", media.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(BUILD_FILE);
    let input = dir.join("input.json");
    std::fs::write(&script, BUILD_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let payload = serde_json::json!({
        "name": settings.name,
        "computerName": computer_name(&settings.name),
        "media": media.to_string_lossy(),
        "edition": settings.edition.trim(),
        "folder": settings.folder.to_string_lossy(),
        "cpus": settings.cpus,
        "memoryGb": settings.memory_gb,
        "diskGb": settings.disk_gb,
        "switchName": settings.switch_name,
        "natPrefix": settings.nat_prefix.trim(),
        "credentialPath": credential.to_string_lossy(),
        "replaceId": replace_id.unwrap_or_default(),
    });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    Ok(ProcessSpec::new(format!("Build test VM {}", settings.name), windows_powershell(), dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .env("NO_COLOR", "1"))
}

pub const TEST_SCRIPT: &str = include_str!("vm/test.ps1");
const TEST_FILE: &str = "Studio-VmTest.ps1";
/// The line the test script prints when it saved the clean checkpoint again, then the Unix time.
pub const CHECKPOINT_PREFIX: &str = "YDS-CHECKPOINT ";

/// A live install test in the VM: what the test script is given. Built and
/// checked by [`test_input`], in the Studio for an early refusal and again in
/// the elevated worker, which trusts nothing the Studio sends.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestInput {
    pub name: String,
    /// The workspace copied into the guest.
    pub workspace: PathBuf,
    /// The recipe, relative to the workspace.
    pub recipe: String,
    /// Passed to `Invoke-RecipeInstallTest.ps1` after the script's own.
    pub harness_args: Vec<String>,
    /// The recipe's staged media in the software dropbox, for a manualDownload recipe.
    pub dropbox_source: Option<PathBuf>,
    pub dropbox_folder: String,
    /// Where the run's results are copied: the workspace's `_install-tests`.
    pub results_root: PathBuf,
    pub keep_failed: bool,
    /// `installExperience: user`: the test runs as the VM's signed-in standard
    /// user, unelevated; otherwise as SYSTEM.
    pub user_scope: bool,
}

/// Checks a VM test request and works out what the test script needs. Refuses a
/// production workspace, a recipe outside the workspace, a dry run (those stay
/// on this computer) and `-Force` (the VM is clean, so it is never needed).
pub fn test_input(settings: &VmSettings, ws: &crate::workspace::Workspace, recipe: &Path, options: &crate::harness::InstallTestOptions) -> Result<TestInput> {
    if let Some(p) = name_problem(&settings.name) {
        bail!("{p}");
    }
    ws.ensure_writable("run a VM test")?;
    if options.what_if {
        bail!("Dry runs stay on this computer; only live tests run in the VM.");
    }
    if options.force {
        bail!("-Force is never used in the VM: it starts clean, so nothing is installed already.");
    }
    if !recipe.extension().is_some_and(|e| e.eq_ignore_ascii_case("yaml")) || !recipe.is_file() {
        bail!("'{}' is not a recipe file.", recipe.display());
    }
    let (full, root) = (crate::normalize_path(recipe), crate::normalize_path(&ws.root));
    // normalize_path lowercases, so it only decides containment; the path given keeps its case.
    let inside = full.strip_prefix(&root).is_some_and(|r| r.len() > 1 && r.starts_with('\\'));
    if !inside {
        bail!("'{}' is outside the workspace '{}'.", recipe.display(), ws.root.display());
    }
    let relative = match recipe.strip_prefix(&ws.root) {
        Ok(r) => r.to_string_lossy().replace('/', "\\"),
        Err(_) => full[root.len() + 1..].to_string(),
    };
    let mut harness_args = Vec::new();
    for (on, flag) in [(options.include_reinstall, "-IncludeReinstall"), (options.skip_uninstall, "-SkipUninstall"), (options.discard_installer, "-DiscardInstaller")] {
        if on {
            harness_args.push(flag.to_string());
        }
    }
    for (flag, value) in [
        ("-InstallTimeoutMinutes", options.install_timeout_minutes.clamp(1, 240)),
        ("-DetectionSettleSeconds", options.detection_settle_seconds.min(900)),
        ("-ResidueSettleSeconds", options.residue_settle_seconds.min(900)),
    ] {
        harness_args.extend([flag.to_string(), value.to_string()]);
    }
    let (dropbox_source, dropbox_folder) = match manual_media_folder(ws, recipe)? {
        Some(folder) => (dropbox_root(ws).map(|d| d.join(&folder)), folder),
        None => (None, String::new()),
    };
    Ok(TestInput {
        name: settings.name.clone(),
        workspace: ws.root.clone(),
        recipe: relative,
        harness_args,
        dropbox_source,
        dropbox_folder,
        results_root: ws.layout.harness_artifacts.join("_install-tests"),
        keep_failed: settings.keep_failed,
        user_scope: !crate::harness::runs_elevated(recipe),
    })
}

/// The dropbox folder a manualDownload recipe takes its media from (its
/// `manualDownloadFolder`, else its id), or None for a recipe that downloads.
fn manual_media_folder(ws: &crate::workspace::Workspace, recipe: &Path) -> Result<Option<String>> {
    let mut doc = crate::recipe::RecipeDoc::load(recipe)?;
    if let Some(base) = doc.get_str("base").filter(|b| crate::recipe::is_valid_id(b)) {
        let dev = ws.development_recipe_path(&base);
        let path = if dev.is_file() { dev } else { ws.layout.recipes.join(format!("{base}.yaml")) };
        if let Ok(base) = crate::recipe::RecipeDoc::load(&path) {
            doc = doc.merged_with_base(&base);
        }
    }
    if !doc.get("manualDownload").and_then(serde_yaml::Value::as_bool).unwrap_or(false) {
        return Ok(None);
    }
    let folder = doc.get_str("manualDownloadFolder").map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).unwrap_or_else(|| crate::harness::recipe_id(recipe));
    if folder.contains(['\\', '/', ':']) || folder.split('.').all(str::is_empty) || folder.contains("..") {
        bail!("The recipe's manualDownloadFolder '{folder}' must be a single folder name.");
    }
    Ok(Some(folder))
}

/// The workspace's software dropbox as Yardstick resolves it: environment
/// variables expanded and a relative path anchored to the workspace.
fn dropbox_root(ws: &crate::workspace::Workspace) -> Option<PathBuf> {
    let raw = ws.software_dropbox.as_ref()?;
    let expanded = PathBuf::from(crate::overrides::expand_env(&raw.to_string_lossy()));
    Some(if expanded.is_absolute() || expanded.to_string_lossy().starts_with(r"\\") { expanded } else { ws.root.join(expanded) })
}

/// Builds the elevated command that runs a live test in the VM. Only the
/// elevated worker calls this, with `dir` inside a [`secure_dir`].
pub fn test_spec(input: &TestInput, dir: &Path, credential: &Path) -> Result<ProcessSpec> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(TEST_FILE);
    let path = dir.join("input.json");
    std::fs::write(&script, TEST_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let mut payload = serde_json::to_value(input)?;
    payload["credentialPath"] = credential.to_string_lossy().into();
    payload["stagingDir"] = dir.join("staging").to_string_lossy().into();
    std::fs::write(&path, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", path.display()))?;
    Ok(ProcessSpec::new(format!("Live test {} in {}", input.recipe, input.name), windows_powershell(), dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(path.to_string_lossy())
        .env("NO_COLOR", "1"))
}

/// The time a test saved the clean checkpoint again, from its output.
pub fn recheckpointed<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<u64> {
    lines.into_iter().filter_map(|l| l.trim().strip_prefix(CHECKPOINT_PREFIX.trim_end())).filter_map(|t| t.trim().parse().ok()).last()
}

/// Makes `dir` writable only by SYSTEM and Administrators, owned by
/// Administrators, and replaces the permissions of anything already in it.
/// Needs elevation.
pub fn secure_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let icacls = system32().join("icacls.exe");
    let children: Vec<PathBuf> = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?.flatten().map(|e| e.path()).collect();
    for args in lock_commands(dir, &children) {
        let spec = ProcessSpec::new("icacls", &icacls, dir).args(args.iter().map(String::as_str));
        let out = crate::process::run_output(&spec)?;
        if !out.success {
            bail!("Could not lock {}: {}", dir.display(), format!("{}{}", out.stdout, out.stderr).trim());
        }
    }
    Ok(())
}

/// The icacls runs behind [`secure_dir`]. The folder alone gets the explicit,
/// protected permissions; what is already in it is reset to inherit them.
/// Granting `(OI)(CI)` with `/T` instead would strip a file's inherited
/// permissions and give it none, so even Administrators could not read it.
fn lock_commands(dir: &Path, children: &[PathBuf]) -> Vec<Vec<String>> {
    let path = dir.to_string_lossy().into_owned();
    let words = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    // Take ownership first, so whoever made the folder cannot change it back.
    let mut out = vec![
        [vec![path.clone()], words(&["/setowner", "*S-1-5-32-544", "/T", "/C", "/Q"])].concat(),
        [vec![path], words(&["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "/C", "/Q"])].concat(),
    ];
    for child in children {
        out.push([vec![child.to_string_lossy().into_owned()], words(&["/reset", "/T", "/C", "/Q"])].concat());
    }
    out
}

/// What a build reported in its `YDS-RESULT` line.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct BuildResult {
    pub ok: bool,
    pub vm_id: String,
    pub checkpoint_unix: u64,
    pub os_build: String,
    pub edition: String,
    /// The VM reached the internet through NAT.
    pub online: bool,
    pub activated: bool,
    /// A failed rebuild had already removed the VM it was replacing.
    pub replaced: bool,
    /// Why it failed.
    pub message: String,
}

impl BuildResult {
    /// The last `YDS-RESULT` line among a job's output lines, if any.
    pub fn from_lines<'a>(lines: impl DoubleEndedIterator<Item = &'a str>) -> Option<Self> {
        lines.rev().find_map(|l| l.trim().strip_prefix(RESULT_PREFIX.trim_end()).and_then(|j| serde_json::from_str(j.trim()).ok()))
    }

    /// The record of the VM this build made.
    pub fn state(&self, vm_name: &str) -> Option<VmState> {
        (self.ok && !self.vm_id.is_empty()).then(|| VmState {
            vm_name: vm_name.to_string(),
            vm_id: self.vm_id.clone(),
            checkpoint: CLEAN_CHECKPOINT.into(),
            checkpoint_unix: self.checkpoint_unix,
            os_build: self.os_build.clone(),
            edition: self.edition.clone(),
        })
    }
}

pub const UPDATE_SCRIPT: &str = include_str!("vm/update.ps1");
const UPDATE_FILE: &str = "Studio-VmUpdate.ps1";

/// A rebuild's replacement id: a Hyper-V VM id, which is a GUID. Anything
/// else is refused, so a request cannot point the build at another VM by name.
pub fn check_replace_id(id: &str) -> Result<()> {
    let hex = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_hexdigit());
    let parts: Vec<&str> = id.split('-').collect();
    let ok = parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| hex(p, *n));
    if !ok {
        bail!("'{id}' is not a Hyper-V VM id.");
    }
    Ok(())
}

/// Builds the elevated command that installs Windows updates in the VM and
/// saves its clean checkpoint again. Only the elevated worker calls this, with
/// `dir` inside a [`secure_dir`].
pub fn update_spec(settings: &VmSettings, dir: &Path, credential: &Path) -> Result<ProcessSpec> {
    ensure_named(settings, "update the test VM")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(UPDATE_FILE);
    let input = dir.join("input.json");
    std::fs::write(&script, UPDATE_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let payload = serde_json::json!({ "name": settings.name, "credentialPath": credential.to_string_lossy() });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    Ok(ProcessSpec::new(format!("Update test VM {}", settings.name), windows_powershell(), dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .env("NO_COLOR", "1"))
}

/// What an update reported in its `YDS-RESULT` line.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateResult {
    pub ok: bool,
    pub vm_id: String,
    pub checkpoint_unix: u64,
    pub os_build: String,
    /// How many updates it installed.
    pub installed: u32,
    /// Updates that did not install, with why.
    pub failed: Vec<String>,
    pub message: String,
}

impl UpdateResult {
    /// The last `YDS-RESULT` line among a job's output lines, if any.
    pub fn from_lines<'a>(lines: impl DoubleEndedIterator<Item = &'a str>) -> Option<Self> {
        lines.rev().find_map(|l| l.trim().strip_prefix(RESULT_PREFIX.trim_end()).and_then(|j| serde_json::from_str(j.trim()).ok()))
    }

    /// The VM's record after this update, if it updated the recorded VM.
    pub fn apply(&self, state: &VmState) -> Option<VmState> {
        (self.ok && self.checkpoint_unix > 0 && self.vm_id.eq_ignore_ascii_case(&state.vm_id)).then(|| VmState {
            checkpoint: CLEAN_CHECKPOINT.into(),
            checkpoint_unix: self.checkpoint_unix,
            os_build: if self.os_build.is_empty() { state.os_build.clone() } else { self.os_build.clone() },
            ..state.clone()
        })
    }
}

pub const MOVE_SCRIPT: &str = include_str!("vm/move.ps1");
const MOVE_FILE: &str = "Studio-VmMove.ps1";

/// Refuses a folder the VM cannot be moved to: not a full local path, a
/// network share, or the folder it is already in.
pub fn check_move_target(settings: &VmSettings, to: &Path) -> Result<()> {
    ensure_named(settings, "move the test VM")?;
    let text = to.to_string_lossy();
    if text.starts_with(r"\\") {
        bail!("Cannot move the test VM to a network share ({text}); choose a folder on a local drive.");
    }
    if !to.is_absolute() {
        bail!("Cannot move the test VM to '{text}': choose a full path such as D:\\VMs.");
    }
    let same = |a: &Path, b: &Path| a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'));
    if same(to, &settings.folder) {
        bail!("The test VM is already in {text}.");
    }
    Ok(())
}

/// Builds the elevated command that moves the VM from the settings' folder to
/// `to`. Only the elevated worker calls this, with `dir` inside a [`secure_dir`].
pub fn move_spec(settings: &VmSettings, to: &Path, dir: &Path) -> Result<ProcessSpec> {
    check_move_target(settings, to)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(MOVE_FILE);
    let input = dir.join("input.json");
    std::fs::write(&script, MOVE_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let payload = serde_json::json!({ "name": settings.name, "from": settings.folder.to_string_lossy(), "to": to.to_string_lossy() });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    Ok(ProcessSpec::new(format!("Move test VM {}", settings.name), windows_powershell(), dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .env("NO_COLOR", "1"))
}

/// What a move reported in its `YDS-RESULT` line.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct MoveResult {
    pub ok: bool,
    /// The new VM folder setting.
    pub folder: String,
    pub message: String,
}

impl MoveResult {
    /// The last `YDS-RESULT` line among a job's output lines, if any.
    pub fn from_lines<'a>(lines: impl DoubleEndedIterator<Item = &'a str>) -> Option<Self> {
        lines.rev().find_map(|l| l.trim().strip_prefix(RESULT_PREFIX.trim_end()).and_then(|j| serde_json::from_str(j.trim()).ok()))
    }
}

/// Refuses an action on a built VM when its name cannot be used.
pub fn ensure_named(settings: &VmSettings, action: &str) -> Result<()> {
    if let Some(p) = name_problem(&settings.name) {
        bail!("Cannot {action}: {p}");
    }
    Ok(())
}

/// Refuses an action on the VM when the settings cannot be used.
pub fn ensure_usable(settings: &VmSettings, action: &str) -> Result<()> {
    if let Some(first) = settings.problems().into_iter().next() {
        bail!("Cannot {action}: {first}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn usable() -> VmSettings {
        VmSettings { media: Some(PathBuf::from(r"C:\ISO\Win11_Enterprise.iso")), folder: PathBuf::from(r"C:\VMs"), ..VmSettings::default() }
    }

    #[test]
    fn defaults_prefer_the_vm_and_meet_windows_11_minimums() {
        let s = VmSettings::default();
        assert!(s.prefer && !s.keep_failed);
        assert_eq!((s.cpus, s.memory_gb, s.disk_gb, s.stale_days), (4, 8, 80, 7));
        assert!(s.folder.ends_with(r"YardstickStudio\VMs"));
        // Only the media is missing out of the box.
        assert_eq!(s.problems(), vec!["Choose the Windows 11 ISO the VM is built from.".to_string()]);
        assert!(usable().problems().is_empty());
        assert!(ensure_usable(&VmSettings::default(), "build the VM").unwrap_err().to_string().starts_with("Cannot build the VM: Choose"));
    }

    #[test]
    fn settings_saved_before_the_feature_get_the_defaults() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s.json");
        std::fs::write(&path, r#"{"dark_mode": true}"#).unwrap();
        assert_eq!(crate::settings::Settings::load_from(&path).vm, VmSettings::default());
        std::fs::write(&path, r#"{"vm": {"prefer": false, "name": "Lab"}}"#).unwrap();
        let vm = crate::settings::Settings::load_from(&path).vm;
        assert!(!vm.prefer);
        assert_eq!((vm.name.as_str(), vm.cpus, vm.edition.as_str()), ("Lab", 4, DEFAULT_EDITION));
    }

    #[test]
    fn bad_settings_are_explained() {
        let s = VmSettings {
            name: "my vm".into(),
            switch_name: String::new(),
            media: Some(PathBuf::from(r"C:\x\install.wim")),
            folder: PathBuf::from("VMs"),
            cpus: 1,
            memory_gb: 2,
            disk_gb: 40,
            nat_prefix: "8.8.8.0/24".into(),
            edition: " ".into(),
            ..VmSettings::default()
        };
        let p = s.problems();
        assert_eq!(p.len(), 9, "{p:#?}");
        assert!(p[0].contains("'my vm'") && p[1].contains("switch name"));
        assert!(p[2].contains("not an ISO") && p[3].contains("Windows edition") && p[4].contains("full path"));
        assert!(p[8].contains("not a private network"));
    }

    #[test]
    fn nat_prefixes_must_be_private_networks() {
        assert_eq!(parse_prefix("192.168.250.0/24"), Ok(([192, 168, 250, 0], 24)));
        assert_eq!(parse_prefix(" 10.77.0.0/16 "), Ok(([10, 77, 0, 0], 16)));
        assert!(parse_prefix("172.20.1.0/28").is_ok());
        for bad in ["172.32.0.0/24", "192.168.1.0/8", "192.168.1.0/30", "192.168.1.0", "192.168.1/24", "a.b.c.d/24", "192.168.1.300/24"] {
            assert!(parse_prefix(bad).is_err(), "{bad}");
        }
        assert!(parse_prefix("192.168.250.1/24").unwrap_err().contains("192.168.250.0/24"));
    }

    #[test]
    fn the_vm_is_the_default_only_when_ready_and_preferred() {
        let settings = usable();
        let now = SystemTime::now();
        let built = VmState {
            vm_name: "yds-test".into(),
            vm_id: "0b7e…".into(),
            checkpoint: CLEAN_CHECKPOINT.into(),
            checkpoint_unix: now.duration_since(UNIX_EPOCH).unwrap().as_secs() - 3 * 86_400,
            os_build: "26200.7171".into(),
            edition: "Windows 11 Enterprise".into(),
        };
        assert_eq!(default_target(&settings, None), TestTarget::ThisComputer);
        assert_eq!(default_target(&settings, Some(&built)), TestTarget::Vm);
        // Optional: the user picks it per run.
        let optional = VmSettings { prefer: false, ..settings.clone() };
        assert_eq!(default_target(&optional, Some(&built)), TestTarget::ThisComputer);
        // Not ready: no checkpoint, or a different VM than the settings name.
        let no_checkpoint = VmState { checkpoint: String::new(), ..built.clone() };
        assert_eq!(default_target(&settings, Some(&no_checkpoint)), TestTarget::ThisComputer);
        let renamed = VmSettings { name: "Other".into(), ..settings.clone() };
        assert_eq!(default_target(&renamed, Some(&built)), TestTarget::ThisComputer);

        assert_eq!(built.age_days(now), 3);
        assert!(!built.stale(&settings, now));
        assert!(built.stale(&settings, now + Duration::from_secs(4 * 86_400)));
        assert!(!built.stale(&VmSettings { stale_days: 0, ..settings }, now + Duration::from_secs(400 * 86_400)));
        let at = VmState { checkpoint_unix: 1_764_633_600, ..built };
        assert_eq!(at.checkpoint_time(), "2025-12-02 00:00:00");
    }

    #[test]
    fn the_record_round_trips_and_a_missing_one_means_not_built() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("vm").join("state.json");
        assert_eq!(VmState::load_from(&path), None);
        let s = VmState { vm_name: "YDS-Test".into(), vm_id: "id".into(), checkpoint: CLEAN_CHECKPOINT.into(), checkpoint_unix: 5, ..Default::default() };
        s.save_to(&path).unwrap();
        assert_eq!(VmState::load_from(&path), Some(s));
        std::fs::write(&path, "nonsense").unwrap();
        assert_eq!(VmState::load_from(&path), None);
    }

    #[test]
    fn reports_are_read_and_summarised() {
        let r: CheckReport = serde_json::from_str(
            r#"{"ok": true, "host": {"os": "Windows Server 2025", "logical_processors": 20, "free_memory_gb": 600.5, "free_disk_gb": 296},
               "checks": [{"id": "hyperv", "level": "Pass", "detail": "Hyper-V is running."},
                          {"id": "memory", "level": "Warn", "detail": "Little memory is free."}]}"#,
        )
        .unwrap();
        assert!(r.passed());
        assert_eq!(r.summary(), "This computer can run the test VM.");
        assert_eq!(r.host.logical_processors, 20);
        let failed = CheckReport { checks: vec![Check { id: "media".into(), level: CheckLevel::Fail, detail: "No ISO.".into() }], ..r };
        assert!(!failed.passed());
        assert_eq!(failed.summary(), "No ISO.");
        assert!(!CheckReport::default().passed());
    }

    #[test]
    fn computer_names_fit_netbios() {
        assert_eq!(computer_name("YDS-Test"), "YDS-Test");
        // Cut to 15, and never ending in a hyphen.
        assert_eq!(computer_name("A_very_long_vm_name_indeed"), "A-very-long-vm");
        assert_eq!(computer_name("Abcdefghijklmnopq"), "Abcdefghijklmno");
        assert_eq!(computer_name("__"), "YDS-TEST");
    }

    #[test]
    fn the_build_spec_refuses_unusable_settings_and_writes_its_input() {
        let d = tempfile::tempdir().unwrap();
        let credential = d.path().join("cred.xml");
        // Unusable settings and a missing ISO are refused before anything is written.
        let err = build_spec(&VmSettings::default(), &d.path().join("job"), &credential, None).unwrap_err();
        assert!(err.to_string().starts_with("Cannot build the test VM"), "{err:#}");
        let missing = VmSettings { media: Some(d.path().join("none.iso")), ..usable() };
        assert!(build_spec(&missing, &d.path().join("job"), &credential, None).unwrap_err().to_string().contains("was not found"));
        assert!(!d.path().join("job").exists());

        let iso = d.path().join("win11.iso");
        std::fs::write(&iso, b"iso").unwrap();
        let settings = VmSettings { media: Some(iso.clone()), name: "Lab_VM".into(), ..usable() };
        let spec = build_spec(&settings, &d.path().join("job"), &credential, Some("0b7e")).unwrap();
        assert!(spec.program.ends_with(r"WindowsPowerShell\v1.0\powershell.exe"));
        assert!(spec.args.iter().any(|a| a.ends_with("Studio-VmBuild.ps1")));
        assert_eq!(std::fs::read_to_string(d.path().join(r"job\Studio-VmBuild.ps1")).unwrap(), BUILD_SCRIPT);
        let input: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.path().join(r"job\input.json")).unwrap()).unwrap();
        assert_eq!(input["name"], "Lab_VM");
        assert_eq!(input["computerName"], "Lab-VM");
        assert_eq!(input["edition"], DEFAULT_EDITION);
        assert_eq!(input["media"], iso.to_string_lossy().as_ref());
        assert_eq!(input["credentialPath"], credential.to_string_lossy().as_ref());
        assert_eq!((input["cpus"].as_u64(), input["diskGb"].as_u64()), (Some(4), Some(80)));
        assert_eq!(input["replaceId"], "0b7e");
    }

    #[test]
    fn a_move_needs_a_new_local_folder_and_writes_both_folders() {
        let d = tempfile::tempdir().unwrap();
        let settings = VmSettings { folder: PathBuf::from(r"C:\ProgramData\YardstickStudio\VMs"), ..VmSettings::default() };
        for (to, why) in [
            (r"\\server\share\VMs", "network share"),
            (r"VMs", "full path"),
            (r"c:\programdata\yardstickstudio\vms\", "already in"),
        ] {
            let err = move_spec(&settings, Path::new(to), &d.path().join("job")).unwrap_err();
            assert!(err.to_string().contains(why), "{to}: {err:#}");
        }
        assert!(!d.path().join("job").exists());
        let spec = move_spec(&settings, Path::new(r"D:\VMs"), &d.path().join("job")).unwrap();
        assert!(spec.args.iter().any(|a| a.ends_with("Studio-VmMove.ps1")));
        assert_eq!(std::fs::read_to_string(d.path().join(r"job\Studio-VmMove.ps1")).unwrap(), MOVE_SCRIPT);
        let input: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.path().join(r"job\input.json")).unwrap()).unwrap();
        assert_eq!(input, serde_json::json!({ "name": "YDS-Test", "from": r"C:\ProgramData\YardstickStudio\VMs", "to": r"D:\VMs" }));
        let r = MoveResult::from_lines([r#"YDS-RESULT {"ok":true,"folder":"D:\\VMs","message":""}"#].into_iter()).unwrap();
        assert_eq!((r.ok, r.folder.as_str()), (true, r"D:\VMs"));
    }

    #[test]
    fn only_a_hyper_v_vm_id_can_be_replaced() {
        assert!(check_replace_id("0B7E1C2D-3A4B-4C5D-8E9F-0123456789AB").is_ok());
        for bad in ["", "YDS-Test", "0b7e", "0b7e1c2d-3a4b-4c5d-8e9f-0123456789ag", "0b7e1c2d3a4b4c5d8e9f0123456789ab", "*"] {
            assert!(check_replace_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_update_spec_names_the_vm_and_its_password_only() {
        let d = tempfile::tempdir().unwrap();
        let credential = d.path().join("cred.xml");
        let bad = VmSettings { name: "a/b".into(), ..VmSettings::default() };
        assert!(update_spec(&bad, &d.path().join("job"), &credential).unwrap_err().to_string().starts_with("Cannot update the test VM"));
        assert!(!d.path().join("job").exists());
        // The ISO is not needed to update a built VM.
        let spec = update_spec(&VmSettings::default(), &d.path().join("job"), &credential).unwrap();
        assert!(spec.args.iter().any(|a| a.ends_with("Studio-VmUpdate.ps1")));
        assert_eq!(std::fs::read_to_string(d.path().join(r"job\Studio-VmUpdate.ps1")).unwrap(), UPDATE_SCRIPT);
        let input: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.path().join(r"job\input.json")).unwrap()).unwrap();
        assert_eq!(input, serde_json::json!({ "name": "YDS-Test", "credentialPath": credential.to_string_lossy() }));
    }

    #[test]
    fn an_update_moves_the_checkpoint_of_the_recorded_vm_only() {
        let state = VmState {
            vm_name: "YDS-Test".into(),
            vm_id: "0B7E".into(),
            checkpoint: CLEAN_CHECKPOINT.into(),
            checkpoint_unix: 100,
            os_build: "26300.9974".into(),
            edition: "Windows 11 Enterprise".into(),
        };
        let lines = ["noise", r#"YDS-RESULT {"ok":true,"vmId":"0b7e","checkpointUnix":900,"osBuild":"26300.10001","installed":3,"failed":["KB1 (result 4, 0x80240022)"]}"#, "[12:00:00] Restored"];
        let r = UpdateResult::from_lines(lines.into_iter()).unwrap();
        assert_eq!((r.installed, r.failed.len()), (3, 1));
        let next = r.apply(&state).unwrap();
        assert_eq!((next.checkpoint_unix, next.os_build.as_str(), next.edition.as_str()), (900, "26300.10001", "Windows 11 Enterprise"));
        assert!(UpdateResult { vm_id: "other".into(), ..r.clone() }.apply(&state).is_none(), "another VM's result");
        assert!(UpdateResult { ok: false, ..r.clone() }.apply(&state).is_none());
        let failed = UpdateResult::from_lines([r#"YDS-RESULT {"ok":false,"vmId":"0b7e","message":"no network"}"#].into_iter()).unwrap();
        assert_eq!(failed.message, "no network");
        let rebuild = BuildResult::from_lines([r#"YDS-RESULT {"ok":false,"replaced":true,"message":"x"}"#].into_iter()).unwrap();
        assert!(rebuild.replaced);
    }

    fn open(dir: &tempfile::TempDir) -> crate::workspace::Workspace {
        crate::workspace::Workspace::open(dir.path(), &[], &[]).unwrap()
    }

    #[test]
    fn a_vm_test_gets_the_recipe_options_and_results_folder() {
        let dir = crate::workspace::fake_workspace(None);
        let ws = open(&dir);
        let recipe = ws.development_recipe_path("brave");
        let options = crate::harness::InstallTestOptions { include_reinstall: true, install_timeout_minutes: 999, ..crate::harness::InstallTestOptions::live() };
        let input = test_input(&VmSettings { keep_failed: true, ..VmSettings::default() }, &ws, &recipe, &options).unwrap();
        assert_eq!(input.recipe, r"Recipes\Development\brave.yaml");
        assert_eq!(input.name, "YDS-Test");
        assert!(input.keep_failed);
        assert!(input.harness_args.contains(&"-IncludeReinstall".to_string()));
        let timeout = input.harness_args.iter().position(|a| a == "-InstallTimeoutMinutes").unwrap();
        assert_eq!(input.harness_args[timeout + 1], "240");
        assert!(!input.harness_args.iter().any(|a| a == "-Force" || a == "-WhatIf" || a == "-NoElevate"));
        assert!(input.results_root.ends_with(r"Artifacts\RecipeHarness\_install-tests"));
        assert_eq!((input.dropbox_source.as_ref(), input.dropbox_folder.as_str()), (None, ""));

        // The worker writes the script and its input next to each other.
        let job = dir.path().join("job");
        let spec = test_spec(&input, &job, &dir.path().join("cred.xml")).unwrap();
        assert!(spec.args.iter().any(|a| a.ends_with("Studio-VmTest.ps1")));
        assert_eq!(std::fs::read_to_string(job.join("Studio-VmTest.ps1")).unwrap(), TEST_SCRIPT);
        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(job.join("input.json")).unwrap()).unwrap();
        assert_eq!(written["recipe"], r"Recipes\Development\brave.yaml");
        assert_eq!(written["stagingDir"], job.join("staging").to_string_lossy().as_ref());
        assert!(written["harnessArgs"].is_array() && written["credentialPath"].is_string());
        // A system-context recipe runs as SYSTEM in the VM; a user-scope one as the standard user.
        assert_eq!(written["userScope"], false);
        let user = ws.development_recipe_path("spotify");
        std::fs::write(&user, "id: spotify\ndisplayName: Spotify\ninstallExperience: user\n").unwrap();
        assert!(test_input(&VmSettings::default(), &ws, &user, &options).unwrap().user_scope);
    }

    #[test]
    fn a_vm_test_refuses_dry_runs_force_and_recipes_outside_the_workspace() {
        let dir = crate::workspace::fake_workspace(None);
        let ws = open(&dir);
        let recipe = ws.development_recipe_path("brave");
        let live = crate::harness::InstallTestOptions::live();
        let err = |options: &crate::harness::InstallTestOptions, recipe: &Path, settings: &VmSettings| test_input(settings, &ws, recipe, options).unwrap_err().to_string();
        assert!(err(&crate::harness::InstallTestOptions::dry_run(), &recipe, &VmSettings::default()).contains("Dry runs stay"));
        assert!(err(&crate::harness::InstallTestOptions { force: true, ..live.clone() }, &recipe, &VmSettings::default()).contains("-Force"));
        assert!(err(&live, &recipe, &VmSettings { name: "bad name".into(), ..VmSettings::default() }).contains("may use only"));
        let outside = tempfile::tempdir().unwrap();
        let stray = outside.path().join("stray.yaml");
        std::fs::write(&stray, "id: stray\n").unwrap();
        assert!(err(&live, &stray, &VmSettings::default()).contains("outside the workspace"));
        // A sibling folder that merely starts with the workspace's name is outside too.
        let sibling = PathBuf::from(format!("{}-other", dir.path().display()));
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("x.yaml"), "id: x\n").unwrap();
        assert!(err(&live, &sibling.join("x.yaml"), &VmSettings::default()).contains("outside the workspace"));
        let _ = std::fs::remove_dir_all(&sibling);
        assert!(err(&live, &dir.path().join("missing.yaml"), &VmSettings::default()).contains("not a recipe file"));
    }

    #[test]
    fn manual_download_recipes_bring_their_staged_media() {
        let dir = crate::workspace::fake_workspace(Some("developmentOnly: true\nSoftwareDropbox: 'Dropbox'\n"));
        let ws = open(&dir);
        let recipe = ws.development_recipe_path("brave");
        std::fs::write(&recipe, "id: brave\nmanualDownload: true\n").unwrap();
        let live = crate::harness::InstallTestOptions::live();
        let input = test_input(&VmSettings::default(), &ws, &recipe, &live).unwrap();
        assert_eq!(input.dropbox_folder, "brave");
        assert_eq!(input.dropbox_source, Some(dir.path().join(r"Dropbox\brave")));
        // manualDownloadFolder wins, and inherits from a base recipe.
        std::fs::write(ws.layout.recipes.join("chromium.yaml"), "id: chromium\nmanualDownload: true\nmanualDownloadFolder: Chromium Builds\n").unwrap();
        std::fs::write(&recipe, "id: brave\nbase: chromium\n").unwrap();
        assert_eq!(test_input(&VmSettings::default(), &ws, &recipe, &live).unwrap().dropbox_folder, "Chromium Builds");
        std::fs::write(&recipe, "id: brave\nmanualDownload: true\nmanualDownloadFolder: ..\\..\\Windows\n").unwrap();
        assert!(test_input(&VmSettings::default(), &ws, &recipe, &live).unwrap_err().to_string().contains("single folder name"));
    }

    #[test]
    fn a_saved_checkpoint_is_read_from_the_test_output() {
        assert_eq!(recheckpointed(["[10:00] Installing", "YDS-CHECKPOINT 1796339540", "done"]), Some(1_796_339_540));
        assert_eq!(recheckpointed(["YDS-CHECKPOINT soon", "nothing"]), None);
    }

    #[test]
    fn build_results_are_read_from_the_last_result_line() {
        let lines = [
            "[10:00:00] Creating the VM",
            r#"YDS-RESULT {"ok": false, "message": "an earlier attempt"}"#,
            r#"YDS-RESULT {"ok":true,"vmId":"0b7e","checkpointUnix":1764633600,"osBuild":"26200.7171","edition":"Windows 11 Enterprise 25H2","online":true,"activated":false,"message":""}"#,
            "",
        ];
        let r = BuildResult::from_lines(lines.iter().copied()).unwrap();
        assert!(r.ok && r.online && !r.activated);
        let state = r.state("YDS-Test").unwrap();
        assert!(state.ready(&usable()));
        assert_eq!((state.os_build.as_str(), state.edition.as_str()), ("26200.7171", "Windows 11 Enterprise 25H2"));
        let failed = BuildResult::from_lines([r#"YDS-RESULT {"ok": false, "message": "No ISO"}"#].into_iter()).unwrap();
        assert_eq!(failed.message, "No ISO");
        assert_eq!(failed.state("YDS-Test"), None);
        assert_eq!(BuildResult::from_lines(["no result", "YDS-RESULT not json"].into_iter()), None);
    }

    #[test]
    fn the_worker_folder_is_under_program_data() {
        assert!(worker_dir().ends_with(r"YardstickStudio\Worker"));
        assert_eq!(credential_path(Path::new(r"C:\W"), "YDS-Test"), PathBuf::from(r"C:\W\YDS-Test-credential.xml"));
    }

    /// Needs elevation: taking ownership for Administrators is refused otherwise.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs an elevated test run"]
    fn secure_dir_leaves_only_system_and_administrators() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("w");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.txt"), "x").unwrap();
        secure_dir(&dir).unwrap();
        // A second run, as before every worker job, must keep what is inside readable.
        secure_dir(&dir).unwrap();
        let out = crate::process::run_output(&ProcessSpec::new("icacls", "icacls.exe", d.path()).arg(dir.join("old.txt").to_string_lossy())).unwrap();
        assert!(!out.stdout.contains("Users") && out.stdout.contains("SYSTEM") && out.stdout.contains("Administrators"), "{}", out.stdout);
        assert_eq!(std::fs::read_to_string(dir.join("old.txt")).unwrap(), "x");
    }

    #[test]
    fn locking_grants_on_the_folder_only_and_resets_what_is_inside() {
        let dir = Path::new(r"C:\ProgramData\YardstickStudio\Worker");
        let cred = dir.join("YDS-Test-credential.xml");
        let commands = lock_commands(dir, std::slice::from_ref(&cred));
        assert_eq!(commands.len(), 3);
        assert!(commands[0].contains(&"/setowner".to_string()) && commands[0].contains(&"/T".to_string()));
        // The grant is the folder's alone: with /T it would leave files with no permissions.
        assert!(commands[1].contains(&"/grant:r".to_string()) && !commands[1].contains(&"/T".to_string()));
        assert_eq!(commands[2][0], cred.to_string_lossy());
        assert!(commands[2].contains(&"/reset".to_string()));
    }

    /// Runs the real script. It only reads, so it is safe on any machine; what
    /// it finds depends on the machine, so only the report's shape is checked.
    #[cfg(windows)]
    #[test]
    fn the_check_script_writes_a_report_and_fails_on_missing_media() {
        let d = tempfile::tempdir().unwrap();
        let settings = VmSettings { media: Some(d.path().join("missing.iso")), folder: d.path().join("VMs"), ..VmSettings::default() };
        let pwsh = crate::harness::powershell_exe(None);
        let run = check_spec(&settings, &pwsh, d.path()).unwrap();
        let mut proc = crate::process::RunningProcess::spawn(run.spec, None).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while proc.is_running() && std::time::Instant::now() < deadline {
            proc.poll();
            std::thread::sleep(Duration::from_millis(50));
        }
        proc.poll();
        let report = CheckReport::read(&run.result).unwrap_or_else(|e| panic!("{e:#}\n{}", proc.text()));
        assert!(report.ok, "{}", proc.text());
        let ids: Vec<&str> = report.checks.iter().map(|c| c.id.as_str()).collect();
        for id in ["hyperv", "rights", "processors", "memory", "disk", "media", "network"] {
            assert!(ids.contains(&id), "missing {id}: {ids:?}");
        }
        let media = report.checks.iter().find(|c| c.id == "media").unwrap();
        assert_eq!(media.level, CheckLevel::Fail, "{}", media.detail);
        assert!(!report.passed());
        assert!(report.host.logical_processors > 0);
    }
}
