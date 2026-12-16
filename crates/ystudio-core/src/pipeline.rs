//! The checks a recipe goes through before it counts as validated, cheapest
//! first, shared by the Studio's coordinator and `yds-cli`. Each harness step's
//! zero exit code is not enough on its own: dry and live runs must leave
//! matching, fresh evidence in the harness's run folder.

use std::path::{Path, PathBuf};

use crate::lint::{Diagnostic, Severity};
use crate::harness::{HarnessAction, InstallTestOptions, LabStage};
use crate::lint::{self, LintContext};
use crate::recipe::RecipeDoc;
use crate::results::{InstallRun, RecipeResult, Verdict};
use crate::workspace::Workspace;

/// Test Bench pipeline steps, cheapest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Step {
    Lint,
    Schema,
    Download,
    Package,
    DryRun,
    Live,
}

impl Step {
    pub const ALL: [Step; 6] = [Step::Lint, Step::Schema, Step::Download, Step::Package, Step::DryRun, Step::Live];

    pub fn title(self) -> &'static str {
        match self {
            Step::Lint => "Studio lint",
            Step::Schema => "Schema validation",
            Step::Download => "Lab: download",
            Step::Package => "Lab: package",
            Step::DryRun => "Install test (dry run)",
            Step::Live => "Install test (LIVE)",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Step::Lint => "Instant in-process checks ported from Test-RecipeSchema plus skill rules.",
            Step::Schema => "Test-RecipeSchema.ps1 - the authoritative validator.",
            Step::Download => "Invoke-RecipeLab.ps1 -Stage Download: runs the scripts and downloads the payload.",
            Step::Package => "Invoke-RecipeLab.ps1 -Stage Package: builds the .intunewin (needs IntuneWin32App).",
            Step::DryRun => "Invoke-RecipeInstallTest.ps1 -WhatIf -NoElevate -DiscardInstaller: everything except install/uninstall.",
            Step::Live => "Installs, detects, uninstalls and checks residue on THIS machine. Needs your consent.",
        }
    }

    /// A short lower-case name for command lines and JSON.
    pub fn key(self) -> &'static str {
        match self {
            Step::Lint => "lint",
            Step::Schema => "schema",
            Step::Download => "download",
            Step::Package => "package",
            Step::DryRun => "dry-run",
            Step::Live => "live",
        }
    }

    /// The harness command for a safe step, or for a live test the harness
    /// runs itself (`no_elevate`: a user-scope recipe, unelevated). `None` for
    /// the in-process lint.
    pub fn action(self, recipe: &Path) -> Option<HarnessAction> {
        let recipe = recipe.to_path_buf();
        Some(match self {
            Step::Lint => return None,
            Step::Schema => HarnessAction::Schema { recipe },
            Step::Download => HarnessAction::Lab { recipe, stage: LabStage::Download },
            Step::Package => HarnessAction::Lab { recipe, stage: LabStage::Package },
            Step::DryRun => HarnessAction::InstallTest { recipes: vec![recipe], options: InstallTestOptions::dry_run() },
            // User scope: the harness must never raise a UAC prompt of its own.
            Step::Live => HarnessAction::InstallTest { recipes: vec![recipe], options: InstallTestOptions { no_elevate: true, ..InstallTestOptions::live() } },
        })
    }
}

/// The Studio's in-process lint of `text` as the recipe `id`, with `base:`
/// resolved the way the harness does (the development copy first).
pub fn lint(ws: &Workspace, text: &str, id: &str) -> Vec<Diagnostic> {
    let base = RecipeDoc::parse(text)
        .ok()
        .and_then(|d| d.get_str("base").map(|b| b.trim().to_string()))
        .filter(|b| !b.is_empty())
        .and_then(|b| ws.find_recipe(&b))
        .and_then(|p| RecipeDoc::load(&p).ok());
    let icon_exists = |name: &str| ws.icon_exists(name);
    let ctx = LintContext { file_id: Some(id), icon_exists: Some(&icon_exists), base: base.as_ref(), shared_recipe: true };
    let mut diags = lint::lint_text(text, &ctx);
    diags.sort_by_key(|d| d.severity);
    diags
}

