//! Recipe Builder's *Import Yardstick log…*: reads a run of a Yardstick log with
//! Yardstick's own parser (`ystudio_core::ylog`), lists the recipes that run
//! failed and why, and adds the chosen ones to the working list as Fix items
//! carrying their log lines. *Add and check all* then tests every one and sends
//! recipe failures to repair agents, hands-off.

use std::collections::BTreeSet;
use std::path::PathBuf;

use eframe::egui::{self, RichText, Ui};
use ystudio_core::chat::{Detail, Role};
use ystudio_core::intake::{BatchItem, ItemAction, RequestKind};
use ystudio_core::ylog::{self, App, Kind, Report};

use crate::app::{JobKind, StudioApp};
use crate::theme::{self, FluentText as _};

#[derive(Default)]
pub struct LogImport {
    /// The run being shown, once read.
    pub report: Option<Report>,
    /// Recipe ids ticked to add.
    pub picked: BTreeSet<String>,
    /// The parse running now.
    pub job: Option<u64>,
    /// The dialog is open (reading, or showing a run).
    pub open: bool,
    pub error: Option<String>,
}

/// Asks for a log file, starting where Yardstick runs for real.
pub fn choose(app: &mut StudioApp) {
    let start = app.settings.primary_production().cloned().filter(|p| p.join(ylog::LOG_FILE).is_file())
        .or_else(|| app.ws.as_ref().map(|w| w.root.clone()));
    let mut dialog = rfd::FileDialog::new().add_filter("Yardstick log", &["log"]).add_filter("All files", &["*"]);
    if let Some(dir) = start {
        dialog = dialog.set_directory(&dir).set_file_name(ylog::LOG_FILE);
    }
    if let Some(path) = dialog.pick_file() {
        read(app, path, None);
    }
}

/// Reads run `run` of `log` (`None` = the latest) in the background.
pub fn read(app: &mut StudioApp, log: PathBuf, run: Option<usize>) {
    let Some(ws) = app.ws.clone() else {
        app.error("Open a development workspace first.");
        return;
    };
    match ylog::parse_spec(&ws, &app.pwsh(), &log, run, &ylog::work_dir()) {
        Ok(parse) => {
            app.ylog.open = true;
            app.ylog.error = None;
            app.ylog.job = app.start_background_job(parse.spec, JobKind::LogImport { result: parse.result, log });
        }
        Err(e) => app.error(format!("{e:#}")),
    }
}

/// The parse ended: show the run, with the recipe problems ticked.
pub fn finished(app: &mut StudioApp, job: u64, ok: bool, result: &std::path::Path, log: &std::path::Path) {
    if app.ylog.job != Some(job) {
        return;
    }
    app.ylog.job = None;
    match ylog::read_report(result, log) {
        Ok(report) => {
            app.ylog.picked = report.failed()
                .filter(|a| a.kind().checked_by_default() && recipe_id(app, a).is_some())
                .map(|a| a.id.clone())
                .collect();
            app.ylog.report = Some(report);
        }
        Err(e) => {
            let why = if ok { format!("{e:#}") } else { format!("Reading the log failed; see the console. {e:#}") };
            app.ylog.error = Some(why);
        }
    }
}

/// The workspace's recipe for a log entry, by id.
fn recipe_id(app: &StudioApp, a: &App) -> Option<String> {
    app.recipes.iter().find(|r| r.id.eq_ignore_ascii_case(&a.id)).map(|r| r.id.clone())
}

pub fn modal(app: &mut StudioApp, ctx: &egui::Context) {
    if !app.ylog.open {
        return;
    }
    let mut close = false;
    let mut add = None;
    let mut reread = None;
    let modal = egui::Modal::new(egui::Id::unique("ylog-import")).show(ctx, |ui| {
        ui.set_width(780.0);
        ui.label(RichText::new("Import a Yardstick log").heading());
        ui.add_space(4.0);
        let reading = app.ylog.job.is_some();
        if let Some(error) = app.ylog.error.clone() {
            theme::banner(ui, theme::red(), |ui| {
                ui.label(error);
            });
        } else if reading && app.ylog.report.is_none() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading the log with Yardstick's parser…");
            });
        }
        if let Some(report) = app.ylog.report.clone() {
            reread = header(ui, &report, reading);
            ui.add_space(8.0);
            failures(app, ui, &report);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let n = app.ylog.picked.len();
            let ready = app.ylog.report.is_some() && !reading && app.writable();
            let check = theme::primary(ui, ready && n > 0, format!("Add {n} and check all"))
                .on_hover_text("Adds them to the working list, then tests each one and sends recipe failures to repair agents. Live tests ask for your consent first.");
            if check.clicked() {
                add = Some(true);
            }
            if ui.add_enabled(ready && n > 0, egui::Button::new("Add to list")).on_hover_text("Adds them as Fix items, with their log lines, without starting anything.").clicked() {
                add = Some(false);
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    });
    if modal.should_close() {
        close = true;
    }
    if let Some((log, run)) = reread {
        app.ylog.report = None;
        read(app, log, Some(run));
    }
    if let Some(check) = add {
        add_picked(app, check);
    }
    if close {
        app.ylog = LogImport::default();
    }
}

