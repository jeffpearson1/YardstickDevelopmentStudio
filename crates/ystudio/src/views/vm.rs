//! Settings → Test machine: the Hyper-V virtual machine live install tests run
//! in. Its settings, what the Studio knows about the built VM, whether live
//! tests use it by default, and a read-only check of this computer. Nothing here
//! calls Hyper-V; building and using the VM go through the elevated worker.

use std::path::Path;
use std::time::SystemTime;

use eframe::egui::{self, RichText, Ui};
use ystudio_core::vm::{self, CheckLevel, CheckReport, VmState};

use super::settings::{GROUP_GAP, form_row};
use crate::app::{JobKind, StudioApp};
use crate::theme::{self, FluentText as _};

pub struct VmUiState {
    check: CheckState,
    /// The built VM's record, read when the Studio starts.
    pub state: Option<VmState>,
}

impl Default for VmUiState {
    fn default() -> Self {
        // Tests never read this computer's real record.
        let state = if cfg!(test) { None } else { VmState::load_from(&VmState::default_path()) };
        Self { check: CheckState::Idle, state }
    }
}

impl VmUiState {
    #[cfg(test)]
    pub(crate) fn with_state_for_tests(state: Option<VmState>) -> Self {
        Self { check: CheckState::Idle, state }
    }
}

#[derive(Default)]
enum CheckState {
    #[default]
    Idle,
    Running,
    Done(Box<CheckReport>),
    Failed(String),
}

pub fn card(app: &mut StudioApp, ui: &mut Ui) {
    theme::card(ui, |ui| {
        theme::section_heading(ui, "Test machine");
        ui.label(
            RichText::new(
                "Live install tests can run in a Hyper-V virtual machine instead of on this computer. Each test starts from \
                 a clean checkpoint of an up-to-date Windows 11, so nothing a recipe installs stays behind.",
            )
            .weak(),
        );
        ui.add_space(GROUP_GAP - 6.0);
        ui.spacing_mut().item_spacing.y = 8.0;
        status_row(app, ui);
        settings_rows(app, ui);
        ui.add_space(GROUP_GAP - 6.0);
        check_row(app, ui);
    });
}

