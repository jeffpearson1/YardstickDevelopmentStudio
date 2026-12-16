//! Test Bench: the skill's testing ladder for the open recipe, from instant
//! lint to a consented live install test, with verdicts.

use eframe::egui::{self, RichText, Ui};
use ystudio_core::harness::InstallTestOptions;
use ystudio_core::recipe::RecipeDoc;
use ystudio_core::workspace::WorkspaceKind;

use crate::app::{Step, StepState, StudioApp, View, job_log};
use crate::theme::{self, FluentText as _};

pub fn show(app: &mut StudioApp, ui: &mut Ui) {
    if !super::need_recipe(app, ui) {
        return;
    }
    super::production_banner(app, ui);
    super::recipe_header(app, ui);

    let writable = app.writable();
    let id = app.recipe.as_ref().unwrap().id.clone();
    // Checks go through the shared test coordinator: they may join a run that is
    // testing other recipes, but not one that must run alone or is testing this one.
    let testing = crate::workflow::testing(app, &id);
    let single_step = !app.bench.queue.is_empty() || app.jobs.iter().any(|j| j.proc.is_running() && matches!(j.kind, crate::app::JobKind::Harness { .. }));
    let busy = testing || single_step || crate::workflow::exclusive_busy(app) || app.workflow.request.is_some();

    super::dropbox_banner(app, ui, std::slice::from_ref(&id));
    super::build_machine_banner(app, ui, std::slice::from_ref(&id));
    if matches!(app.ws.as_ref().map(|w| &w.kind), Some(WorkspaceKind::Unconfigured)) {
        theme::banner(ui, theme::amber(), |ui| {
            ui.label("This clone is not set up for development yet, so schema and lab runs may fail. Set it up from Home (Set up this clone).");
        });
    }

    egui::Panel::left("bench-steps").resizable(true).default_size(360.0).frame(theme::pane_frame()).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("bench-steps-scroll").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if theme::primary(ui, writable && !busy, RichText::new("\u{E768}  Run all checks"))
                    .on_hover_text("Lint → schema → download → package → dry run → live test, as Recipe Builder runs them. \
                                    You consent once when you start; a system-context recipe asks for UAC then too, and its live test runs in that elevated session.")
                    .clicked()
                    && save_first(app)
                {
                    crate::workflow::check_recipe(app, &id, true);
                }
                if ui.add_enabled(writable && !busy, egui::Button::new("Run safe checks"))
                    .on_hover_text("Lint → schema → download → package → dry run (-WhatIf). Nothing is installed, so there is nothing to approve.")
                    .clicked()
                    && save_first(app)
                {
                    crate::workflow::check_recipe(app, &id, false);
                }
                if testing && ui.button("\u{E71A}  Stop").on_hover_text("Stops the test run, with any other recipes it was testing").clicked() {
                    crate::workflow::stop(app, true);
                } else if single_step
                    && let Some(job) = app.bench.last_job.and_then(|j| app.job_mut(j))
                    && ui.button("\u{E71A}  Stop").clicked()
                {
                    job.proc.cancel();
                    app.bench.queue.clear();
                }
            });
            if testing {
                ui.label(RichText::new(&app.workflow.message).small().weak());
            }
            ui.add_space(10.0);
            // A checklist rather than a card per step: what each step runs is on hover.
            for step in Step::ALL {
                let state = app.step_state(&id, step);
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    let (icon, color) = match state {
                        None => ("\u{EA3A}", theme::grey()),
                        Some(StepState::Running) => ("", theme::blue()),
                        Some(StepState::Pass) => ("\u{E73E}", theme::green()),
                        Some(StepState::Warn) => ("\u{E7BA}", theme::amber()),
                        Some(StepState::Fail) => ("\u{E711}", theme::red()),
                    };
                    if state == Some(StepState::Running) {
                        // The same spinning dot as everywhere else in the Studio.
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                        theme::paint_status_dot(ui, rect.center(), ystudio_core::chat::Status::Working);
                    } else {
                        ui.label(RichText::new(icon).color(color).size(16.0));
                    }
                    let mut title = RichText::new(step.title());
                    if step == Step::Live {
                        title = title.color(theme::red());
                    }
                    let mut hover = step.detail().to_string();
                    if step == Step::Live {
                        hover += "\n\nA recipe is Validated only when every phase passes in one live run. A dry run proves the \
                                  scripts, download and detection inputs, but not the installer itself.";
                    }
                    ui.label(title).on_hover_text(hover);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let enabled = !busy && (writable || step == Step::Lint);
                        let label = if step == Step::Live { "Run live…" } else { "Run" };
                        let button = ui.add_enabled(enabled, egui::Button::new(label));
                        let button = if step == Step::Live {
                            button.on_hover_text("A live test runs with all the checks before it, through the same consent and elevated session as Run all checks.")
                        } else {
                            button
                        };
                        if button.clicked() {
                            if step == Step::Live {
                                if save_first(app) {
                                    crate::workflow::check_recipe(app, &id, true);
                                }
                            } else {
                                app.bench.queue.clear();
                                app.bench.queue_recipe = Some(id.clone());
                                app.run_step(step);
                            }
                        }
                    });
                });
            }
            ui.add_space(8.0);
            super::tenant::bench_card(app, ui);
            super::overrides::recipe_section(app, ui, &id);
        });
    });

    theme::pane(ui, |ui| {
    // Results and log.
    super::tenant::result_card(app, ui, &id);
    let result = app
        .bench
        .last_run
        .as_ref()
        .and_then(|run| run.summary.as_ref().and_then(|s| s.results.iter().find(|r| r.id == id).cloned()).map(|r| (run.clone(), r)));
    if let Some((run, result)) = &result {
        theme::card(ui, |ui| {
            let v = result.verdict();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Latest install test").semibold());
                theme::badge(ui, v.label(), theme::verdict_color(v));
                ui.label(RichText::new(&run.timestamp).small().monospace());
                if let Some(ver) = &result.version {
                    ui.label(format!("version {ver}"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("\u{E838}  Run folder").clicked() {
                        super::open_in_explorer(&run.dir);
                    }
                    if ui.small_button("\u{E823}  Open in History").clicked() {
                        app.runs_ui.select_dir(&run.dir);
                        app.view = View::Runs;
                    }
                    if matches!(v, ystudio_core::results::Verdict::Failed | ystudio_core::results::Verdict::Incomplete)
                        && ui.small_button("\u{E99A}  Ask the agent to fix").clicked()
                    {
                        let mut evidence = run.summary_md().unwrap_or_default();
                        if let Some(t) = run.transcript() {
                            let tail: Vec<&str> = t.lines().rev().take(150).collect();
                            evidence += "\n\n--- transcript tail ---\n";
                            evidence += &tail.into_iter().rev().collect::<Vec<_>>().join("\n");
                        }
                        super::chat::attach_evidence(app, &id, evidence);
                    }
                });
            });
            super::runs::phases_table(ui, result, "bench-phases");
        });
    }

    // The newest job: a check, or a tenant run.
    let last = super::tenant::latest_job(app, app.bench.last_job);
    match last.and_then(|j| app.job_mut(j)) {
        Some(job) => {
            ui.label(RichText::new(&job.proc.spec.label).semibold());
            job_log(ui, &mut job.proc, "bench");
        }
        None => {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Run the safe checks to start.").weak());
            });
        }
    }
    });
}

