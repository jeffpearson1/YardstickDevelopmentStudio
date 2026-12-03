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
pub fn build_spec(settings: &VmSettings, dir: &Path, credential: &Path) -> Result<ProcessSpec> {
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
    });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    Ok(ProcessSpec::new(format!("Build test VM {}", settings.name), windows_powershell(), dir)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .env("NO_COLOR", "1"))
}

/// Makes `dir` writable only by SYSTEM and Administrators, owned by
/// Administrators, and replaces the permissions of anything already in it.
/// Needs elevation.
pub fn secure_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let icacls = system32().join("icacls.exe");
    let path = dir.to_string_lossy().into_owned();
    let steps: [&[&str]; 2] = [
        // Take ownership first, so whoever made the folder cannot change it back.
        &["/setowner", "*S-1-5-32-544", "/T", "/C", "/Q"],
        &["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "/T", "/C", "/Q"],
    ];
    for args in steps {
        let spec = ProcessSpec::new("icacls", &icacls, dir).arg(path.clone()).args(args.iter().copied());
        let out = crate::process::run_output(&spec)?;
        if !out.success {
            bail!("Could not lock {}: {}", dir.display(), format!("{}{}", out.stdout, out.stderr).trim());
        }
    }
    Ok(())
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
        let err = build_spec(&VmSettings::default(), &d.path().join("job"), &credential).unwrap_err();
        assert!(err.to_string().starts_with("Cannot build the test VM"), "{err:#}");
        let missing = VmSettings { media: Some(d.path().join("none.iso")), ..usable() };
        assert!(build_spec(&missing, &d.path().join("job"), &credential).unwrap_err().to_string().contains("was not found"));
        assert!(!d.path().join("job").exists());

        let iso = d.path().join("win11.iso");
        std::fs::write(&iso, b"iso").unwrap();
        let settings = VmSettings { media: Some(iso.clone()), name: "Lab_VM".into(), ..usable() };
        let spec = build_spec(&settings, &d.path().join("job"), &credential).unwrap();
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
        let out = crate::process::run_output(&ProcessSpec::new("icacls", "icacls.exe", d.path()).arg(dir.join("old.txt").to_string_lossy())).unwrap();
        assert!(!out.stdout.contains("Users") && out.stdout.contains("SYSTEM"), "{}", out.stdout);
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