fn status_row(app: &mut StudioApp, ui: &mut Ui) {
    let settings = app.settings.vm.clone();
    form_row(ui, "Virtual machine", Some("What the Studio recorded when it last built or updated the VM."), |ui| match &app.vm_ui.state {
        Some(state) if state.ready(&settings) => {
            let now = SystemTime::now();
            ui.horizontal(|ui| {
                ui.label(RichText::new("\u{E73E}").color(theme::green()));
                let os = [state.edition.as_str(), state.os_build.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
                ui.label(format!("{} is ready{}.", state.vm_name, if os.is_empty() { String::new() } else { format!(": {os}") }));
            });
            let age = match state.age_days(now) {
                0 => "today".to_string(),
                1 => "1 day ago".to_string(),
                n => format!("{n} days ago"),
            };
            ui.label(RichText::new(format!("Clean checkpoint taken {} UTC ({age}).", state.checkpoint_time())).small().weak());
            if state.stale(&settings, now) {
                ui.label(RichText::new("Its updates are due: the checkpoint is older than your reminder setting.").small().color(theme::amber()));
            }
        }
        Some(state) if !state.vm_name.eq_ignore_ascii_case(&settings.name) => {
            ui.label(
                RichText::new(format!("The Studio built '{}', but the settings now name '{}'. Live tests run on this computer.", state.vm_name, settings.name))
                    .color(theme::amber()),
            );
        }
        Some(_) => {
            ui.label(RichText::new("Built, but it has no clean checkpoint yet. Live tests run on this computer.").color(theme::amber()));
        }
        None => {
            ui.label("Not built yet. Live tests run on this computer.");
        }
    });
}

fn settings_rows(app: &mut StudioApp, ui: &mut Ui) {
    let mut save = false;
    // Renaming or moving a built VM would leave the old one behind.
    let built = app.vm_ui.state.is_some();
    let locked = "Fixed once the VM is built.";
    let s = &mut app.settings.vm;

    form_row(ui, "Use it for live tests", Some("Which machine a live test installs on."), |ui| {
        save |= ui.checkbox(&mut s.prefer, "Run live tests in the VM once it is ready").changed();
        let note = if s.prefer {
            "Until it is ready, live tests run on this computer."
        } else {
            "Live tests run on this computer; you can choose the VM for a run in its consent dialog."
        };
        ui.label(RichText::new(note).small().weak());
    });
    form_row(ui, "Windows media", Some("Your organisation's volume-license Windows 11 Enterprise ISO. The VM is built from it."), |ui| {
        ui.horizontal(|ui| {
            let shown = s.media.as_ref().map(|m| m.display().to_string()).unwrap_or_else(|| "No ISO chosen".into());
            ui.add(egui::Label::new(RichText::new(shown).weak()).truncate());
        });
        ui.horizontal(|ui| {
            if ui.button("\u{E8E5}  Choose ISO…").clicked()
                && let Some(p) = rfd::FileDialog::new().set_title("Choose the Windows 11 ISO").add_filter("Disc images", &["iso"]).pick_file()
            {
                s.media = Some(p);
                save = true;
            }
            if s.media.is_some() && ui.button("Clear").clicked() {
                s.media = None;
                save = true;
            }
        });
    });
    form_row(ui, "VM name", Some("Its name in Hyper-V Manager."), |ui| {
        let r = ui.add_enabled(!built, egui::TextEdit::singleline(&mut s.name).desired_width(240.0));
        let r = if built { r.on_disabled_hover_text(locked) } else { r };
        if r.lost_focus() {
            s.name = s.name.trim().to_string();
            save = true;
        }
    });
    form_row(ui, "VM folder", Some("Where the VM's configuration, virtual disk and checkpoints are kept."), |ui| {
        ui.add(egui::Label::new(RichText::new(s.folder.display().to_string()).weak()).truncate());
        let r = ui.add_enabled(!built, egui::Button::new("\u{E8DA}  Choose folder…"));
        let r = if built { r.on_disabled_hover_text(locked) } else { r };
        if r.clicked()
            && let Some(p) = rfd::FileDialog::new().set_title("Folder for the test VM").pick_folder()
        {
            s.folder = p;
            save = true;
        }
    });
    form_row(ui, "Size", Some("Processors, memory and the virtual disk's maximum size. Windows 11 needs at least 2 processors, 4 GB and 64 GB."), |ui| {
        ui.horizontal(|ui| {
            save |= ui.add(egui::DragValue::new(&mut s.cpus).range(vm::MIN_CPUS..=64).suffix(" processors")).changed();
            save |= ui.add(egui::DragValue::new(&mut s.memory_gb).range(vm::MIN_MEMORY_GB..=256).suffix(" GB memory")).changed();
            let r = ui.add_enabled(!built, egui::DragValue::new(&mut s.disk_gb).range(vm::MIN_DISK_GB..=1024).suffix(" GB disk"));
            save |= r.changed();
            if built {
                r.on_disabled_hover_text(locked);
            }
        });
        ui.label(RichText::new("The disk grows as it fills, up to this size.").small().weak());
    });
    form_row(ui, "Network", Some("The VM reaches the internet through NAT on a private network of its own, so it never joins this computer's network."), |ui| {
        let r = ui.add_enabled(!built, egui::TextEdit::singleline(&mut s.nat_prefix).desired_width(160.0));
        let r = if built { r.on_disabled_hover_text(locked) } else { r };
        if r.lost_focus() {
            s.nat_prefix = s.nat_prefix.trim().to_string();
            save = true;
        }
        if let Err(e) = vm::parse_prefix(&s.nat_prefix) {
            ui.label(RichText::new(e).small().color(theme::red()));
        }
    });
    form_row(ui, "After a failed test", None, |ui| {
        save |= ui
            .checkbox(&mut s.keep_failed, "Keep a checkpoint of the VM as the test left it")
            .on_hover_text("For looking at what went wrong in Hyper-V Manager. The next test still starts from the clean checkpoint.")
            .changed();
    });
    form_row(ui, "Updates", Some("Windows updates are installed into the VM and saved as a new clean checkpoint."), |ui| {
        ui.horizontal(|ui| {
            ui.label("Remind me after");
            save |= ui.add(egui::DragValue::new(&mut s.stale_days).range(0..=90).suffix(" days")).changed();
        });
        if s.stale_days == 0 {
            ui.label(RichText::new("No reminders.").small().weak());
        }
    });
    if save {
        app.save_settings();
    }
}

fn check_row(app: &mut StudioApp, ui: &mut Ui) {
    let running = matches!(app.vm_ui.check, CheckState::Running);
    let mut start = false;
    ui.horizontal(|ui| {
        let r = theme::primary(ui, !running, "\u{E895}  Check this computer")
            .on_hover_text("Reads Hyper-V's state, your rights, processors, memory, disk space, the ISO and the networks in use. It changes nothing.");
        start = r.clicked() && !running;
        if running {
            ui.spinner();
            ui.label("Checking…");
        }
    });
    let problems = app.settings.vm.problems();
    for p in &problems {
        ui.label(RichText::new(p).small().color(theme::amber()));
    }
    if start {
        start_check(app);
    }
    match &app.vm_ui.check {
        CheckState::Idle | CheckState::Running => {}
        CheckState::Failed(e) => {
            ui.label(RichText::new(e).color(theme::red()));
        }
        CheckState::Done(report) => {
            for check in &report.checks {
                let (glyph, color) = match check.level {
                    CheckLevel::Pass => ("\u{E73E}", theme::green()),
                    CheckLevel::Warn => ("\u{E7BA}", theme::amber()),
                    CheckLevel::Fail => ("\u{E711}", theme::red()),
                    CheckLevel::Skip => ("\u{E738}", theme::grey()),
                };
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(glyph).color(color));
                    ui.add(egui::Label::new(&check.detail).wrap());
                });
            }
            let (text, color) = if report.passed() { ("This computer can run the test VM.", theme::green()) } else { ("Not ready: fix the items marked above.", theme::red()) };
            ui.label(RichText::new(text).semibold().color(color));
        }
    }
}

