//! `yds-cli tenant`: the Studio's optional "Run on tenant" for one recipe. A real
//! Yardstick run uploads the development recipe to Intune as a test app, after
//! the read-only connection check has resolved the test groups.
//!
//! The Studio asks for confirmation in a dialog; here the gates are that
//! tenant validation is turned on in the Studio's settings and that the recipe
//! passed its live install test and is unchanged since, the same rule as
//! `yds-cli publish`. The settings' "after the run" choice is followed, except
//! that a removal the settings want asked about is left for the Studio.

use std::path::Path;
use std::time::SystemTime;

use anyhow::{Result, bail};
use serde_json::json;
use ystudio_core::harness;
use ystudio_core::process::RunningProcess;
use ystudio_core::settings::{Settings, TenantAfterRun};
use ystudio_core::tenant::run::{self, Restored, RunOptions, RunResult, TenantConsent, TenantLedger};
use ystudio_core::tenant::{self, PreflightReport};
use ystudio_core::validation::Ledger;
use ystudio_core::workspace::Workspace;

use crate::{BLOCKED, FAILED, OK, Out};

fn drive(out: &Out, proc: RunningProcess) -> bool {
    crate::test::drive(out, proc).0
}

/// The read-only connection check, which resolves the test groups to ids.
fn check(out: &Out, ws: &Workspace, settings: &Settings, pwsh: &Path) -> Result<PreflightReport> {
    out.line("== Tenant connection check");
    let prepared = tenant::preflight_spec(ws, &settings.tenant, pwsh, &tenant::work_dir())?;
    let ok = drive(out, RunningProcess::spawn(prepared.spec, None)?);
    let report = PreflightReport::read(&prepared.result);
    let _ = std::fs::remove_file(&prepared.result);
    match report {
        Ok(report) => Ok(report),
        Err(e) if ok => Err(e),
        Err(_) => bail!("The connection check stopped before it could report; its output is above."),
    }
}

fn remove(out: &Out, ws: &Workspace, settings: &Settings, id: &str, pwsh: &Path, ledger: &mut TenantLedger) -> Result<()> {
    let Some(record) = ledger.get(id).cloned() else { return Ok(()) };
    out.line(&format!("== Removing {} from Intune, as the settings ask", record.app_name));
    let prepared = run::remove_spec(ws, &settings.tenant, &record, TenantConsent::Confirmed, pwsh, &tenant::work_dir())?;
    let ok = drive(out, RunningProcess::spawn(prepared.spec, None)?);
    let result = run::RemoveResult::read(&prepared.result);
    let _ = std::fs::remove_file(&prepared.result);
    match result {
        Ok(r) if r.removed() => {
            if ledger.mark_removed(id) {
                ledger.save()?;
            }
            out.line(&r.summary());
            Ok(())
        }
        Ok(r) => bail!("Nothing was removed: {}", r.summary()),
        Err(e) if ok => Err(e),
        Err(_) => bail!("The removal stopped before it could report. Check Intune for the test app."),
    }
}

pub fn run(out: &Out, ws: &Workspace, settings: &Settings, id: &str, force_reupload: bool) -> Result<u8> {
    if !settings.tenant.enabled {
        bail!("Tenant validation is off. Turn it on and connect this clone in the Studio (Settings > Tenant validation) first.");
    }
    let path = ws.development_recipe_path(id);
    if !path.is_file() {
        bail!("Only a recipe in Recipes\\Development runs on the tenant, and {id} is not there. Use yds-cli develop {id} first.");
    }
    let completion = Ledger::load(&ws.layout.harness_artifacts).completion(id, &path);
    if !completion.is_complete() {
        let why = format!("{id} does not run on the tenant until it passes its live install test: it is {}. Run yds-cli test {id} --live.", crate::completion_text(&completion));
        out.line(&why);
        out.result(json!({ "id": id, "ran": false, "reason": why, "validation": crate::completion_json(&completion) }));
        return Ok(FAILED);
    }
    let pwsh = harness::powershell_exe(settings.powershell_path.as_deref());
    let report = check(out, ws, settings, &pwsh)?;
    if !report.passed() {
        bail!("The tenant connection check did not pass, so nothing was uploaded: {}", report.summary());
    }
    let options = RunOptions {
        force_reupload,
        team: ystudio_core::overrides::load_team(ws, &settings.production_paths),
        studio: settings.overrides.clone(),
    };
    out.line(&format!("== Tenant run · {id}"));
    let started = SystemTime::now();
    let prepared = run::run_spec(ws, &settings.tenant, id, options, &report.groups, TenantConsent::Confirmed, &pwsh, &tenant::work_dir())?;
    out.line(&format!("> Uploading {id} to the tenant as {}", prepared.app_name));
    // The overrides file is staged now: put it back whatever happens next.
    let ok = match RunningProcess::spawn(prepared.spec, None) {
        Ok(proc) => drive(out, proc),
        Err(e) => {
            let _ = run::restore_overrides(&prepared.dir);
            return Err(e);
        }
    };
    match run::restore_overrides(&prepared.dir) {
        Ok(Restored::LeftAlone(why)) => out.line(&format!("warning: {why}")),
        Ok(_) => {}
        Err(e) => out.line(&format!("warning: could not restore Local\\recipeOverrides.yaml: {e:#}")),
    }
    let result = RunResult::read(&prepared.result);
    let _ = std::fs::remove_file(&prepared.result);
    let result = match result {
        Ok(result) => result,
        Err(_) if !ok => bail!("The run stopped before it could report. Check Intune for a partly uploaded app named '{}…'.", run::TEST_PREFIX),
        Err(e) => return Err(e),
    };
    let mut ledger = TenantLedger::load(&ws.layout.harness_artifacts);
    if ledger.record_run(id, &path, started, settings.tenant.tenant_id.trim(), &result, &result.started_utc)? {
        ledger.save()?;
    }
    let code = if result.refused() {
        out.line(&format!("Nothing was uploaded: {}", result.summary()));
        BLOCKED
    } else if result.passed() {
        out.line(&format!("{id} ran on the tenant: {}", result.summary()));
        OK
    } else {
        out.line(&format!("The tenant run of {id} found a problem: {}", result.summary()));
        FAILED
    };
    let mut removed = false;
    if settings.tenant.after_run == TenantAfterRun::Remove && !result.refused() {
        if settings.tenant.ask_before_remove {
            out.line("The settings ask before removing test apps, so it was left in Intune; remove it from the recipe's Test tab in the Studio.");
        } else {
            remove(out, ws, settings, id, &pwsh, &mut ledger)?;
            removed = true;
        }
    }
    out.result(json!({
        "id": id,
        "ran": !result.refused(),
        "passed": result.passed(),
        "summary": result.summary(),
        "app": prepared.app_name,
        "removed": removed,
    }));
    Ok(code)
}