/// The log, the run picker, and what the run did. Returns a run to read instead.
fn header(ui: &mut Ui, report: &Report, reading: bool) -> Option<(PathBuf, usize)> {
    let mut pick = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(report.log.display().to_string()).small().weak());
    });
    ui.horizontal(|ui| {
        ui.label("Run");
        let latest = report.runs.len().saturating_sub(1);
        let name = |i: usize, start: &str| if i == latest { format!("{start} (latest)") } else { start.to_string() };
        ui.add_enabled_ui(!reading && report.runs.len() > 1, |ui| {
            egui::ComboBox::from_id_salt("ylog-run").selected_text(name(report.run, &report.start)).show_ui(ui, |ui| {
                for r in report.runs.iter().rev() {
                    if ui.selectable_label(r.index == report.run, name(r.index, &r.start)).clicked() && r.index != report.run {
                        pick = Some((report.log.clone(), r.index));
                    }
                }
            });
        });
        if reading {
            ui.spinner();
        }
        let failed = report.failed().count();
        let succeeded = report.apps.iter().filter(|a| a.succeeded).count();
        ui.label(RichText::new(format!("{} recipe{} · {succeeded} succeeded · {failed} failed", report.apps.len(), if report.apps.len() == 1 { "" } else { "s" })).weak());
    });
    pick
}

/// The run's failures: tick, recipe, stage, whose problem, and the error.
fn failures(app: &mut StudioApp, ui: &mut Ui, report: &Report) {
    let failed: Vec<App> = report.failed().cloned().collect();
    if failed.is_empty() {
        ui.label("Every recipe in this run succeeded.");
        return;
    }
    egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
        egui::Grid::new("ylog-failures").num_columns(5).spacing([12.0, 8.0]).striped(true).show(ui, |ui| {
            let mut all = failed.iter().filter(|a| recipe_id(app, a).is_some()).all(|a| app.ylog.picked.contains(&a.id));
            if ui.checkbox(&mut all, "").on_hover_text("Tick every recipe in this workspace").changed() {
                app.ylog.picked = if all { failed.iter().filter(|a| recipe_id(app, a).is_some()).map(|a| a.id.clone()).collect() } else { BTreeSet::new() };
            }
            for h in ["Recipe", "Stage", "Looks like", "Error"] {
                ui.label(RichText::new(h).semibold());
            }
            ui.end_row();
            for a in &failed {
                let known = recipe_id(app, a).is_some();
                let mut ticked = app.ylog.picked.contains(&a.id);
                let tick = ui.add_enabled(known, egui::Checkbox::without_text(&mut ticked));
                if tick.changed() {
                    if ticked { app.ylog.picked.insert(a.id.clone()); } else { app.ylog.picked.remove(&a.id); }
                }
                if !known {
                    tick.on_disabled_hover_text("This workspace has no recipe with this id.");
                }
                ui.vertical(|ui| {
                    ui.set_width(170.0);
                    ui.add(egui::Label::new(a.name()).truncate());
                    if a.name() != a.id {
                        ui.add(egui::Label::new(RichText::new(&a.id).small().weak()).truncate());
                    }
                });
                let (stage, message) = a.failure_summary().unwrap_or_default();
                ui.label(stage);
                let kind = a.kind();
                let color = match kind { Kind::Recipe => theme::accent(), Kind::Transient => theme::blue(), Kind::Environment => theme::grey() };
                theme::badge(ui, kind.label(), color).on_hover_text(kind.about());
                let first = message.lines().next().unwrap_or_default().to_string();
                ui.allocate_ui_with_layout(egui::vec2(280.0, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_width(280.0);
                    ui.add(egui::Label::new(RichText::new(first).small()).truncate()).on_hover_text(message);
                });
                ui.end_row();
            }
        });
    });
    ui.add_space(6.0);
    ui.label(RichText::new("Shipped recipes are copied to Recipes\\Development first; the shipped files never change.").small().weak());
}