/// The recipe a test runs: the development copy when there is one, else the
/// shipped recipe.
pub fn recipe_path(ws: &Workspace, id: &str) -> Option<PathBuf> {
    let development = ws.development_recipe_path(id);
    if development.is_file() { Some(development) } else { ws.find_recipe(id) }
}

/// A zero exit code is not sufficient: dry/live runs must contain matching, fresh evidence.
pub fn evidence_passes(step: Step, ok: bool, result: Option<&RecipeResult>) -> bool {
    ok && match step {
        Step::Live => result.is_some_and(|r| matches!(r.verdict(), Verdict::Validated | Verdict::ValidatedWithWarnings)),
        Step::DryRun => result.is_some_and(|r| r.verdict() == Verdict::DryRunPassed),
        _ => true,
    }
}

/// How one harness step went for recipe `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Judgement {
    pub passed: bool,
    /// Passed, but the harness warned (residue, for example).
    pub warning: bool,
    /// One line: the step and why it failed or what it found.
    pub summary: String,
    /// Failed because of this computer or its setup (see [`environmental`]),
    /// not the recipe: no edit to the recipe can fix it.
    pub blocked: bool,
}

/// Judges a finished harness step. `run` is the newest install-test run since
/// the step started (dry and live runs only); `output` is the step's log, for
/// a failure with no harness evidence.
pub fn judge(step: Step, id: &str, ok: bool, run: Option<&InstallRun>, output: &str) -> Judgement {
    let result = run.and_then(|r| r.summary.as_ref()).and_then(|s| s.results.iter().find(|r| r.id.eq_ignore_ascii_case(id)));
    let evidence_step = matches!(step, Step::DryRun | Step::Live);
    let passed = evidence_passes(step, ok, result) && (!evidence_step || run.is_some_and(|r| r.error.is_none()));
    let warning = passed && result.is_some_and(|r| r.verdict() == Verdict::ValidatedWithWarnings);
    let evidence = match result {
        Some(r) => format!("{output}\n{r:?}"),
        None => output.to_string(),
    };
    let blocked = !passed && environmental(&evidence);
    let why = match result {
        // A build tool Yardstick could not get says more than the phase it stopped.
        _ if !passed && build_machine_problem(&evidence).is_some() => build_machine_problem(&evidence).unwrap_or_default(),
        Some(r) => r.problems(),
        None if evidence_step && ok => "no matching harness evidence".into(),
        None if passed => "passed".into(),
        None => last_error(output),
    };
    Judgement { passed, warning, summary: format!("{}: {why}", step.title()), blocked }
}

/// Whether lint found errors (warnings still pass).
pub fn lint_passes(diagnostics: &[Diagnostic]) -> bool {
    lint::count(diagnostics, Severity::Error) == 0
}

/// The last line of a step's log that mentions an error, else its last line.
pub fn last_error(text: &str) -> String {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("> ") && !l.starts_with("Exited with code"));
    let lines: Vec<&str> = lines.collect();
    let line = lines.iter().rev().find(|l| l.to_ascii_lowercase().contains("error")).or(lines.last());
    line.map_or_else(|| "no output".into(), |l| l.to_string())
}

/// Phrases in a failed step's output that mean the environment failed, not the
/// recipe. No repair agent can fix them, so the Studio does not send one and
/// `yds-cli` reports the test as blocked rather than failed.
pub fn environmental(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["msi 1618", "exit code 1618", "exitcode: 1618", "another installation is already in progress",
        "access is denied", "requires elevation", "elevation was cancelled", "user canceled", "user cancelled",
        "intunewin32app module is not", "no licensed installer", "no installer found in",
        "already installed", "already detected", "elevated worker ended", "refused by the elevated worker",
        // The VM test script failed before or around the harness: the VM, not the recipe.
        "yds-result {\"ok\":false",
        // manualDownload media the user has to stage: no agent can fix that.
        "no softwaredropbox path is configured", "nothing is staged in the software dropbox",
        // A build tool the recipe declares in buildTools that Yardstick could not get.
        "build machine:"].iter().any(|s| text.contains(s))
}

