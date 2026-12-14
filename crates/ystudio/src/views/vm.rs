//! Settings → Test machine: the Hyper-V virtual machine live install tests run
//! in. Its settings, what the Studio knows about the built VM, whether live
//! tests use it by default, a read-only check of this computer, and building
//! the VM. Nothing here calls Hyper-V: the build runs in the elevated worker.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::{self, RichText, Ui};
use ystudio_core::vm::{self, BuildResult, CheckLevel, CheckReport, MoveResult, UpdateResult, VmState, iso::Edition};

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
    /// The move confirmation, while it is open: the folder chosen.
    move_modal: Option<PathBuf>,
    /// A confirmed build, update or move waiting for the elevated session.
    pending: Option<Pending>,
    /// The most recent build or update job.
    pub build_job: Option<u64>,
    /// The editions in the chosen ISO, read once per path.
    editions: Option<(PathBuf, Result<Vec<Edition>, String>)>,
}

impl Default for VmUiState {
    fn default() -> Self {
        let state_path = VmState::default_path();
        // Tests never read this computer's real record.
        let state = if cfg!(test) { None } else { VmState::load_from(&state_path) };
        Self { check: CheckState::Idle, state, state_path, build_modal: None, move_modal: None, pending: None, build_job: None, editions: None }
    }
}

/// What a confirmed VM job will do once the elevated session is up.
#[derive(Debug, Clone, PartialEq)]
enum Pending {
    /// A build; a rebuild names the recorded VM's id, which it replaces.
    Build { replace_id: Option<String> },
    Update,
    /// Moves the VM to this folder (the new VM folder setting).
    Move { to: PathBuf },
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

/// A build or update is waiting for elevation or running, so the elevated session must stay.
pub fn busy(app: &StudioApp) -> bool {
    app.vm_ui.pending.is_some() || app.job_running(|k| matches!(k, JobKind::VmBuild | JobKind::VmUpdate | JobKind::VmMove))
}

/// What the busy VM job is doing, for the elevated session's status: "building", "updating" or "moving".
pub fn busy_doing(app: &StudioApp) -> &'static str {
    if matches!(app.vm_ui.pending, Some(Pending::Update)) || app.job_running(|k| matches!(k, JobKind::VmUpdate)) {
        "updating"
    } else if matches!(app.vm_ui.pending, Some(Pending::Move { .. })) || app.job_running(|k| matches!(k, JobKind::VmMove)) {
        "moving"
    } else {
        "building"
    }
}

/// The ready VM's clean checkpoint is older than the reminder setting: its age in days.
pub fn updates_due(app: &StudioApp) -> Option<u64> {
    let state = app.vm_ui.state.as_ref().filter(|s| s.ready(&app.settings.vm))?;
    let now = SystemTime::now();
    state.stale(&app.settings.vm, now).then(|| state.age_days(now))
}

/// The consent dialogs' reminder under the VM box, when the VM's updates are due.
pub fn due_note(ui: &mut Ui, due: Option<u64>) {
    if let Some(days) = due {
        ui.label(
            RichText::new(format!(
                "The VM's clean checkpoint is {days} days old, so it lacks recent Windows updates. Install them in Settings > Test machine."
            ))
            .small()
            .color(theme::amber()),
        );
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
                ui.label(RichText::new("Its updates are due: the checkpoint is older than your reminder setting. Install them below.").small().color(theme::amber()));
            }
        }
        Some(state) if !state.vm_name.eq_ignore_ascii_case(&settings.name) => {
            ui.label(
                RichText::new(format!("The Studio built '{}', but the settings now name '{}'. Live tests run on this computer.", state.vm_name, settings.name))
                    .color(theme::amber()),
            );
        }
        Some(_) => {
            ui.label(RichText::new("Built, but it has no clean checkpoint. Rebuild it to use it. Live tests run on this computer.").color(theme::amber()));
        }
        None => {
            ui.label("Not built yet. Live tests run on this computer.");
        }
    });
    actions_row(app, ui);
}