fn start_check(app: &mut StudioApp) {
    match vm::check_spec(&app.settings.vm, &app.pwsh(), &vm::work_dir()) {
        Ok(run) => {
            let result = run.result.clone();
            if app.start_background_job(run.spec, JobKind::VmCheck { result }).is_some() {
                app.vm_ui.check = CheckState::Running;
            }
        }
        Err(e) => app.vm_ui.check = CheckState::Failed(format!("{e:#}")),
    }
}

/// The check finished: read its report.
pub fn check_finished(app: &mut StudioApp, ok: bool, result: &Path) {
    app.vm_ui.check = match CheckReport::read(result) {
        Ok(report) => CheckState::Done(Box::new(report)),
        Err(_) if !ok => CheckState::Failed("The check stopped before it could report. Its output is in the console.".into()),
        Err(e) => CheckState::Failed(format!("{e:#}")),
    };
    let _ = std::fs::remove_file(result);
    match &app.vm_ui.check {
        CheckState::Done(report) if report.passed() => app.notify(report.summary()),
        CheckState::Done(report) => app.error(report.summary()),
        CheckState::Failed(why) => app.error(why.clone()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use ystudio_core::vm::{CLEAN_CHECKPOINT, CheckReport, VmState};

    use super::{CheckState, VmUiState};
    use crate::app::View;
    use crate::workflow::tests::{fake_app, render};

    const REPORT: &str = r#"{"ok": true, "host": {"os": "Windows Server 2025", "logical_processors": 40},
        "checks": [
          {"id": "hyperv", "level": "Pass", "detail": "Hyper-V is running on Microsoft Windows Server 2025 Standard."},
          {"id": "memory", "level": "Warn", "detail": "The VM is set to 8 GB of memory, but only 3 GB is free right now."},
          {"id": "media", "level": "Fail", "detail": "No Windows 11 media is chosen."}]}"#;

    fn built(days_old: u64) -> VmState {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        VmState {
            vm_name: "YDS-Test".into(),
            vm_id: "id".into(),
            checkpoint: CLEAN_CHECKPOINT.into(),
            checkpoint_unix: now - days_old * 86_400,
            os_build: "26200.7171".into(),
            edition: "Windows 11 Enterprise".into(),
        }
    }

    #[test]
    fn the_card_renders_not_built_ready_stale_and_a_report() {
        let (_dir, mut app) = fake_app();
        app.view = View::Settings;
        app.vm_ui = VmUiState::with_state_for_tests(None);
        render(&mut app, "vm-not-built", 1400, 2400);
        app.vm_ui.check = CheckState::Done(Box::new(serde_json::from_str::<CheckReport>(REPORT).unwrap()));
        render(&mut app, "vm-report", 1400, 2400);
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(2)));
        render(&mut app, "vm-ready", 1400, 2400);
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(30)));
        render(&mut app, "vm-stale", 1400, 2400);
        render(&mut app, "vm-narrow", 900, 600);
    }

    #[test]
    fn a_finished_check_shows_its_report_and_removes_the_file() {
        let (dir, mut app) = fake_app();
        let result = dir.path().join("result.json");
        std::fs::write(&result, REPORT).unwrap();
        super::check_finished(&mut app, true, &result);
        assert!(matches!(&app.vm_ui.check, CheckState::Done(r) if !r.passed()));
        assert!(!result.exists());
        // No report at all: the console has the reason.
        super::check_finished(&mut app, false, &result);
        assert!(matches!(&app.vm_ui.check, CheckState::Failed(e) if e.contains("console")));
    }
}
