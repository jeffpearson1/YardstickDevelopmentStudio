//! `yds-cli test`: the Studio's checks in order, stopping at the first failure,
//! then optionally the live install test in the test VM or on this computer.
//! A passing live test is recorded in the validation ledger, as in the Studio.

use std::io::IsTerminal;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::json;
use ystudio_core::elevation::{LaunchError, Session};
use ystudio_core::harness::{self, Consent, InstallTestOptions};
use ystudio_core::lint::{Diagnostic, Severity};
use ystudio_core::pipeline::{self, Judgement, Step};
use ystudio_core::process::{RunningProcess, Stream};
use ystudio_core::settings::Settings;
use ystudio_core::validation::Ledger;
use ystudio_core::vm::{self, TestTarget, VmState};
use ystudio_core::results;
use ystudio_core::workspace::Workspace;

use crate::{BLOCKED, FAILED, OK, Out};

pub struct Options {
    pub live: bool,
    /// `Some(true)` for the test VM, `Some(false)` for this computer, `None`
    /// for the Studio's default.
    pub vm: Option<bool>,
    pub from: Step,
}

pub fn diagnostic_line(d: &Diagnostic) -> String {
    let severity = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        _ => "info",
    };
    match &d.field {
        Some(field) => format!("  {severity}: {field}: {}", d.message),
        None => format!("  {severity}: {}", d.message),
    }
}

pub fn diagnostics_json(diagnostics: &[Diagnostic]) -> Vec<serde_json::Value> {
    diagnostics
        .iter()
        .map(|d| json!({ "severity": format!("{:?}", d.severity).to_lowercase(), "field": d.field, "message": d.message }))
        .collect()
}

/// Where live tests go by default, in words.
pub fn default_target_text() -> String {
    let settings = Settings::load();
    let state = VmState::load_from(&VmState::default_path());
    match vm::default_target(&settings.vm, state.as_ref()) {
        TestTarget::Vm => format!("the test VM '{}'", settings.vm.name),
        TestTarget::ThisComputer if state.as_ref().is_some_and(|s| s.ready(&settings.vm)) => {
            format!("this computer (the test VM '{}' is ready; pass --vm to use it)", settings.vm.name)
        }
        TestTarget::ThisComputer => "this computer (no test VM is ready)".into(),
    }
}

/// Runs a started process to the end, echoing its output.
pub(crate) fn drive(out: &Out, mut proc: RunningProcess) -> (bool, String) {
    let mut sent = 0;
    loop {
        proc.poll();
        for line in &proc.lines[sent..] {
            // The Studio's own notes ("> command", "Exited with code …") stay at the margin.
            match line.stream {
                Stream::Studio => out.line(&line.text),
                _ => out.line(&format!("    {}", line.text)),
            }
        }
        sent = proc.lines.len();
        if !proc.is_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    (proc.succeeded(), proc.text())
}

/// The live test's machine: the one asked for, else the Studio's default.
fn target(settings: &Settings, asked: Option<bool>) -> Result<TestTarget> {
    let state = VmState::load_from(&VmState::default_path());
    let ready = state.as_ref().is_some_and(|s| s.ready(&settings.vm));
    match asked {
        Some(true) if ready => Ok(TestTarget::Vm),
        Some(true) => bail!("The test VM '{}' is not ready. Build it in the Studio (Settings > Test machine), or pass --this-computer.", settings.vm.name),
        Some(false) => Ok(TestTarget::ThisComputer),
        None => Ok(vm::default_target(&settings.vm, state.as_ref())),
    }
}

/// The UAC prompt for this one test. Declining is the user's answer, not an error in the recipe.
fn elevate(out: &Out, why: &str) -> Result<Session> {
    out.line(&format!("> Asking for UAC approval to {why}."));
    Session::launch(ystudio_core::elevation::foreground_window(), None).map_err(|e| match e {
        LaunchError::Declined => anyhow::anyhow!("The UAC prompt was declined, so the live test did not run."),
        LaunchError::Failed(why) => anyhow::anyhow!("Could not start the elevated session: {why}"),
    })
}

/// A user-scope recipe on this computer installs without elevation, so there
/// is no UAC prompt to stand for consent: a person must type it.
fn confirm_here(out: &Out, id: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("{id} installs for the signed-in user, which needs your typed confirmation on this computer. Run it in the test VM with --vm, or run yds-cli yourself in a terminal.");
    }
    out.line(&format!("The live test installs and uninstalls {id} for you on THIS computer. Type yes to go ahead:"));
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim().eq_ignore_ascii_case("yes") { Ok(()) } else { bail!("Not confirmed, so the live test did not run.") }
}