/// Saves the open recipe's edits so the checks test what is on screen.
fn save_first(app: &mut StudioApp) -> bool {
    !app.recipe.as_ref().is_some_and(|r| r.dirty()) || app.save_recipe()
}

/// The consent dialog in front of a live install test.
pub fn live_modal(app: &mut StudioApp, ctx: &egui::Context) {
    if !app.bench.live_modal {
        return;
    }
    let Some(r) = &app.recipe else {
        app.bench.live_modal = false;
        return;
    };
    let doc = RecipeDoc::parse(&r.text).unwrap_or_default();
    let field = |k: &str| doc.get_str(k).filter(|s| !s.trim().is_empty());
    let name = field("displayName").unwrap_or_else(|| r.id.clone());
    let mut start = false;
    let mut cancel = false;
    let ready = crate::views::vm::ready(app);
    let due = crate::views::vm::updates_due(app);
    let vm_settings = app.settings.vm.clone();
    let mut choice = app.bench.vm;
    let opts = &mut app.bench.live_options;
    egui::Modal::new(egui::Id::unique("live-modal")).show(ctx, |ui| {
        ui.set_max_width(560.0);
        ui.label(RichText::new("\u{E7BA}  Live install test").heading().color(theme::red()));
        let in_vm = crate::views::vm::choice_checkbox(ui, &vm_settings, ready, &mut choice, "Run the live test in the test VM");
        if in_vm {
            crate::views::vm::due_note(ui, due);
        }
        if in_vm {
            ui.label(format!(
                "This restores the test VM '{}' to its clean checkpoint, downloads {name}, INSTALLS it there, checks detection, \
                 UNINSTALLS it and looks for residue, then restores the VM. Nothing is installed on this computer.",
                vm_settings.name
            ));
        } else {
            ui.label(format!(
                "This downloads {name}, INSTALLS it on this machine, checks detection, UNINSTALLS it and looks for residue."
            ));
        }
        ui.add_space(6.0);
        egui::Grid::new("live-grid").num_columns(2).show(ui, |ui| {
            ui.label("Context");
            if in_vm {
                let context = field("installExperience").unwrap_or_else(|| "system (default)".into());
                ui.label(format!("{context}, as the VM's administrator - one UAC prompt to drive Hyper-V"));
            } else {
                ui.label(field("installExperience").unwrap_or_else(|| "system (default) - one UAC prompt".into()));
            }
            ui.end_row();
            ui.label("Install");
            ui.label(RichText::new(field("installScript").or_else(|| field("powerShellInstallScript").map(|_| "powerShellInstallScript".into())).unwrap_or_default()).monospace());
            ui.end_row();
            ui.label("Uninstall");
            ui.label(RichText::new(field("uninstallScript").or_else(|| field("powerShellUninstallScript").map(|_| "powerShellUninstallScript".into())).unwrap_or_default()).monospace());
            ui.end_row();
        });
        ui.separator();
        ui.checkbox(&mut opts.include_reinstall, "Also test reinstall");
        ui.checkbox(&mut opts.skip_uninstall, "Skip uninstall (leaves the app installed - not a full validation)");
        let force = egui::Checkbox::new(&mut opts.force, RichText::new("-Force: continue even if the app is already installed (may uninstall YOUR copy)").color(theme::amber()));
        ui.add_enabled(!in_vm, force).on_disabled_hover_text("Not used in the VM: it starts clean, so nothing is installed already.");
        ui.horizontal(|ui| {
            ui.label("Install timeout (min)");
            ui.add(egui::DragValue::new(&mut opts.install_timeout_minutes).range(1..=240));
            ui.label("Detection settle (s)");
            ui.add(egui::DragValue::new(&mut opts.detection_settle_seconds).range(0..=900));
        });
        if ui.small_button("Reset to recommended").clicked() {
            *opts = InstallTestOptions::live();
        }
        ui.separator();
        let place = if in_vm { "in the test VM" } else { "on this machine" };
        ui.checkbox(&mut app.bench.live_ack, format!("I consent to installing and uninstalling {name} {place}."));
        ui.horizontal(|ui| {
            if theme::primary(ui, app.bench.live_ack, RichText::new("Start live test")).clicked() {
                start = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
    });
    app.bench.vm = choice;
    if cancel {
        app.bench.live_modal = false;
        app.bench.live_ack = false;
        app.bench.vm = None;
        app.bench.queue.clear();
    }
    if start {
        app.bench.live_modal = false;
        let id = app.recipe.as_ref().unwrap().id.clone();
        app.bench.queue.clear();
        app.bench.queue_recipe = Some(id);
        app.run_step(Step::Live);
        // The choice was for this test only.
        app.bench.vm = None;
    }
}