/// Build, or once built: install updates and rebuild.
fn actions_row(app: &mut StudioApp, ui: &mut Ui) {
    let problems = app.settings.vm.problems();
    let busy = busy(app);
    let built = app.vm_ui.state.is_some();
    let ready = ready(app);
    let doing = busy_doing(app);
    let (mut open, mut update) = (false, false);
    form_row(ui, "", None, |ui| {
        ui.horizontal(|ui| {
            let busy_why = format!("The VM is {doing}.");
            if built {
                let r = ui
                    .add_enabled(ready && !busy, egui::Button::new("\u{E895}  Install updates now"))
                    .on_hover_text(
                        "Starts the VM from its clean checkpoint, installs Windows updates (restarting it as often as they need), then saves \
                         the clean checkpoint again. Asks for administrator approval once. Tests wait while it runs.",
                    );
                update = if busy { r.on_disabled_hover_text(&busy_why) } else { r.on_disabled_hover_text("The VM has no clean checkpoint to update. Rebuild it.") }.clicked();
            }
            let label = if built { "\u{E72C}  Rebuild\u{2026}" } else { "\u{E710}  Build the VM\u{2026}" };
            let r = ui.add_enabled(problems.is_empty() && !busy, egui::Button::new(label)).on_hover_text(if built {
                "Removes the VM and its checkpoints, then builds it again from your ISO. Asks for administrator approval once."
            } else {
                "Creates the VM from your ISO, sets Windows up in it and saves the clean checkpoint. Asks for administrator approval once."
            });
            open = if busy { r.on_disabled_hover_text(&busy_why) } else { r.on_disabled_hover_text("Fix the settings marked below first.") }.clicked();
            if app.vm_ui.pending.is_some() {
                ui.spinner();
                ui.label("Waiting for administrator approval\u{2026}");
            } else if busy && doing == "updating" {
                ui.spinner();
                ui.label("Installing updates in the VM. It can take an hour or more; its progress is in the console.");
            } else if busy && doing == "moving" {
                ui.spinner();
                ui.label("Moving the VM to its new folder. Its progress is in the console.");
            } else if busy {
                ui.spinner();
                ui.label("Building the VM. It takes 20 to 40 minutes; its progress is in the console.");
            }
        });
    });
    if open {
        app.vm_ui.build_modal = Some(false);
    }
    if update {
        app.vm_ui.pending = Some(Pending::Update);
        crate::elevation::begin(app);
    }
}

