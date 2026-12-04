//! Settings → Test machine: the Hyper-V virtual machine live install tests run
//! in. Its settings, what the Studio knows about the built VM, whether live
//! tests use it by default, a read-only check of this computer, and building
//! the VM. Nothing here calls Hyper-V: the build runs in the elevated worker.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::{self, RichText, Ui};
use ystudio_core::vm::{self, BuildResult, CheckLevel, CheckReport, VmState, iso::Edition};

use super::settings::{GROUP_GAP, form_row};
use crate::app::{JobKind, StudioApp};
use crate::theme::{self, FluentText as _};

pub struct VmUiState {
    check: CheckState,
    /// The built VM's record, read when the Studio starts and written after a build.
    pub state: Option<VmState>,
    /// Where that record is kept.
    state_path: PathBuf,
    /// The build confirmation, while it is open: whether its box is ticked.
    build_modal: Option<bool>,
    /// A confirmed build waiting for the elevated session.
    pending_build: bool,
    /// The most recent build job.
    pub build_job: Option<u64>,
    /// The editions in the chosen ISO, read once per path.
    editions: Option<(PathBuf, Result<Vec<Edition>, String>)>,
}

impl Default for VmUiState {
    fn default() -> Self {
        let state_path = VmState::default_path();
        // Tests never read this computer's real record.
        let state = if cfg!(test) { None } else { VmState::load_from(&state_path) };
        Self { check: CheckState::Idle, state, state_path, build_modal: None, pending_build: false, build_job: None, editions: None }
    }
}

impl VmUiState {
    #[cfg(test)]
    pub(crate) fn with_state_for_tests(state: Option<VmState>, dir: &Path) -> Self {
        Self { state, state_path: dir.join("vm-state.json"), ..Self::default() }
    }
}

/// The built VM is recorded with its clean checkpoint, under the name the settings use.
pub fn ready(app: &StudioApp) -> bool {
    app.vm_ui.state.as_ref().is_some_and(|s| s.ready(&app.settings.vm))
}

/// Where a run's live tests go: the run's own choice, else the default (the VM
/// once it is ready, if the settings prefer it). Err when the run chose the VM
/// and it is not ready: its consent covered the VM only, so this computer is never used instead.
pub fn live_target(app: &StudioApp, choice: Option<bool>) -> Result<vm::TestTarget, String> {
    match choice {
        Some(true) if ready(app) => Ok(vm::TestTarget::Vm),
        Some(true) => Err(format!("The test VM '{}' is not ready, and this run's live tests were to run in it.", app.settings.vm.name)),
        Some(false) => Ok(vm::TestTarget::ThisComputer),
        None => Ok(vm::default_target(&app.settings.vm, app.vm_ui.state.as_ref())),
    }
}

/// The consent dialogs' *Run … in the test VM* box, shown once the VM is ready
/// and ticked by default when the settings prefer it. A change becomes `choice`.
/// Returns whether the live test goes to the VM.
pub fn choice_checkbox(ui: &mut Ui, settings: &vm::VmSettings, ready: bool, choice: &mut Option<bool>, label: &str) -> bool {
    if !ready {
        return false;
    }
    let mut in_vm = choice.unwrap_or(settings.prefer);
    let hover = if settings.prefer {
        "The default (Settings > Test machine). Untick to install on this computer instead, this time only."
    } else {
        "Live tests run on this computer by default (Settings > Test machine). Tick to use the VM this time."
    };
    if ui.checkbox(&mut in_vm, format!("{label} '{}'", settings.name)).on_hover_text(hover).changed() {
        *choice = Some(in_vm);
    }
    in_vm
}

/// A VM test saved the clean checkpoint again (after installing what the harness needs).
pub fn checkpoint_saved(app: &mut StudioApp, unix: u64) {
    let Some(state) = app.vm_ui.state.as_mut() else { return };
    state.checkpoint_unix = unix;
    if let Err(e) = state.save_to(&app.vm_ui.state_path) {
        app.error(format!("The VM's clean checkpoint was saved again, but its record could not be updated: {e:#}"));
    }
}

/// A build is waiting for elevation or running, so the elevated session must stay.
pub fn building(app: &StudioApp) -> bool {
    app.vm_ui.pending_build || app.job_running(|k| matches!(k, JobKind::VmBuild))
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
    if app.vm_ui.state.is_none() {
        build_row(app, ui);
    }
}

