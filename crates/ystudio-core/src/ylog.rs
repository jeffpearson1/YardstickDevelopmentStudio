//! Importing a Yardstick log (`YLog.log`): which recipes failed in a run, at
//! which stage and why, so they can be checked and repaired in the Studio.
//!
//! The log is read by Yardstick's own parser (`Modules\YardstickLog.psm1`, the
//! module that also writes it) through a small embedded script, so the Studio
//! never keeps a second copy of the line format. Reading is all it does.
//! Headless, so a command-line front end can import logs the same way.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::process::ProcessSpec;
use crate::workspace::Workspace;

pub const PARSE_SCRIPT: &str = include_str!("ylog/parse.ps1");
const PARSE_FILE: &str = "Studio-ReadYardstickLog.ps1";
/// Where Yardstick's parser lives in a Yardstick folder.
pub const MODULE: &str = r"Modules\YardstickLog.psm1";
/// The log Yardstick writes in its folder.
pub const LOG_FILE: &str = "YLog.log";

/// A prepared parse: the process and the file it writes its report to.
pub struct ParseRun {
    pub spec: ProcessSpec,
    pub result: PathBuf,
}

/// Builds the command that reads run `run` of `log` (`None` = the latest) with
/// the parser of the workspace's Yardstick. `dir` receives the script, its input
/// and its result.
pub fn parse_spec(ws: &Workspace, pwsh: &Path, log: &Path, run: Option<usize>, dir: &Path) -> Result<ParseRun> {
    let module = ws.root.join(MODULE);
    if !module.is_file() {
        bail!("This Yardstick folder has no {MODULE}, which reads the log. Pull the latest Yardstick first.");
    }
    if !log.is_file() {
        bail!("{} was not found.", log.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join(PARSE_FILE);
    let input = dir.join("input.json");
    let result = dir.join("result.json");
    let _ = std::fs::remove_file(&result);
    std::fs::write(&script, PARSE_SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let payload = serde_json::json!({
        "module": module.to_string_lossy(),
        "log": log.to_string_lossy(),
        "index": run.map(|r| r as i64).unwrap_or(-1),
    });
    std::fs::write(&input, serde_json::to_string_pretty(&payload)?).with_context(|| format!("writing {}", input.display()))?;
    let spec = ProcessSpec::new("Read Yardstick log", pwsh, &ws.root)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script.to_string_lossy())
        .args(["-InputPath"])
        .arg(input.to_string_lossy())
        .args(["-ResultPath"])
        .arg(result.to_string_lossy())
        .env("NO_COLOR", "1");
    Ok(ParseRun { spec, result })
}

/// `%APPDATA%\YardstickStudio\ylog`, where parses keep their files.
pub fn work_dir() -> PathBuf {
    crate::settings::Settings::default_path().parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir).join("ylog")
}

/// A run's start, as the log's header gives it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunHeader {
    pub index: usize,
    pub start: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Failure {
    pub stage: String,
    pub message: String,
}

/// What one recipe did in the run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub succeeded: bool,
    #[serde(default)]
    pub failures: Vec<Failure>,
    /// Error lines that were not a tracked failure.
    #[serde(default)]
    pub errors: Vec<String>,
    /// The recipe's own log lines (the last 150).
    #[serde(default)]
    pub lines: Vec<String>,
}

impl App {
    /// Whether the run failed this recipe, as Yardstick's own report decides it.
    pub fn failed(&self) -> bool {
        !self.failures.is_empty() || (!self.succeeded && !self.errors.is_empty())
    }

    /// The first failure: its stage and message.
    pub fn failure(&self) -> Option<(String, String)> {
        if let Some(f) = self.failures.first() {
            return Some((f.stage.clone(), f.message.clone()));
        }
        self.errors.last().filter(|_| !self.succeeded).map(|e| ("Processing".to_string(), e.clone()))
    }