/// The build confirmation. Building adds a switch and a NAT network to this
/// computer, so it says so and asks once.
pub fn build_modal(app: &mut StudioApp, ctx: &egui::Context) {
    move_modal(app, ctx);
    let Some(mut ack) = app.vm_ui.build_modal else { return };
    let s = app.settings.vm.clone();
    // A rebuild replaces the recorded VM, matched by its Hyper-V id.
    let replace_id = app.vm_ui.state.as_ref().map(|st| st.vm_id.clone()).filter(|id| !id.is_empty());
    let (mut start, mut cancel) = (false, false);
    egui::Modal::new(egui::Id::unique("vm-build-modal")).show(ctx, |ui| {
        ui.set_max_width(580.0);
        ui.label(RichText::new(if replace_id.is_some() { "Rebuild the test VM" } else { "Build the test VM" }).heading());
        ui.label("The Studio builds a Windows 11 virtual machine for live install tests. Windows asks for administrator approval once.");
        if replace_id.is_some() {
            ui.label(
                RichText::new(format!(
                    "This first removes '{}' with all its checkpoints, including any kept from failed tests. Live tests run on this computer until the new VM is ready.",
                    s.name
                ))
                .color(theme::amber()),
            );
        }
        ui.add_space(6.0);
        let media = s.media.as_ref().and_then(|m| m.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        egui::Grid::new("vm-build-grid").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            for (label, value) in [
                ("VM", format!("{}: {} processors, {} GB memory, up to {} GB disk", s.name, s.cpus, s.memory_gb, s.disk_gb)),
                ("Windows", format!("{} from {media}", s.edition)),
                ("Kept in", s.folder.join(&s.name).display().to_string()),
                ("Network", if replace_id.is_some() { format!("The internal switch '{}' with NAT on {}, kept as it is", s.switch_name, s.nat_prefix) } else { format!("A new internal switch '{}' with NAT on {}", s.switch_name, s.nat_prefix) }),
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
        let understood = if replace_id.is_some() { format!("I understand this removes '{}' and all its checkpoints first.", s.name) } else { format!("I understand this adds the switch '{}' and a NAT network to this computer.", s.switch_name) };
        ui.checkbox(&mut ack, understood);
        ui.horizontal(|ui| {
            start = theme::primary(ui, ack, if replace_id.is_some() { "Rebuild" } else { "Build" }).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    app.vm_ui.build_modal = Some(ack);
    if cancel {
        app.vm_ui.build_modal = None;
    }
    if start && ack {
        app.vm_ui.build_modal = None;
        app.vm_ui.pending = Some(Pending::Build { replace_id });
        crate::elevation::begin(app);
    }
}

/// The move confirmation: from where to where, and what moves.
fn move_modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some(to) = app.vm_ui.move_modal.clone() else { return };
    let s = app.settings.vm.clone();
    let (mut start, mut cancel) = (false, false);
    egui::Modal::new(egui::Id::unique("vm-move-modal")).show(ctx, |ui| {
        ui.set_max_width(560.0);
        ui.label(RichText::new("Move the test VM").heading());
        ui.label("The Studio moves the VM's virtual disk, configuration and checkpoints to the new folder. Windows asks for administrator approval once.");
        ui.add_space(6.0);
        egui::Grid::new("vm-move-grid").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            for (label, value) in [("From", s.folder.join(&s.name)), ("To", to.join(&s.name))] {
                ui.label(label);
                ui.add(egui::Label::new(RichText::new(value.display().to_string()).semibold()).wrap());
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "It waits for a test or update that is using the VM, checks there is room first, and removes the old folder once it is empty. \
                 Moving to another drive copies everything, so it can take a while.",
            )
            .small()
            .weak(),
        );
        ui.separator();
        ui.horizontal(|ui| {
            start = theme::primary(ui, true, "Move").clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    if cancel {
        app.vm_ui.move_modal = None;
    }
    if start {
        app.vm_ui.move_modal = None;
        app.vm_ui.pending = Some(Pending::Move { to });
        crate::elevation::begin(app);
    }
}

/// Starts a confirmed build or update once the elevated session is up.
pub fn poll(app: &mut StudioApp) {
    let Some(pending) = app.vm_ui.pending.clone() else { return };
    let what = match pending {
        Pending::Update => "updated",
        Pending::Move { .. } => "moved",
        Pending::Build { .. } => "built",
    };
    use crate::elevation::State;
    let started = match &app.elevation {
        State::Waiting { .. } => return,
        State::Off => Err(format!("The elevated session closed before the VM was {what}.")),
        State::Unavailable(reason) => Err(reason.clone()),
        State::Ready { session, .. } => match &pending {
            Pending::Build { replace_id } => session.vm_build(&app.settings.vm, replace_id.as_deref(), Some(app.waker.clone())),
            Pending::Update => session.vm_update(&app.settings.vm, Some(app.waker.clone())),
            Pending::Move { to } => session.vm_move(&app.settings.vm, to, Some(app.waker.clone())),
        }
        .map_err(|e| format!("{e:#}")),
    };
    app.vm_ui.pending = None;
    match started {
        Ok(proc) => {
            let kind = match pending {
                Pending::Update => JobKind::VmUpdate,
                Pending::Move { .. } => JobKind::VmMove,
                Pending::Build { .. } => JobKind::VmBuild,
            };
            let id = app.add_job(proc, kind);
            app.vm_ui.build_job = Some(id);
        }
        Err(why) => app.error(format!("The test VM was not {what}: {why}")),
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
            let r = result.unwrap_or_default();
            if r.replaced {
                // The rebuild removed the old VM before it failed, so there is no VM to record.
                app.vm_ui.state = None;
                let _ = std::fs::remove_file(&app.vm_ui.state_path);
            }
            let why = Some(r.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "it stopped without a result; its output is in the console".into());
            app.error(format!("The test VM was not built: {why}"));
        }
    }
}

/// A move ended: point the VM folder setting at the new folder, or say why it did not move.
pub fn move_finished(app: &mut StudioApp, id: u64) {
    let Some(job) = app.job(id) else { return };
    let result = MoveResult::from_lines(job.proc.lines.iter().map(|l| l.text.as_str()));
    let cancelled = job.proc.cancelled;
    match result {
        Some(r) if r.ok && !r.folder.is_empty() => {
            app.settings.vm.folder = PathBuf::from(&r.folder);
            app.save_settings();
            app.notify(format!("{} is now kept in {}.", app.settings.vm.name, app.settings.vm.folder.join(&app.settings.vm.name).display()));
        }
        _ if cancelled => app.error("The VM move was cancelled. Hyper-V finishes or undoes a move it started; check Hyper-V Manager before moving it again."),
        r => {
            let why = r.map(|r| r.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "it stopped without a result; its output is in the console".into());
            app.error(format!("The test VM was not moved: {why}"));
        }
    }
}

/// An update ended: record its new checkpoint, or say why it did not save one.
pub fn update_finished(app: &mut StudioApp, id: u64) {
    let Some(job) = app.job(id) else { return };
    let result = UpdateResult::from_lines(job.proc.lines.iter().map(|l| l.text.as_str()));
    let cancelled = job.proc.cancelled;
    let name = app.settings.vm.name.clone();
    let next = result.as_ref().zip(app.vm_ui.state.as_ref()).and_then(|(r, s)| r.apply(s));
    match (next, result) {
        (Some(state), Some(r)) => {
            if let Err(e) = state.save_to(&app.vm_ui.state_path) {
                app.error(format!("The VM was updated, but its record could not be saved: {e:#}"));
            }
            let build = state.os_build.clone();
            app.vm_ui.state = Some(state);
            let mut note = match r.installed {
                0 => format!("{name} was already up to date (build {build}). Its clean checkpoint was saved again."),
                1 => format!("{name} installed 1 update and is at build {build}."),
                n => format!("{name} installed {n} updates and is at build {build}."),
            };
            if !r.failed.is_empty() {
                note += &format!(" {} did not install; the console lists them.", r.failed.len());
            }
            app.notify(note);
        }
        _ if cancelled => app.error("The VM update was cancelled. Its clean checkpoint is as it was; the next test restores the VM to it."),
        (None, Some(r)) if r.ok => app.error("The VM update finished for a VM other than the one the Studio recorded. Rebuild the VM."),
        (_, r) => {
            let why = r.map(|r| r.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "it stopped without a result; its output is in the console".into());
            app.error(format!("The test VM was not updated: {why} Its clean checkpoint is as it was."));
        }
    }
}

fn settings_rows(app: &mut StudioApp, ui: &mut Ui) {
    let mut save = false;
    // Renaming or moving a built VM would leave the old one behind.
    let built = app.vm_ui.state.is_some();
    let locked = "Fixed once the VM is built.";
    let busy_now = busy(app);
    let mut move_to = None;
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
        if built {
            // A built VM moves with it, through the elevated worker.
            let r = ui
                .add_enabled(!busy_now, egui::Button::new("\u{E8DE}  Move…"))
                .on_hover_text("Moves the VM's disk, configuration and checkpoints to another folder. Asks for administrator approval once.")
                .on_disabled_hover_text("Wait for the VM's build, update or move to finish.");
            if r.clicked()
                && let Some(p) = rfd::FileDialog::new().set_title("Move the test VM to").set_directory(&s.folder).pick_folder()
            {
                move_to = Some(p);
            }
        } else if ui.button("\u{E8DA}  Choose folder…").clicked()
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
    if let Some(to) = move_to {
        match vm::check_move_target(&app.settings.vm, &to) {
            Ok(()) => app.vm_ui.move_modal = Some(to),
            Err(e) => app.error(format!("{e:#}")),
        }
    }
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
    use std::path::PathBuf;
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

    /// A narrow window with every status-bar item showing: the workspace path
    /// gives way, so the session badge on the right stays on screen.
    #[test]
    fn a_full_status_bar_shortens_the_path_instead_of_clipping_the_badges() {
        let (_dir, mut app) = fake_app();
        app.vm_ui.pending = Some(super::Pending::Update);
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        app.perf.show = true;
        render(&mut app, "status-bar-full-narrow", 1200, 900);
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
        assert!(app.vm_ui.build_modal.is_some() && app.vm_ui.pending.is_none());
        assert!(matches!(app.elevation, crate::elevation::State::Off));
        // Once built, the same dialog is a rebuild that names the recorded VM.
        app.vm_ui.state = Some(built(0));
        render(&mut app, "vm-rebuild-modal", 1400, 1000);
        assert!(app.vm_ui.pending.is_none());
    }

    #[test]
    fn a_pending_build_waits_for_elevation_and_reports_a_refusal() {
        use crate::elevation::State;
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        usable(&mut app, dir.path());
        app.vm_ui.pending = Some(super::Pending::Build { replace_id: None });
        assert!(super::busy(&app), "a pending build keeps the elevated session");
        // The UAC prompt is still up: keep waiting.
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = State::Waiting { rx, since: std::time::Instant::now() };
        super::poll(&mut app);
        assert!(app.vm_ui.pending.is_some());
        // Declined: the build is dropped with the reason, and no job starts.
        app.elevation = State::Unavailable("The UAC prompt was declined.".into());
        super::poll(&mut app);
        assert!(app.vm_ui.pending.is_none() && app.jobs.is_empty());
        assert!(app.status.error && app.status.text.contains("declined"), "{}", app.status.text);
        assert!(!super::busy(&app));
        // So does an update, named as one.
        app.vm_ui.pending = Some(super::Pending::Update);
        assert_eq!(super::busy_doing(&app), "updating");
        super::poll(&mut app);
        assert!(app.status.text.contains("was not updated"), "{}", app.status.text);
    }

    /// Runs a fake VM job of `kind` to its end with these output lines.
    fn finish(app: &mut crate::app::StudioApp, dir: &std::path::Path, kind: super::JobKind, lines: &[&str], cancel: bool) {
        use ystudio_core::process::{ProcessSpec, RunningProcess, Stream};
        let which = match kind {
            super::JobKind::VmUpdate => 1,
            super::JobKind::VmMove => 2,
            _ => 0,
        };
        let (proc, feed) = RunningProcess::remote(ProcessSpec::new("vm", "powershell.exe", dir), "elevated", None, Box::new(|| {}));
        let id = app.add_job(proc, kind);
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
        match which {
            1 => super::update_finished(app, id),
            2 => super::move_finished(app, id),
            _ => super::build_finished(app, id),
        }
    }

    #[test]
    fn a_move_asks_first_and_points_the_setting_at_the_new_folder() {
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(0)), dir.path());
        app.vm_ui.move_modal = Some(PathBuf::from(r"D:\VMs"));
        render(&mut app, "vm-move-modal", 1400, 1000);
        assert!(app.vm_ui.move_modal.is_some() && app.vm_ui.pending.is_none(), "nothing starts until Move is clicked");
        app.vm_ui.move_modal = None;

        let old = app.settings.vm.folder.clone();
        finish(&mut app, dir.path(), super::JobKind::VmMove, &[r#"YDS-RESULT {"ok":false,"folder":"","message":"D:\\ has 3 GB free"}"#], false);
        assert_eq!(app.settings.vm.folder, old);
        assert!(app.status.error && app.status.text.contains("3 GB free"), "{}", app.status.text);
        finish(&mut app, dir.path(), super::JobKind::VmMove, &[r#"YDS-RESULT {"ok":true,"folder":"D:\\VMs","message":""}"#], false);
        assert_eq!(app.settings.vm.folder, PathBuf::from(r"D:\VMs"));
        assert!(!app.status.error && app.status.text.contains(r"D:\VMs\YDS-Test"), "{}", app.status.text);
        app.vm_ui.pending = Some(super::Pending::Move { to: PathBuf::from(r"E:\VMs") });
        assert_eq!(super::busy_doing(&app), "moving");
    }

    #[test]
    fn a_failed_rebuild_that_removed_the_vm_forgets_it() {
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(Some(built(0)), dir.path());
        app.vm_ui.state.as_ref().unwrap().save_to(&dir.path().join("vm-state.json")).unwrap();
        // Failed before removing it: the VM is still there and still recorded.
        finish(&mut app, dir.path(), super::JobKind::VmBuild, &[r#"YDS-RESULT {"ok":false,"message":"ISO missing"}"#], false);
        assert!(app.vm_ui.state.is_some());
        finish(&mut app, dir.path(), super::JobKind::VmBuild, &[r#"YDS-RESULT {"ok":false,"replaced":true,"message":"DISM failed"}"#], false);
        assert!(app.vm_ui.state.is_none() && !dir.path().join("vm-state.json").exists());
        assert!(app.status.error && app.status.text.contains("DISM failed"), "{}", app.status.text);
    }

    #[test]
    fn a_finished_update_moves_the_checkpoint_or_leaves_it() {
        let (dir, mut app) = fake_app();
        let old = built(30);
        app.vm_ui = VmUiState::with_state_for_tests(Some(old.clone()), dir.path());
        assert_eq!(super::updates_due(&app), Some(30), "past the 7-day reminder");

        finish(&mut app, dir.path(), super::JobKind::VmUpdate, &[r#"YDS-RESULT {"ok":false,"vmId":"0b7e","message":"no network"}"#], false);
        assert_eq!(app.vm_ui.state.as_ref(), Some(&old));
        assert!(app.status.error && app.status.text.contains("no network") && app.status.text.contains("as it was"), "{}", app.status.text);

        finish(&mut app, dir.path(), super::JobKind::VmUpdate, &["[10:00:00] Round 1"], true);
        assert!(app.status.text.contains("cancelled"), "{}", app.status.text);

        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let done = format!(r#"YDS-RESULT {{"ok":true,"vmId":"{}","checkpointUnix":{unix},"osBuild":"26200.9999","installed":4,"failed":["KB5 (result 4)"]}}"#, old.vm_id);
        finish(&mut app, dir.path(), super::JobKind::VmUpdate, &[&done], false);
        let state = app.vm_ui.state.clone().unwrap();
        assert_eq!((state.checkpoint_unix, state.os_build.as_str()), (unix, "26200.9999"));
        assert_eq!(VmState::load_from(&dir.path().join("vm-state.json")), Some(state));
        assert!(!app.status.error && app.status.text.contains("installed 4 updates") && app.status.text.contains("1 did not install"), "{}", app.status.text);
        assert_eq!(super::updates_due(&app), None);
    }

    #[test]
    fn a_finished_build_records_the_vm_or_says_why_not() {
        let (dir, mut app) = fake_app();
        app.vm_ui = VmUiState::with_state_for_tests(None, dir.path());
        let finish = |app: &mut crate::app::StudioApp, lines: &[&str], cancel: bool| finish(app, dir.path(), super::JobKind::VmBuild, lines, cancel);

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