fn build_row(app: &mut StudioApp, ui: &mut Ui) {
    let problems = app.settings.vm.problems();
    let busy = building(app);
    let mut open = false;
    form_row(ui, "", None, |ui| {
        ui.horizontal(|ui| {
            let r = ui
                .add_enabled(problems.is_empty() && !busy, egui::Button::new("\u{E710}  Build the VM\u{2026}"))
                .on_hover_text("Creates the VM from your ISO, sets Windows up in it and saves the clean checkpoint. Asks for administrator approval once.");
            let r = if busy { r.on_disabled_hover_text("A build is under way.") } else { r.on_disabled_hover_text("Fix the settings marked below first.") };
            open = r.clicked();
            if app.vm_ui.pending_build {
                ui.spinner();
                ui.label("Waiting for administrator approval\u{2026}");
            } else if busy {
                ui.spinner();
                ui.label("Building the VM. It takes 20 to 40 minutes; its progress is in the console.");
            }
        });
    });
    if open {
        app.vm_ui.build_modal = Some(false);
    }
}

/// The build confirmation. Building adds a switch and a NAT network to this
/// computer, so it says so and asks once.
pub fn build_modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some(mut ack) = app.vm_ui.build_modal else { return };
    let s = app.settings.vm.clone();
    let (mut start, mut cancel) = (false, false);
    egui::Modal::new(egui::Id::unique("vm-build-modal")).show(ctx, |ui| {
        ui.set_max_width(580.0);
        ui.label(RichText::new("Build the test VM").heading());
        ui.label("The Studio builds a Windows 11 virtual machine for live install tests. Windows asks for administrator approval once.");
        ui.add_space(6.0);
        let media = s.media.as_ref().and_then(|m| m.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        egui::Grid::new("vm-build-grid").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            for (label, value) in [
                ("VM", format!("{}: {} processors, {} GB memory, up to {} GB disk", s.name, s.cpus, s.memory_gb, s.disk_gb)),
                ("Windows", format!("{} from {media}", s.edition)),
                ("Kept in", s.folder.join(&s.name).display().to_string()),
                ("Network", format!("A new internal switch '{}' with NAT on {}", s.switch_name, s.nat_prefix)),
                ("Takes", "20 to 40 minutes. You can keep working meanwhile.".to_string()),
            ] {
                ui.label(label);
                ui.add(egui::Label::new(RichText::new(value).semibold()).wrap());
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "The VM gets a local administrator with a random password, kept encrypted for your account in a folder only \
                 administrators can open, and signs in to its desktop by itself. Automatic updates are off: the Studio installs \
                 them. Nothing else on this computer is changed, and no other VM, switch or NAT network is touched.",
            )
            .small()
            .weak(),
        );
        ui.separator();
        ui.checkbox(&mut ack, format!("I understand this adds the switch '{}' and a NAT network to this computer.", s.switch_name));
        ui.horizontal(|ui| {
            start = theme::primary(ui, ack, "Build").clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    app.vm_ui.build_modal = Some(ack);
    if cancel {
        app.vm_ui.build_modal = None;
    }
    if start && ack {
        app.vm_ui.build_modal = None;
        app.vm_ui.pending_build = true;
        crate::elevation::begin(app);
    }
}

/// Starts a confirmed build once the elevated session is up.
pub fn poll(app: &mut StudioApp) {
    if !app.vm_ui.pending_build {
        return;
    }
    use crate::elevation::State;
    let started = match &app.elevation {
        State::Waiting { .. } => return,
        State::Off => Err("The elevated session closed before the build started.".to_string()),
        State::Unavailable(reason) => Err(reason.clone()),
        State::Ready { session, .. } => session.vm_build(&app.settings.vm, Some(app.waker.clone())).map_err(|e| format!("{e:#}")),
    };
    app.vm_ui.pending_build = false;
    match started {
        Ok(proc) => {
            let id = app.add_job(proc, JobKind::VmBuild);
            app.vm_ui.build_job = Some(id);
        }
        Err(why) => app.error(format!("The test VM was not built: {why}")),
    }
}

/// A build ended: record the VM it made, or say why it did not.
pub fn build_finished(app: &mut StudioApp, id: u64) {
    let Some(job) = app.job(id) else { return };
    let result = BuildResult::from_lines(job.proc.lines.iter().map(|l| l.text.as_str()));
    let cancelled = job.proc.cancelled;
    let name = app.settings.vm.name.clone();
    match result.as_ref().and_then(|r| r.state(&name)) {
        Some(state) => {
            if let Err(e) = state.save_to(&app.vm_ui.state_path) {
                app.error(format!("The VM was built, but its record could not be saved: {e:#}"));
            }
            app.vm_ui.state = Some(state);
            let r = result.unwrap_or_default();
            let mut note = format!("{name} is ready.");
            if !r.online {
                note += " It could not reach the internet, so tests that download installers will fail until it can.";
            }
            app.notify(note);
        }
        None if cancelled => app.error("The VM build was cancelled. The next build removes what it left behind."),
        None => {
            let why = result.map(|r| r.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "it stopped without a result; its output is in the console".into());
            app.error(format!("The test VM was not built: {why}"));
        }
    }
}

fn settings_rows(app: &mut StudioApp, ui: &mut Ui) {
    let mut save = false;
    // Renaming or moving a built VM would leave the old one behind.
    let built = app.vm_ui.state.is_some();
    let locked = "Fixed once the VM is built.";
    let s = &mut app.settings.vm;
    let cache = &mut app.vm_ui.editions;

    form_row(ui, "Use it for live tests", Some("Which machine a live test installs on."), |ui| {
        save |= ui.checkbox(&mut s.prefer, "Run live tests in the VM once it is ready").changed();
        let note = if s.prefer {
            "Until it is ready, live tests run on this computer."
        } else {
            "Live tests run on this computer; you can choose the VM for a run in its consent dialog."
        };
        ui.label(RichText::new(note).small().weak());
    });
    form_row(ui, "Windows media", Some("Your organisation's volume-license Windows 11 ISO. The VM is built from it."), |ui| {
        ui.horizontal(|ui| {
            let shown = s.media.as_ref().map(|m| m.display().to_string()).unwrap_or_else(|| "No ISO chosen".into());
            ui.add(egui::Label::new(RichText::new(shown).weak()).truncate());
        });
        ui.horizontal(|ui| {
            if ui.button("\u{E8E5}  Choose ISO…").clicked()
                && let Some(p) = rfd::FileDialog::new().set_title("Choose the Windows 11 ISO").add_filter("Disc images", &["iso"]).pick_file()
            {
                if let Ok(found) = editions_in(cache, &p)
                    && let Some(pick) = pick_edition(&s.edition, &found)
                {
                    s.edition = pick;
                }
                s.media = Some(p);
                save = true;
            }
            if s.media.is_some() && ui.button("Clear").clicked() {
                s.media = None;
                save = true;
            }
        });
    });
    form_row(ui, "Edition", Some("Which Windows 11 edition in the ISO the VM runs. Volume-license media usually carries several."), |ui| {
        save |= edition_picker(ui, s, cache, built);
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

/// The editions in an ISO, read once per path.
fn editions_in(cache: &mut Option<(PathBuf, Result<Vec<Edition>, String>)>, iso: &Path) -> Result<Vec<Edition>, String> {
    if cache.as_ref().is_none_or(|(p, _)| p != iso) {
        // The first cause is the plain reason; the path is already on screen.
        let read = vm::iso::editions(iso).map_err(|e| e.chain().nth(1).map_or_else(|| e.to_string(), ToString::to_string));
        *cache = Some((iso.to_path_buf(), read));
    }
    cache.as_ref().map(|(_, r)| r.clone()).unwrap_or_else(|| Err(String::new()))
}

/// The 64-bit editions the VM can be built from.
fn x64_names(found: &[Edition]) -> Vec<String> {
    found.iter().filter(|e| e.x64).map(|e| e.name.clone()).collect()
}

/// The edition to switch to when a new ISO lacks the current one: Enterprise
/// if it has it, else its first 64-bit edition. None keeps the current one.
pub(crate) fn pick_edition(current: &str, found: &[Edition]) -> Option<String> {
    let names = x64_names(found);
    if names.iter().any(|n| n == current) {
        return None;
    }
    names.iter().find(|n| *n == vm::DEFAULT_EDITION).or(names.first()).cloned()
}

/// The edition row: a dropdown when the ISO holds several. Returns whether the setting changed.
fn edition_picker(ui: &mut Ui, s: &mut vm::VmSettings, cache: &mut Option<(PathBuf, Result<Vec<Edition>, String>)>, built: bool) -> bool {
    let Some(media) = s.media.clone() else {
        ui.label(RichText::new(format!("{} (choose an ISO to see what it holds)", s.edition)).weak());
        return false;
    };
    let found = match editions_in(cache, &media) {
        Ok(found) => found,
        Err(why) => {
            ui.label(&s.edition);
            ui.label(RichText::new(format!("The editions in this ISO could not be read: {why}. The build checks for this edition by name.")).small().color(theme::amber()));
            return false;
        }
    };
    let names = x64_names(&found);
    let mut changed = false;
    match names.len() {
        0 => {
            ui.label(RichText::new("This ISO has no 64-bit edition of Windows, which the VM needs.").color(theme::red()));
            return false;
        }
        1 if names[0] == s.edition => {
            ui.label(&s.edition);
        }
        _ => {
            ui.add_enabled_ui(!built, |ui| {
                egui::ComboBox::from_id_salt("vm-edition").selected_text(&s.edition).width(280.0).show_ui(ui, |ui| {
                    for name in &names {
                        changed |= ui.selectable_value(&mut s.edition, name.clone(), name).changed();
                    }
                });
            })
            .response
            .on_disabled_hover_text("Fixed once the VM is built.");
        }
    }
    let chosen = found.iter().find(|e| e.x64 && e.name == s.edition);
    match chosen {
        None => {
            ui.label(RichText::new(format!("This ISO has no '{}'. Choose an edition.", s.edition)).small().color(theme::amber()));
        }
        Some(e) if !(e.edition_id.starts_with("Enterprise") || e.edition_id.starts_with("Education")) => {
            ui.label(RichText::new("Some Intune policies apply only to Enterprise and Education, so tests of them need one of those.").small().weak());
        }
        Some(_) => {}
    }
    changed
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
        let (dir, mut app) = fake_app();
        app.view = View::Settings;
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        render(&mut app, "vm-not-built", 1400, 2400);
        app.vm_ui.check = CheckState::Done(Box::new(serde_json::from_str::<CheckReport>(REPORT).unwrap()));
        render(&mut app, "vm-report", 1400, 2400);
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(2)), dir.path());
        render(&mut app, "vm-ready", 1400, 2400);
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(30)), dir.path());
        render(&mut app, "vm-stale", 1400, 2400);
        render(&mut app, "vm-narrow", 900, 600);
    }

    fn edition(name: &str, id: &str, x64: bool) -> ystudio_core::vm::iso::Edition {
        ystudio_core::vm::iso::Edition { index: 1, name: name.into(), edition_id: id.into(), x64 }
    }

    #[test]
    fn a_new_iso_keeps_the_edition_or_prefers_enterprise() {
        let both = [edition("Windows 11 Pro", "Professional", true), edition("Windows 11 Enterprise", "Enterprise", true)];
        assert_eq!(super::pick_edition("Windows 11 Pro", &both), None);
        assert_eq!(super::pick_edition("Windows 11 Education", &both).as_deref(), Some("Windows 11 Enterprise"));
        let pro = [edition("Windows 11 Enterprise", "Enterprise", false), edition("Windows 11 Pro", "Professional", true)];
        assert_eq!(super::pick_edition("Windows 11 Enterprise", &pro).as_deref(), Some("Windows 11 Pro"));
        assert_eq!(super::pick_edition("Windows 11 Enterprise", &[]), None);
    }

    #[test]
    fn the_edition_row_offers_the_isos_editions_or_says_why_not() {
        let (dir, mut app) = fake_app();
        app.view = View::Settings;
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        // Not a real ISO: the row says the editions could not be read.
        usable(&mut app, dir.path());
        render(&mut app, "vm-edition-unreadable", 1400, 2400);
        assert!(matches!(&app.vm_ui.editions, Some((_, Err(_)))));
        let iso = app.settings.vm.media.clone().unwrap();
        let found = vec![
            edition("Windows 11 Education", "Education", true),
            edition("Windows 11 Enterprise", "Enterprise", true),
            edition("Windows 11 Pro", "Professional", true),
        ];
        app.vm_ui.editions = Some((iso, Ok(found)));
        render(&mut app, "vm-edition-dropdown", 1400, 2400);
        app.settings.vm.edition = "Windows 11 Pro".into();
        render(&mut app, "vm-edition-pro", 1400, 2400);
        app.settings.vm.edition = "Windows 11 Home".into();
        render(&mut app, "vm-edition-missing", 1400, 2400);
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

    /// Settings that pass `VmSettings::problems`, with an ISO that exists.
    fn usable(app: &mut crate::app::StudioApp, dir: &std::path::Path) {
        let iso = dir.join("win11.iso");
        std::fs::write(&iso, b"iso").unwrap();
        app.settings.vm.media = Some(iso);
    }

    #[test]
    fn the_build_dialog_renders_and_asks_for_elevation_only_when_confirmed() {
        let (dir, mut app) = fake_app();
        app.view = View::Settings;
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        usable(&mut app, dir.path());
        app.vm_ui.build_modal = Some(false);
        render(&mut app, "vm-build-modal", 1400, 1000);
        // Unticked: nothing starts, the dialog stays.
        assert!(app.vm_ui.build_modal.is_some() && !app.vm_ui.pending_build);
        assert!(matches!(app.elevation, crate::elevation::State::Off));
    }

    #[test]
    fn a_pending_build_waits_for_elevation_and_reports_a_refusal() {
        use crate::elevation::State;
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        usable(&mut app, dir.path());
        app.vm_ui.pending_build = true;
        assert!(super::building(&app), "a pending build keeps the elevated session");
        // The UAC prompt is still up: keep waiting.
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = State::Waiting { rx, since: std::time::Instant::now() };
        super::poll(&mut app);
        assert!(app.vm_ui.pending_build);
        // Declined: the build is dropped with the reason, and no job starts.
        app.elevation = State::Unavailable("The UAC prompt was declined.".into());
        super::poll(&mut app);
        assert!(!app.vm_ui.pending_build && app.jobs.is_empty());
        assert!(app.status.error && app.status.text.contains("declined"), "{}", app.status.text);
        assert!(!super::building(&app));
    }

    #[test]
    fn a_finished_build_records_the_vm_or_says_why_not() {
        use ystudio_core::process::{ProcessSpec, RunningProcess, Stream};
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        let finish = |app: &mut crate::app::StudioApp, lines: &[&str], cancel: bool| {
            let (proc, feed) = RunningProcess::remote(ProcessSpec::new("build", "powershell.exe", dir.path()), "elevated", None, Box::new(|| {}));
            let id = app.add_job(proc, super::JobKind::VmBuild);
            for l in lines {
                feed.line(Stream::Stdout, l.to_string());
            }
            if cancel {
                app.job_mut(id).unwrap().proc.cancel();
            }
            feed.exited(Some(if lines.iter().any(|l| l.contains(r#""ok":true"#)) { 0 } else { 1 }));
            let job = app.job_mut(id).unwrap();
            while job.proc.is_running() {
                job.proc.poll();
            }
            super::build_finished(app, id);
        };

        finish(&mut app, &["[10:00:00] FAILED: no edition", r#"YDS-RESULT {"ok":false,"message":"The media has no 'Windows 11 Enterprise' image."}"#], false);
        assert!(app.status.error && app.status.text.contains("has no 'Windows 11 Enterprise'"), "{}", app.status.text);
        assert!(app.vm_ui.state.is_none());

        finish(&mut app, &["[10:00:00] Creating the VM"], true);
        assert!(app.status.text.contains("cancelled"), "{}", app.status.text);

        finish(&mut app, &[r#"YDS-RESULT {"ok":true,"vmId":"0b7e","checkpointUnix":1764633600,"osBuild":"26200.7171","edition":"Windows 11 Enterprise 25H2","online":false}"#], false);
        let state = app.vm_ui.state.clone().unwrap();
        assert!(state.ready(&app.settings.vm));
        assert_eq!(VmState::load_from(&dir.path().join("vm-state.json")), Some(state));
        assert!(!app.status.error && app.status.text.contains("could not reach the internet"), "{}", app.status.text);
    }
}