/// The live install test, then its verdict from the harness's evidence.
fn live(out: &Out, ws: &Workspace, settings: &Settings, id: &str, path: &Path, asked: Option<bool>) -> Result<Judgement> {
    let target = target(settings, asked)?;
    let started = SystemTime::now();
    // The session must outlive the test: closing it stops the worker and the test.
    let mut session = None;
    let proc = match target {
        TestTarget::Vm => {
            let s = session.insert(elevate(out, &format!("run the live install test of {id} in the test VM '{}'", settings.vm.name))?);
            s.vm_test(ws, path, &InstallTestOptions::live(), settings, None)?
        }
        TestTarget::ThisComputer if harness::runs_elevated(path) => {
            let s = session.insert(elevate(out, &format!("install and uninstall {id} on THIS computer as a system-context live test"))?);
            s.install_test(ws, path, &InstallTestOptions::live(), settings, None)?
        }
        TestTarget::ThisComputer => {
            confirm_here(out, id)?;
            let action = Step::Live.action(path).expect("the live step has a harness action");
            let pwsh = harness::powershell_exe(settings.powershell_path.as_deref());
            RunningProcess::spawn(harness::build(ws, &action, Consent::Confirmed, &pwsh)?, None)?
        }
    };
    let (ok, text) = drive(out, proc);
    drop(session);
    // A VM test that installed what the harness needs saved the clean checkpoint again.
    if let Some(unix) = vm::recheckpointed(text.lines()) {
        let state_path = VmState::default_path();
        if let Some(mut state) = VmState::load_from(&state_path) {
            state.checkpoint_unix = unix;
            if let Err(e) = state.save_to(&state_path) {
                out.line(&format!("warning: the VM's clean checkpoint was saved again, but its record could not be updated: {e:#}"));
            }
        }
    }
    let run = results::newest_run_since(&ws.layout.harness_artifacts, started);
    let judgement = pipeline::judge(Step::Live, id, ok, run.as_ref(), &text);
    if judgement.passed
        && let Some(run) = &run
        && let Some(result) = run.summary.as_ref().and_then(|s| s.results.iter().find(|r| r.id.eq_ignore_ascii_case(id)))
    {
        let mut ledger = Ledger::load(&ws.layout.harness_artifacts);
        let recorded = ledger.record(id, path, started, result.verdict(), &run.timestamp, Some(run.dir.clone()))?;
        if recorded {
            ledger.save().context("recording the validation")?;
        } else {
            out.line(&format!("warning: {id} changed while it was being tested, so this run does not validate it. Test it again."));
        }
    }
    Ok(judgement)
}

/// A step that runs the harness on this computer, unelevated (never a live test).
fn harness_step(out: &Out, ws: &Workspace, settings: &Settings, id: &str, path: &Path, step: Step) -> Result<Judgement> {
    let action = step.action(path).expect("lint runs in process");
    let pwsh = harness::powershell_exe(settings.powershell_path.as_deref());
    let spec = harness::build(ws, &action, Consent::None, &pwsh)?;
    let started = SystemTime::now();
    let (ok, text) = drive(out, RunningProcess::spawn(spec, None)?);
    let run = if step == Step::DryRun { results::newest_run_since(&ws.layout.harness_artifacts, started) } else { None };
    Ok(pipeline::judge(step, id, ok, run.as_ref(), &text))
}

fn lint_step(out: &Out, ws: &Workspace, id: &str, path: &Path) -> Result<(Judgement, Vec<Diagnostic>)> {
    let text = ystudio_core::read_text(path)?;
    let diagnostics = pipeline::lint(ws, &text, id);
    for d in &diagnostics {
        out.line(&diagnostic_line(d));
    }
    let passed = pipeline::lint_passes(&diagnostics);
    let errors: Vec<&str> = diagnostics.iter().filter(|d| d.severity == Severity::Error).map(|d| d.message.as_str()).collect();
    let summary = if passed { format!("{}: passed", Step::Lint.title()) } else { format!("{}: {}", Step::Lint.title(), errors.join("; ")) };
    let warning = diagnostics.iter().any(|d| d.severity == Severity::Warning);
    Ok((Judgement { passed, warning, summary, blocked: false }, diagnostics))
}

pub fn run(out: &Out, ws: &Workspace, settings: &Settings, id: &str, path: &Path, options: &Options) -> Result<u8> {
    let mut steps = Vec::new();
    let mut lint_diagnostics = Vec::new();
    let mut code = OK;
    for step in Step::ALL.into_iter().filter(|s| *s >= options.from) {
        if step == Step::Live && !options.live {
            break;
        }
        out.line(&format!("== {} · {id}", step.title()));
        let judged = match step {
            Step::Lint => lint_step(out, ws, id, path).map(|(j, d)| {
                lint_diagnostics = d;
                j
            }),
            Step::Live => live(out, ws, settings, id, path, options.vm),
            _ => harness_step(out, ws, settings, id, path, step),
        };
        let judgement = match judged {
            Ok(j) => j,
            // Could not run (UAC declined, VM not ready, no consent): not the recipe's fault.
            Err(e) => {
                out.line(&format!("{}: blocked: {e:#}", step.title()));
                steps.push(json!({ "step": step.key(), "passed": false, "blocked": true, "summary": format!("{e:#}") }));
                code = BLOCKED;
                break;
            }
        };
        let mark = if judgement.blocked { "BLOCKED" } else if !judgement.passed { "FAILED" } else if judgement.warning { "passed with warnings" } else { "passed" };
        let detail = judgement.summary.strip_prefix(&format!("{}: ", step.title())).unwrap_or(&judgement.summary);
        if detail == "passed" {
            out.line(&format!("{}: {mark}", step.title()));
        } else {
            out.line(&format!("{}: {mark}: {detail}", step.title()));
        }
        steps.push(json!({ "step": step.key(), "passed": judgement.passed, "warning": judgement.warning, "blocked": judgement.blocked, "summary": judgement.summary }));
        if !judgement.passed {
            // This computer, not the recipe (a build tool Yardstick could not get, MSI 1618, ...).
            code = if judgement.blocked { BLOCKED } else { FAILED };
            break;
        }
    }
    let completion = Ledger::load(&ws.layout.harness_artifacts).completion(id, path);
    out.line(&format!("{id}: {}", crate::completion_text(&completion)));
    if code == OK && !options.live {
        out.line("The safe checks passed. Add --live to run the live install test, which validates the recipe for Publish.");
    }
    out.result(json!({
        "id": id,
        "path": path,
        "passed": code == OK,
        "blocked": code == BLOCKED,
        "steps": steps,
        "lint": diagnostics_json(&lint_diagnostics),
        "validation": crate::completion_json(&completion),
    }));
    Ok(code)
}