    /// [`Self::failure`] for display: any web page a server sent back with
    /// the error (a Cloudflare challenge's HTML and CSS) is cut off.
    pub fn failure_summary(&self) -> Option<(String, String)> {
        self.failure().map(|(stage, message)| (stage, without_page(&message)))
    }

    pub fn name(&self) -> &str {
        self.display_name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&self.id)
    }

    pub fn kind(&self) -> Kind {
        self.failure().map(|(stage, message)| classify(&stage, &message)).unwrap_or(Kind::Recipe)
    }
}

/// `message` up to the first sign of an HTML page or stylesheet, with `…` when
/// something was cut.
fn without_page(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let cut = ["<!doctype", "<html", "<head", "<body", "<style", "*{", "html{", "body{"]
        .iter()
        .filter_map(|m| lower.find(m))
        .min();
    match cut {
        Some(i) => format!("{}…", message[..i].trim_end().trim_end_matches(['.', '…'])),
        None => message.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct RawReport {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    runs: Vec<RunHeader>,
    #[serde(default)]
    run: usize,
    #[serde(default)]
    start: String,
    #[serde(default)]
    apps: Vec<App>,
}

/// One run of a log, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub log: PathBuf,
    /// Every run in the log, oldest first.
    pub runs: Vec<RunHeader>,
    /// Which of `runs` this is.
    pub run: usize,
    pub start: String,
    pub apps: Vec<App>,
}

impl Report {
    pub fn failed(&self) -> impl Iterator<Item = &App> {
        self.apps.iter().filter(|a| a.failed())
    }

    /// "11/25" from a start of "11/25/2026 08:00:06", for a working-list source.
    pub fn short_date(&self) -> String {
        let date = self.start.split_whitespace().next().unwrap_or_default();
        let parts: Vec<&str> = date.split('/').collect();
        if parts.len() == 3 { format!("{}/{}", parts[0], parts[1]) } else { date.to_string() }
    }
}

/// Reads the result a parse wrote.
pub fn read_report(result: &Path, log: &Path) -> Result<Report> {
    let text = crate::read_text(result).with_context(|| format!("reading {}", result.display()))?;
    let raw: RawReport = serde_json::from_str(&text).context("the log parser's result was not valid JSON")?;
    if !raw.ok {
        bail!("Yardstick's log parser failed: {}", raw.error.unwrap_or_else(|| "no reason given".into()));
    }
    Ok(Report { log: log.to_path_buf(), runs: raw.runs, run: raw.run, start: raw.start, apps: raw.apps })
}

/// Whose problem a failure looks like, which decides whether it is worth an agent's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The recipe itself: its scripts, version, detection or download source.
    Recipe,
    /// A server error or timeout that may pass on its own.
    Transient,
    /// The tenant, credentials, network or this machine; editing the recipe will not fix it.
    Environment,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Recipe => "Recipe problem",
            Kind::Transient => "Likely transient",
            Kind::Environment => "Environment",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Kind::Recipe => "Something in the recipe failed: worth checking and repairing.",
            Kind::Transient => "A server error or timeout. It often passes on the next run, so it starts unticked.",
            Kind::Environment => "Intune, credentials, the network or this machine. Editing the recipe will not fix it, so it starts unticked.",
        }
    }

    /// Whether the import ticks it to be checked.
    pub fn checked_by_default(self) -> bool {
        self == Kind::Recipe
    }
}

/// Sorts a failure by its stage and message.
pub fn classify(stage: &str, message: &str) -> Kind {
    let m = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    if has(&["(unauthorized)", " 401 ", "(401)", "credential", "client secret", "access token", "aadsts", "network path", "the network name", "disk space", "not enough space", "access is denied"]) {
        return Kind::Environment;
    }
    if matches!(stage, "Intune Upload" | "Intune Lookup" | "Post-Upload Maintenance" | "Duplicate Versions") {
        return Kind::Environment;
    }
    let server_error = ["(500)", "(502)", "(503)", "(504)", " 500 ", " 502 ", " 503 ", " 504 ", "bad gateway", "service unavailable", "gateway timeout", "internal server error"];
    if has(&server_error) || has(&["temporarily unavailable", "timed out", "timeout", "(429)", "too many requests", "the operation has timed out", "connection was closed", "connection reset", "name or service not known", "no such host is known"]) {
        return Kind::Transient;
    }
    Kind::Recipe
}