/// Adds the ticked recipes as Fix items with their log lines, notes the failure
/// in each recipe's conversation, and with `check` starts testing them all.
fn add_picked(app: &mut StudioApp, check: bool) {
    let Some(report) = app.ylog.report.clone() else { return };
    let source = format!("YLog {}", report.short_date());
    let mut items = Vec::new();
    let picked = app.ylog.picked.clone();
    for a in report.failed().filter(|a| picked.contains(&a.id)) {
        let Some(id) = recipe_id(app, a) else { continue };
        let evidence = ylog::evidence(&report, a);
        let (stage, message) = a.failure_summary().unwrap_or_default();
        let first = message.lines().next().unwrap_or_default().to_string();
        super::chat::say(app, &id, Role::Studio, format!("Failed in the Yardstick run of {} at {stage}: {first}", report.start), Detail::Evidence { label: "YLog".into() });
        // A Fix sent from the chat carries the same lines.
        app.agent.prepare_fix(&id, evidence.clone());
        items.push(BatchItem {
            app: a.name().to_string(),
            existing_recipe: id,
            request: RequestKind::Update,
            action: ItemAction::Fix,
            version: a.version.clone().unwrap_or_default(),
            evidence,
            source: source.clone(),
            ..Default::default()
        });
    }
    let count = items.len();
    app.ylog = LogImport::default();
    let targets = super::batch::add_log_failures(app, items);
    app.view = crate::app::View::Batch;
    if check && !targets.is_empty() {
        crate::workflow::request(app, crate::workflow::Request::BatchRepair(targets));
    } else {
        app.notify(format!("Added {count} recipe{} from the Yardstick log.", if count == 1 { "" } else { "s" }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tests::{fake_app, render};

    const RESULT: &str = r#"{ "ok": true,
      "runs": [{ "index": 0, "start": "11/24/2026 08:00:01" }, { "index": 1, "start": "11/25/2026 08:00:06" }],
      "run": 1, "start": "11/25/2026 08:00:06",
      "apps": [
        { "id": "broken", "displayName": "Broken App", "version": "v8.9", "succeeded": false,
          "failures": [{ "stage": "Version Validation", "message": "Version contains invalid characters: 'v8.9'" }], "errors": [],
          "lines": ["08:00:19 Starting update for broken...", "08:00:21 [broken] ERROR: Version Validation failed: Version contains invalid characters: 'v8.9'"] },
        { "id": "app", "displayName": "App", "succeeded": false,
          "failures": [{ "stage": "Pre-Download Script", "message": "Response status code does not indicate success: 502 (Bad Gateway)." }], "errors": [], "lines": [] },
        { "id": "missing", "succeeded": false,
          "failures": [{ "stage": "Intune Upload", "message": "Failed to upload application to Intune: 401 (Unauthorized)" }], "errors": [], "lines": [] },
        { "id": "present", "displayName": "Present", "version": "1.0", "succeeded": true, "failures": [], "errors": [], "lines": [] }
      ] }"#;

    fn opened(app: &mut StudioApp) {
        let dir = tempfile::tempdir().unwrap();
        let result = dir.path().join("result.json");
        std::fs::write(&result, RESULT).unwrap();
        app.ylog.open = true;
        app.ylog.job = Some(99);
        finished(app, 99, true, &result, std::path::Path::new(r"C:\Yardstick\YLog.log"));
    }

    #[test]
    fn a_log_run_lists_its_failures_with_recipe_problems_ticked() {
        let (_dir, mut app) = fake_app();
        opened(&mut app);
        let report = app.ylog.report.as_ref().unwrap();
        assert_eq!(report.failed().count(), 3);
        // The 502 looks transient and "missing" has no recipe here: only "broken" is ticked.
        assert_eq!(app.ylog.picked.iter().map(String::as_str).collect::<Vec<_>>(), ["broken"]);
        render(&mut app, "ylog-import", 1400, 900);
        render(&mut app, "ylog-import-narrow", 1100, 680);
    }

    #[test]
    fn adding_makes_fix_items_with_the_log_lines_and_check_all_repairs_them() {
        let (_dir, mut app) = fake_app();
        opened(&mut app);
        app.ylog.picked.insert("app".into());
        add_picked(&mut app, false);
        let b = app.batch.batch.as_ref().unwrap();
        let broken = b.items.iter().find(|i| i.existing_recipe == "broken").unwrap();
        assert_eq!((broken.action, broken.source.as_str(), broken.version.as_str()), (ItemAction::Fix, "YLog 11/25", "v8.9"));
        assert!(broken.evidence.contains("Stage: Version Validation") && broken.evidence.contains("Starting update for broken"));
        assert_eq!(b.items.len(), 2);
        // The conversation records where the failure came from, and a Fix sent there carries the lines.
        let t = app.chat.threads.iter().find(|t| t.key == "broken").unwrap();
        assert!(matches!(t.messages[0].detail, Detail::Evidence { .. }) && t.messages[0].text.contains("Version Validation"));
        app.agent.focus("broken");
        assert!(app.agent.draft.evidence.contains("Version Validation"));

        // Adding again with "check all": no duplicates, and the repairs are requested.
        opened(&mut app);
        add_picked(&mut app, true);
        let b = app.batch.batch.as_ref().unwrap();
        assert_eq!(b.items.len(), 2);
        let Some(crate::workflow::Request::BatchRepair(targets)) = &app.workflow.request else { panic!("no repair request") };
        assert_eq!(targets.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["broken"]);
        assert_eq!(targets[0].items.len(), 1);
        // A repair agent sees the production failure as well as the harness output.
        let production = super::super::batch::log_evidence(&app, &targets[0].items);
        assert!(production.contains("Production Yardstick run of 11/25/2026 08:00:06"));
        assert!(!app.ylog.open, "the dialog closes");
    }
}