/// Yardstick's report that this computer lacks a build tool the recipe declares
/// in `buildTools` and could not get it (`Get-YardstickBuildTool`): the first
/// such line, from `Build machine:` on.
pub fn build_machine_problem(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let at = line.find("Build machine:")?;
        Some(line[at..].trim_end_matches(['"', ',', ')', '}']).trim().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::{Phase, Summary};

    fn run(phases: &[(&str, &str)]) -> InstallRun {
        let result = RecipeResult {
            id: "app".into(),
            overall: "Pass".into(),
            phases: phases.iter().map(|(n, s)| Phase { name: Some((*n).into()), status: (*s).into(), ..Default::default() }).collect(),
            ..Default::default()
        };
        InstallRun { dir: PathBuf::from("run"), timestamp: String::new(), summary: Some(Summary { results: vec![result], ..Default::default() }), error: None }
    }

    #[test]
    fn a_live_step_passes_only_with_a_validating_result_for_the_recipe() {
        let live = [("Schema", "Pass"), ("Download", "Pass"), ("PreDetect", "Pass"), ("Install", "Pass"), ("PostInstallDetect", "Pass"), ("Uninstall", "Pass"), ("PostUninstallDetect", "Pass"), ("Residue", "Warn")];
        let good = judge(Step::Live, "APP", true, Some(&run(&live)), "");
        assert!(good.passed && good.warning, "{good:?}");
        assert!(!judge(Step::Live, "other", true, Some(&run(&live)), "").passed, "another recipe's result is not evidence");
        assert!(!judge(Step::Live, "app", true, None, "").passed, "no run, no evidence");
        assert!(!judge(Step::Live, "app", false, Some(&run(&live)), "").passed, "a failed exit code fails");
        let failed = [("Install", "Pass"), ("PostInstallDetect", "Fail")];
        let bad = judge(Step::Live, "app", true, Some(&run(&failed)), "");
        assert!(!bad.passed && bad.summary.contains("PostInstallDetect"), "{bad:?}");
    }

    #[test]
    fn safe_steps_pass_on_their_exit_code_and_name_the_last_error() {
        assert!(judge(Step::Schema, "app", true, None, "").passed);
        let failed = judge(Step::Download, "app", false, None, "fetching\nERROR: 404 Not Found\nexit");
        assert!(!failed.passed);
        assert_eq!(failed.summary, "Lab: download: ERROR: 404 Not Found");
        assert_eq!(Step::Lint.action(Path::new("a.yaml")), None);
        assert!(matches!(Step::Live.action(Path::new("a.yaml")), Some(HarnessAction::InstallTest { options, .. }) if options.no_elevate && !options.what_if));
        assert!(!failed.blocked, "a 404 is the recipe's to fix");
    }

    #[test]
    fn a_build_tool_yardstick_could_not_get_blocks_and_is_named() {
        let output = "== Lab\nDownloading...\nBuild machine: 7-Zip is not installed, and Yardstick could not download its pinned copy into 'C:\\Y\\Tools': timed out\nExited with code 1";
        let judged = judge(Step::Download, "app", false, None, output);
        assert!(!judged.passed && judged.blocked, "{judged:?}");
        assert_eq!(judged.summary, "Lab: download: Build machine: 7-Zip is not installed, and Yardstick could not download its pinned copy into 'C:\\Y\\Tools': timed out");
        assert_eq!(build_machine_problem("  error: \"Build machine: 7-Zip (7z.exe) was not found.\","), Some("Build machine: 7-Zip (7z.exe) was not found.".into()));
        assert_eq!(build_machine_problem("all good"), None);
    }

    #[test]
    fn environmental_failures_are_not_the_recipes() {
        assert!(environmental("MSI exit code 1618"));
        assert!(environmental("App already installed; refusing without -Force"));
        assert!(environmental("Recipe sets manualDownload but no SoftwareDropbox path is configured in preferences.yaml."));
        assert!(environmental("Nothing is staged in the software dropbox for 'autodeskrevit' (folder 'Revit')."));
        assert!(environmental("Build machine: 7-Zip is not installed"));
        assert!(!environmental("PostInstallDetect failed: wrong detection rule"));
    }
}