/// The failure as the repair agent and the conversation see it: where it came
/// from, the stage and message, and the recipe's own log lines.
pub fn evidence(report: &Report, app: &App) -> String {
    let mut out = format!(
        "Production Yardstick run of {} ({}) failed recipe `{}`",
        report.start,
        report.log.display(),
        app.id
    );
    if let Some(v) = app.version.as_deref().filter(|v| !v.is_empty()) {
        out += &format!(" at version {v}");
    }
    out += ".\n";
    if let Some((stage, message)) = app.failure() {
        out += &format!("Stage: {stage}\nError: {}\n", message.trim());
    }
    if !app.lines.is_empty() {
        out += "\nThe recipe's lines from YLog.log:\n";
        out += &app.lines.join("\n");
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = r#"{
      "ok": true,
      "runs": [{ "index": 0, "start": "11/24/2026 08:00:01" }, { "index": 1, "start": "11/25/2026 08:00:06" }],
      "run": 1,
      "start": "11/25/2026 08:00:06",
      "apps": [
        { "id": "notepadplusplus", "displayName": "Notepad++", "version": "v8.9", "succeeded": false,
          "failures": [{ "stage": "Version Validation", "message": "Version contains invalid characters: 'v8.9'" }],
          "errors": [], "lines": ["08:00:19 Starting update for notepadplusplus...", "08:00:21 [notepadplusplus] ERROR: Version Validation failed: ..."] },
        { "id": "vendorsite", "displayName": null, "version": null, "succeeded": false, "failures": [],
          "errors": ["Download failed: Error downloading file: Response status code does not indicate success: 503 (Service Unavailable)."], "lines": [] },
        { "id": "gimp", "displayName": "GIMP", "version": "3.0.4", "succeeded": true, "failures": [], "errors": [], "lines": [] }
      ]
    }"#;

    fn report() -> Report {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        // Windows PowerShell and pwsh's utf8 both may write a BOM.
        std::fs::write(&path, format!("\u{feff}{RESULT}")).unwrap();
        read_report(&path, Path::new(r"C:\Yardstick\YLog.log")).unwrap()
    }

    #[test]
    fn summaries_drop_the_page_a_server_sent_back() {
        let cloudflare = "Response status code does not indicate success: 403 (Forbidden). Just a moment...*{box-sizing:border-box}html{line-height:1.15}";
        assert_eq!(without_page(cloudflare), "Response status code does not indicate success: 403 (Forbidden). Just a moment…");
        assert_eq!(without_page("Bad gateway <!DOCTYPE html><html>"), "Bad gateway…");
        assert_eq!(without_page("Installer exit code 1603"), "Installer exit code 1603");
    }

    #[test]
    fn reads_the_parsers_result_and_finds_the_failures() {
        let r = report();
        assert_eq!((r.runs.len(), r.run, r.short_date()), (2, 1, "11/25".to_string()));
        let failed: Vec<&str> = r.failed().map(|a| a.id.as_str()).collect();
        assert_eq!(failed, ["notepadplusplus", "vendorsite"]);
        let vendor = &r.apps[1];
        assert_eq!(vendor.name(), "vendorsite");
        assert_eq!(vendor.failure().unwrap().0, "Processing", "an untracked error still counts");
        assert_eq!(vendor.kind(), Kind::Transient);
        assert_eq!(r.apps[0].kind(), Kind::Recipe);
    }

    #[test]
    fn a_failed_parse_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        std::fs::write(&path, r#"{ "ok": false, "error": "RunIndex 5 is out of range" }"#).unwrap();
        let err = read_report(&path, Path::new("YLog.log")).unwrap_err().to_string();
        assert!(err.contains("out of range"), "{err}");
    }

    #[test]
    fn classifies_by_stage_and_message() {
        assert_eq!(classify("Pre-Download Script", "Response status code does not indicate success: 502 (Bad Gateway)."), Kind::Transient);
        assert_eq!(classify("Download", "The operation has timed out."), Kind::Transient);
        assert_eq!(classify("Download", "Response status code does not indicate success: 404 (Not Found)."), Kind::Recipe);
        assert_eq!(classify("Download", "(403) Forbidden. Just a moment..."), Kind::Recipe, "a bot check keeps blocking; the source must change");
        assert_eq!(classify("Version Validation", "Version contains invalid characters"), Kind::Recipe);
        assert_eq!(classify("Intune Upload", "Failed to upload application to Intune"), Kind::Environment);
        assert_eq!(classify("Download", "Response status code does not indicate success: 401 (Unauthorized)."), Kind::Environment);
        assert!(Kind::Recipe.checked_by_default() && !Kind::Transient.checked_by_default() && !Kind::Environment.checked_by_default());
    }

    #[test]
    fn evidence_names_the_run_the_stage_and_the_lines() {
        let r = report();
        let e = evidence(&r, &r.apps[0]);
        assert!(e.contains("11/25/2026 08:00:06") && e.contains("`notepadplusplus`") && e.contains("at version v8.9"), "{e}");
        assert!(e.contains("Stage: Version Validation") && e.contains("Starting update for notepadplusplus"), "{e}");
    }

    #[test]
    fn parse_refuses_a_yardstick_without_the_parser() {
        let d = crate::workspace::fake_workspace(Some("developmentOnly: true\n"));
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        std::fs::write(d.path().join(LOG_FILE), "x").unwrap();
        let err = parse_spec(&ws, Path::new("pwsh.exe"), &d.path().join(LOG_FILE), None, &d.path().join("ylog")).err().unwrap().to_string();
        assert!(err.contains("YardstickLog.psm1"), "{err}");
    }

    /// Runs the embedded script with the real parser against `ylog/fixture-ylog.txt`
    /// (a `.log` name would be git-ignored).
    /// Needs pwsh and a Yardstick clone: set YSTUDIO_YARDSTICK to its folder
    /// (C:\Intune\YardstickDev is tried by default).
    #[test]
    fn the_script_reads_a_log_with_yardsticks_parser() {
        let yardstick = std::env::var_os("YSTUDIO_YARDSTICK").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Intune\YardstickDev"));
        let Some(pwsh) = crate::process::which("pwsh") else { return };
        if !yardstick.join(MODULE).is_file() {
            return;
        }
        let d = crate::workspace::fake_workspace(Some("developmentOnly: true\n"));
        std::fs::create_dir_all(d.path().join("Modules")).unwrap();
        std::fs::copy(yardstick.join(MODULE), d.path().join(MODULE)).unwrap();
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        let log = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"src\ylog\fixture-ylog.txt");
        for (run, expect_failed) in [(None, vec!["notepadplusplus", "vendorsite", "uploader"]), (Some(0), vec!["hxd"])] {
            let parse = parse_spec(&ws, &pwsh, &log, run, &d.path().join("ylog")).unwrap();
            crate::process::run_capture(&parse.spec).unwrap();
            let r = read_report(&parse.result, &log).unwrap();
            assert_eq!(r.runs.len(), 2);
            assert_eq!(r.failed().map(|a| a.id.as_str()).collect::<Vec<_>>(), expect_failed);
        }
        let parse = parse_spec(&ws, &pwsh, &log, None, &d.path().join("ylog")).unwrap();
        crate::process::run_capture(&parse.spec).unwrap();
        let r = read_report(&parse.result, &log).unwrap();
        let kinds: Vec<Kind> = r.failed().map(App::kind).collect();
        assert_eq!(kinds, [Kind::Recipe, Kind::Transient, Kind::Environment]);
    }
}
