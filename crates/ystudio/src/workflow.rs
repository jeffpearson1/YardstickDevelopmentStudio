//! Studio-owned harness runs and bounded agent repairs: a test coordinator that
//! runs one app through the harness at a time, with repair agents beside it.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::SystemTime;

use eframe::egui::{self, RichText, Ui};
use ystudio_core::agent::{self, AgentTask, Snapshot};
use ystudio_core::harness::{self, Consent, HarnessAction, InstallTestOptions, LabStage};
use ystudio_core::intake::BatchCheck;
use ystudio_core::lint::{self, Severity};
use ystudio_core::results::{self, RecipeResult, Verdict};

use crate::app::{JobKind, Step, StepState, StudioApp};
use crate::theme;

#[derive(Clone, Debug)]
pub struct Options {
    pub live: bool,
    pub attempts: u32,
    consent: Consent,
    /// Live tests in the test VM (true) or on this computer (false), as the
    /// consent dialog chose; None follows the default (`views::vm::live_target`).
    pub vm: Option<bool>,
}

impl Default for Options {
    fn default() -> Self {
        Self { live: true, attempts: 5, consent: Consent::None, vm: None }
    }
}

#[derive(Clone)]
pub struct Verification {
    pub recipe_id: String,
    pub options: Options,
    /// A chat message: test only if the turn changed the recipe.
    pub only_if_changed: bool,
}

#[derive(Clone, Debug)]
pub struct Target {
    pub id: String,
    pub items: Vec<(String, usize)>,
}

pub enum Request {
    Agent(AgentTask),
    BatchAuthor(Vec<usize>),
    BatchTests(Vec<Target>),
    /// Existing recipes no check has confirmed: test them, and hand failures to the agent.
    BatchRepair(Vec<Target>),
}

#[derive(Default)]
pub struct State {
    pub options: Options,
    pub request: Option<Request>,
    /// Where the requested recipes' live tests would run, read once per request.
    contexts: Contexts,
    ack: bool,
    run: Option<Run>,
    pub last_job: Option<u64>,
    pub message: String,
    advance_pending: bool,
    /// Tests: repairs become in-process jobs the test finishes through these feeds.
    #[cfg(test)]
    fake_repairs: Option<Vec<ystudio_core::process::Feed>>,
}

/// Recipe counts by where their live test runs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Contexts {
    system: usize,
    user: usize,
    /// Not authored yet; system-context is the default.
    unknown: usize,
}

impl Contexts {
    fn elevated(self) -> bool {
        self.system + self.unknown > 0
    }

    fn summary(self) -> String {
        let mut parts = Vec::new();
        if self.system > 0 {
            parts.push(format!("{} system-context (one elevated session)", self.system));
        }
        if self.user > 0 {
            parts.push(format!("{} user-scope (unelevated)", self.user));
        }
        if self.unknown > 0 {
            parts.push(format!("{} not authored yet (assumed system-context)", self.unknown));
        }
        parts.join(" · ")
    }
}

/// One recipe waiting for, or going through, the test harness.
#[derive(Clone, Debug)]
struct TestJob {
    target: Target,
    attempt: u32,
    /// Whether this recipe gets a live test. Consent covers the recipes it was
    /// given for, so a recipe that joins a running coordinator brings its own.
    live: bool,
    /// Whether a recipe failure goes to a repair agent.
    repair: bool,
    /// Where its live test runs, as its consent chose (see `Options::vm`).
    vm: Option<bool>,
}

impl TestJob {
    fn new(target: Target, options: &Options, repair: bool) -> Self {
        TestJob { target, attempt: 1, live: options.live && options.consent == Consent::Confirmed, repair, vm: options.vm }
    }
}

/// The test coordinator. Test requests queue in arrival order and the harness
/// takes one app at a time, because Windows runs one installation at a time.
/// Repairs run as agents beside it: in parallel mode the harness moves on to
/// the next app meanwhile and the repaired recipe rejoins the back of the
/// queue; otherwise the harness waits for the repair and retests it next.
struct Run {
    root: PathBuf,
    queue: VecDeque<TestJob>,
    /// The app in the harness now.
    current: Option<TestJob>,
    /// Recipes a repair agent is working on, by job id.
    repairing: Vec<(u64, TestJob)>,
    /// Repairs waiting for a free agent (parallel mode), with their evidence.
    repair_waiting: VecDeque<(TestJob, String)>,
    options: Options,
    resume_batch: bool,
    /// How many agents may run at once (research and repairs); 1 is sequential.
    parallel: usize,
    step: usize,
    stopped: bool,
    cancelled: bool,
    summary_dir: Option<PathBuf>,
    warned: bool,
    /// Whether the current recipe's live test ran elevated.
    elevated: Option<bool>,
    /// The live step is waiting for the UAC prompt to be answered.
    waiting_elevation: bool,
}

impl Run {
    fn can_repair(&self, job: &TestJob, blocker: bool) -> bool {
        !blocker && job.repair && !self.cancelled && job.attempt < self.options.attempts
    }

    fn reset_step(&mut self) {
        self.step = 0;
        self.summary_dir = None;
        self.warned = false;
        self.elevated = None;
    }

    fn targets(&self) -> impl Iterator<Item = &Target> {
        self.current.iter().chain(&self.queue).chain(self.repairing.iter().map(|(_, j)| j)).chain(self.repair_waiting.iter().map(|(j, _)| j)).map(|j| &j.target)
    }
}

impl State {
    pub fn busy(&self) -> bool {
        self.run.is_some() || self.request.is_some()
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// The coordinator's queue, for the progress line: (testing now, waiting, being repaired).
    pub fn queue_summary(&self) -> Option<(Option<String>, Vec<String>, Vec<String>)> {
        let run = self.run.as_ref()?;
        Some((
            run.current.as_ref().map(|j| j.target.id.clone()),
            run.queue.iter().map(|j| j.target.id.clone()).collect(),
            run.repairing.iter().map(|(_, j)| &j.target.id).chain(run.repair_waiting.iter().map(|(j, _)| &j.target.id)).cloned().collect(),
        ))
    }
}

pub fn configure(options: &mut Options, ui: &mut Ui, repairs: bool) {
    options.consent = Consent::None;
    ui.checkbox(&mut options.live, "Include live install/uninstall tests (requires consent)");
    if repairs {
        ui.horizontal_wrapped(|ui| {
            ui.label("Maximum test-and-fix attempts per recipe");
            ui.add(egui::DragValue::new(&mut options.attempts).range(1..=20));
        });
    }
}

pub fn busy(app: &StudioApp) -> bool {
    app.workflow.busy()
        || app.jobs.iter().any(|j| {
            j.proc.is_running()
                && match &j.kind {
                    JobKind::Agent { .. }
                    | JobKind::BatchExtract { .. }
                    | JobKind::Harness { .. }
                    | JobKind::WorkflowHarness { .. }
                    | JobKind::WorkflowRepair { .. }
                    | JobKind::TenantCheck { .. }
                    | JobKind::TenantRun { .. }
                    | JobKind::TenantRemove { .. }
                    | JobKind::PluginStep { risk: ystudio_core::plugin::Risk::LocalInstall, .. } => true,
                    JobKind::PluginAgent { plugin, .. } => !crate::views::plugin_page::has_private_workspace(app, plugin),
                    _ => false,
                }
        })
        || !app.bench.queue.is_empty() || app.bench.live_modal
}

pub fn request(app: &mut StudioApp, request: Request) {
    // Every request joins what is already running: agents share the slots and
    // the test coordinator takes new recipes into its queue. Only work that must
    // run alone, another open consent dialog, or a working list that is still
    // being authored refuses it.
    let blocked = exclusive_busy(app)
        || app.workflow.request.is_some()
        || (matches!(request, Request::BatchAuthor(_)) && !app.batch.queue.is_empty());
    if blocked || !app.writable() {
        app.error("Finish the active agent/test run and use a writable development workspace first.");
        return;
    }
    let ids: Vec<String> = match &request {
        Request::Agent(task) => task.recipe_id().into_iter().collect(),
        Request::BatchTests(targets) => targets.iter().map(|t| t.id.clone()).collect(),
        _ => Vec::new(),
    };
    // Unsaved edits block checks of that recipe; a list run checks whatever its
    // items name, so any unsaved recipe blocks it.
    let list_run = !matches!(request, Request::Agent(_) | Request::BatchTests(_));
    let dirty = app.recipe.as_ref().filter(|r| r.dirty());
    if dirty.is_some_and(|r| list_run || ids.iter().any(|id| id.eq_ignore_ascii_case(&r.id))) {
        app.error("Save or discard the open recipe's edits before starting automatic checks.");
        return;
    }
    app.workflow.ack = false;
    app.workflow.contexts = contexts(app, &request);
    // Each consent dialog starts from the default machine.
    app.workflow.options.vm = None;
    app.workflow.request = Some(request);
}

fn contexts(app: &StudioApp, request: &Request) -> Contexts {
    match request {
        Request::Agent(_) => Contexts { unknown: 1, ..Contexts::default() },
        Request::BatchAuthor(indices) => Contexts { unknown: indices.len(), ..Contexts::default() },
        Request::BatchTests(targets) | Request::BatchRepair(targets) => {
            let mut c = Contexts::default();
            for path in targets.iter().map(|t| recipe_path(app, &t.id, false)) {
                match path.filter(|p| p.is_file()) {
                    Some(p) if harness::runs_elevated(&p) => c.system += 1,
                    Some(_) => c.user += 1,
                    None => c.unknown += 1,
                }
            }
            c
        }
    }
}

/// Authoring and repairs always target the Development copy; testing may use a shipped recipe.
fn recipe_path(app: &StudioApp, id: &str, repair: bool) -> Option<PathBuf> {
    let path = app.ws.as_ref()?.development_recipe_path(id);
    Some(if path.is_file() || repair { path } else {
        app.recipes.iter().find(|r| r.id == id).map(|r| r.path.clone()).unwrap_or(path)
    })
}

/// Whether the test-and-repair run is checking, repairing, or waiting to test `recipe`.
pub fn testing(app: &StudioApp, recipe: &str) -> bool {
    app.workflow.run.as_ref().is_some_and(|r| !r.stopped && !r.cancelled && r.targets().any(|t| t.id.eq_ignore_ascii_case(recipe)))
}

/// The Test tab's checks for one recipe, through the same coordinator as
/// Recipe Builder. `live` asks for consent and, for a system-context recipe,
/// raises the one UAC prompt up front; the live test then runs in the elevated
/// session. Without it, the safe checks run at once with nothing to approve.
pub fn check_recipe(app: &mut StudioApp, id: &str, live: bool) {
    let target = Target { id: id.to_string(), items: Vec::new() };
    if live {
        app.workflow.options.live = true;
        request(app, Request::BatchTests(vec![target]));
        return;
    }
    if exclusive_busy(app) || app.workflow.request.is_some() || !app.writable() {
        app.error("Finish the active test run and use a writable development workspace first.");
        return;
    }
    let options = Options { live: false, attempts: app.workflow.options.attempts, consent: Consent::None, vm: None };
    enqueue(app, target, options, false, false);
}

/// The recipe repair agent `job` is working on.
pub fn repairing_id(app: &StudioApp, job: u64) -> Option<String> {
    app.workflow.run.as_ref()?.repairing.iter().find(|(j, _)| *j == job).map(|(_, t)| t.target.id.clone())
}

/// A recipe was renamed: every test the coordinator holds for it follows.
pub fn recipe_renamed(app: &mut StudioApp, old: &str, new: &str) {
    let Some(run) = app.workflow.run.as_mut() else { return };
    let jobs = run.current.iter_mut().chain(run.queue.iter_mut()).chain(run.repairing.iter_mut().map(|(_, j)| j)).chain(run.repair_waiting.iter_mut().map(|(j, _)| j));
    for job in jobs {
        if job.target.id.eq_ignore_ascii_case(old) {
            job.target.id = new.to_string();
        }
    }
}

/// Whether an agent or a check run is working on an item of `batch_id`.
pub fn works_on(app: &StudioApp, batch_id: &str) -> bool {
    let agent = app.jobs.iter().any(|j| {
        j.proc.is_running() && matches!(&j.kind, JobKind::Agent { batch_item: Some((b, _)), .. } if b == batch_id)
    });
    agent || app.workflow.run.as_ref().is_some_and(|r| r.targets().any(|t| t.items.iter().any(|(b, _)| b == batch_id)))
}

/// Shown when an agent stopped for an approval the run did not have.
pub const NEEDS_APPROVAL_NOTE: &str = "The agent needed approval to download or inspect installers. Tick “Allow the agent to download and inspect installers” and run it again.";

pub fn task_id(task: &AgentTask) -> Option<String> {
    match task {
        AgentTask::Create { app, id_hint, .. } => Some(if id_hint.trim().is_empty() {
            ystudio_core::recipe::suggest_id(app)
        } else { id_hint.trim().to_string() }),
        AgentTask::Fix { id, .. } | AgentTask::Update { id, .. } => Some(id.clone()),
        _ => None,
    }
}

/// The consent dialog's choice of machine, offered once the test VM is ready.
/// Returns whether this run's live tests go to the VM.
fn vm_choice(app: &mut StudioApp, ui: &mut egui::Ui) -> bool {
    let ready = crate::views::vm::ready(app);
    let due = crate::views::vm::updates_due(app);
    let in_vm = crate::views::vm::choice_checkbox(ui, &app.settings.vm, ready, &mut app.workflow.options.vm, "Run live tests in the test VM");
    if in_vm {
        crate::views::vm::due_note(ui, due);
    }
    in_vm
}

pub fn modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some(request) = &app.workflow.request else { return };
    let shipped_only = |id: &str| app.ws.as_ref().is_some_and(|ws| !ws.development_recipe_path(id).is_file());
    let (heading, labels, repairs) = match request {
        Request::Agent(task) => ("Create, test and repair recipes", vec![task.title()], true),
        Request::BatchAuthor(indices) => ("Create, test and repair recipes",
            indices.iter().filter_map(|&i| app.batch.batch.as_ref()?.items.get(i))
                .map(|it| format!("{} ({})", it.app, it.recipe_id())).collect(), true),
        Request::BatchTests(targets) if targets.len() == 1 => ("Run all checks", targets.iter().map(|t| t.id.clone()).collect(), false),
        Request::BatchTests(targets) => ("Test batch recipes", targets.iter().map(|t| t.id.clone()).collect(), false),
        Request::BatchRepair(targets) => ("Repair batch recipes with agent", targets.iter().map(|t| if shipped_only(&t.id) {
            format!("{} (shipped recipe; copied into Recipes\\Development first)", t.id)
        } else { t.id.clone() }).collect(), true),
    };
    let repairing_tested = matches!(request, Request::BatchRepair(_));
    let mut go = false;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("workflow-consent")).show(ctx, |ui| {
        ui.set_max_width(580.0);
        ui.heading(heading);
        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
            for label in &labels { ui.label(label); }
        });
        if repairing_tested {
            ui.label("These recipes have no passing check yet. Each is tested first; a recipe that passes is left unchanged.");
        }
        ui.label("Studio runs lint, schema, download, package and dry-run checks sequentially.");
        if repairs {
            ui.label(format!("Up to {} test attempts per recipe. Recipe failures go back to the agent; environmental blockers stop repair.", app.workflow.options.attempts));
        } else if labels.len() == 1 {
            ui.label("The recipe is not changed. The checks stop at the first failure.");
        } else {
            ui.label("No recipes are changed. A failure stops that recipe, then testing continues with the next.");
        }
        if repairs {
            crate::views::settings::downloads_checkbox(app, ui);
        }
        if app.workflow.options.live {
            let in_vm = vm_choice(app, ui);
            let again = if repairs { ", including repeated runs after repairs" } else { "" };
            if in_vm {
                ui.label(RichText::new(format!(
                    "Live checks install and uninstall real software in the test VM '{}'{again}. Each starts from its clean checkpoint; nothing is installed on this computer.",
                    app.settings.vm.name
                )).color(theme::amber()));
                ui.label(format!(
                    "{}  One UAC prompt for Yardstick Development Studio appears when you start: a hidden elevated worker drives the VM and closes when this run ends.",
                    crate::elevation::SHIELD
                ));
            } else {
                ui.label(RichText::new(format!("Live checks INSTALL and UNINSTALL real software on THIS machine{again}.")).color(theme::red()));
            }
            let contexts = app.workflow.contexts;
            if in_vm {
                if repairs {
                    ui.label("Recipes the repair agent edits are tested again in the VM without another prompt.");
                }
            } else if contexts.elevated() {
                ui.label(format!(
                    "{}  One UAC prompt for Yardstick Development Studio appears when you start. A hidden elevated worker then runs the system-context live tests and closes when this run ends.",
                    crate::elevation::SHIELD
                ));
                if repairs {
                    ui.label("Recipes the repair agent edits are tested again in that session without another prompt.");
                }
            } else {
                ui.label("Every listed recipe is user-scope, so live tests run unelevated with no UAC prompt.");
            }
            if in_vm {
                ui.label("No -Force or SkipUninstall. Promotion and Intune deployment are never automatic.");
            } else {
                ui.label(RichText::new(contexts.summary()).weak());
                ui.label("No -Force or SkipUninstall: already-installed software may block full validation. Promotion and Intune deployment are never automatic.");
            }
            ui.checkbox(&mut app.workflow.ack, "I consent to live install/uninstall tests for all applications listed above.");
        }
        ui.horizontal(|ui| {
            if theme::primary(ui, !app.workflow.options.live || app.workflow.ack, "Start").clicked() { go = true; }
            if ui.button("Go back").clicked() { cancel = true; }
        });
    });
    if cancel {
        if let Some(Request::Agent(task)) = app.workflow.request.take()
            && let Some(id) = task.recipe_id()
        {
            crate::views::chat::not_sent(app, &id);
        }
        app.workflow.ack = false;
    } else if go {
        let request = app.workflow.request.take().unwrap();
        app.workflow.ack = false;
        let mut options = app.workflow.options.clone();
        options.consent = if options.live { Consent::Confirmed } else { Consent::None };
        // Before any UAC prompt, so a failed copy asks for nothing.
        if let Request::BatchRepair(targets) = &request
            && let Err(e) = copy_shipped_to_development(app, targets)
        {
            app.error(format!("Could not prepare the repairs: {e:#}"));
            return;
        }
        let in_vm = matches!(crate::views::vm::live_target(app, options.vm), Ok(ystudio_core::vm::TestTarget::Vm));
        if options.live && (app.workflow.contexts.elevated() || in_vm) {
            crate::elevation::begin(app);
        }
        match request {
            Request::Agent(task) => crate::views::agent::AgentState::start(app, task, Some(options)),
            Request::BatchAuthor(indices) => crate::views::batch::start_authoring(app, indices, options),
            Request::BatchTests(targets) if app.workflow.run.is_some() => {
                for target in targets {
                    enqueue(app, target, options.clone(), false, false);
                }
            }
            Request::BatchTests(targets) => start(app, targets, options, false, false),
            Request::BatchRepair(targets) if app.workflow.run.is_some() => {
                for target in targets {
                    enqueue(app, target, options.clone(), true, false);
                }
            }
            Request::BatchRepair(targets) => start(app, targets, options, true, false),
        }
    }
}

/// Repairs edit only Development copies, so a recipe that exists only as a
/// shipped recipe is copied there first under the same id (overriding the
/// shipped one while it is worked on). The shipped file is never changed.
fn copy_shipped_to_development(app: &mut StudioApp, targets: &[Target]) -> anyhow::Result<()> {
    let Some(ws) = app.ws.clone() else { anyhow::bail!("No workspace is open.") };
    let mut copied = false;
    for target in targets {
        if ws.development_recipe_path(&target.id).is_file() {
            continue;
        }
        let Some(src) = app.recipes.iter().find(|r| r.id.eq_ignore_ascii_case(&target.id)).map(|r| (r.path.clone(), r.id.clone())) else {
            anyhow::bail!("Recipe {} was not found.", target.id);
        };
        ws.copy_to_development(&src.0, &src.1, &target.id)?;
        copied = true;
    }
    if copied {
        app.refresh_recipes();
    }
    Ok(())
}

/// How many agents may work at once (Settings' *Agents at once*): chat
/// conversations, Recipe Builder's apps and repairs share these slots.
pub fn parallel_agents(app: &StudioApp) -> usize {
    app.settings.agent_parallel.clamp(1, 8) as usize
}

/// Agents running now in the shared slots: conversations' turns, Recipe
/// Builder's authoring agents, repairs and request-list extraction.
pub fn agents_running(app: &StudioApp) -> usize {
    app.jobs
        .iter()
        .filter(|j| j.proc.is_running() && matches!(j.kind, JobKind::Agent { .. } | JobKind::WorkflowRepair { .. } | JobKind::BatchExtract { .. }))
        .count()
}

/// Work that must run alone: nothing else may start beside it (tenant runs, the
/// Test tab's own checks and live tests, a plugin's local install).
pub fn exclusive_busy(app: &StudioApp) -> bool {
    app.jobs.iter().any(|j| {
        j.proc.is_running()
            && matches!(&j.kind, JobKind::Harness { .. } | JobKind::TenantCheck { .. } | JobKind::TenantRun { .. } | JobKind::TenantRemove { .. }
                | JobKind::PluginStep { risk: ystudio_core::plugin::Risk::LocalInstall, .. })
    }) || !app.bench.queue.is_empty() || app.bench.live_modal
}

pub fn start(app: &mut StudioApp, targets: Vec<Target>, options: Options, repair: bool, resume_batch: bool) {
    if options.live && options.consent != Consent::Confirmed {
        app.error("Live automatic checks require explicit consent for this run.");
        return;
    }
    let Some(root) = app.ws.as_ref().map(|w| w.root.clone()) else {
        app.error("No workspace is open for automatic checks.");
        return;
    };
    if targets.is_empty() {
        app.error("No recipe was produced or selected for testing.");
        return;
    }
    crate::views::batch::checks_started(app, &targets);
    let queue: VecDeque<_> = targets.into_iter().map(|target| TestJob::new(target, &options, repair)).collect();
    let parallel = parallel_agents(app);
    app.workflow.run = Some(Run {
        root, queue, current: None, repairing: Vec::new(), repair_waiting: VecDeque::new(), options, resume_batch, parallel,
        step: 0, stopped: false, cancelled: false, summary_dir: None, warned: false, elevated: None, waiting_elevation: false,
    });
    app.workflow.advance_pending = false;
    advance(app);
}

/// Hands a test request to the coordinator: it joins the queue of a running
/// coordinator, or starts one.
pub fn enqueue(app: &mut StudioApp, target: Target, options: Options, repair: bool, resume_batch: bool) {
    let same_root = app.ws.as_ref().zip(app.workflow.run.as_ref()).is_some_and(|(w, r)| ystudio_core::same_path(&w.root, &r.root));
    if !same_root || app.workflow.run.as_ref().is_some_and(|r| r.stopped || r.cancelled) {
        if app.workflow.run.is_none() {
            start(app, vec![target], options, repair, resume_batch);
        } else {
            crate::views::batch::check_finished_all(app, &target, "Not tested: run stopped or cancelled");
        }
        return;
    }
    crate::views::batch::checks_started(app, std::slice::from_ref(&target));
    let run = app.workflow.run.as_mut().unwrap();
    run.queue.push_back(TestJob::new(target, &options, repair));
    if run.current.is_none() && !run.waiting_elevation {
        advance(app);
    }
}

pub fn poll(app: &mut StudioApp) {
    // Repairs waiting for an agent start as slots free up, whoever held them.
    start_waiting_repairs(app);
    let answered = app.workflow.run.as_ref().is_some_and(|r| r.waiting_elevation) && !crate::elevation::waiting(app);
    if std::mem::take(&mut app.workflow.advance_pending) || answered {
        if let Some(run) = &mut app.workflow.run {
            run.waiting_elevation = false;
        }
        advance(app);
    }
}

fn advance(app: &mut StudioApp) {
    loop {
        let Some(run) = &app.workflow.run else { return };
        if app.ws.as_ref().is_none_or(|w| !ystudio_core::same_path(&w.root, &run.root) || !w.is_writable()) {
            end_run(app, Some("Workspace changed; automatic checks stopped."));
            return;
        }
        if run.cancelled {
            end_run(app, Some("Cancelled; live-test cleanup may need manual review."));
            return;
        }
        if run.current.is_none() {
            let run = app.workflow.run.as_mut().unwrap();
            if run.stopped {
                end_run(app, None);
                return;
            }
            // Sequential: the harness waits for the repair, then retests that recipe.
            if run.parallel <= 1 && !run.repairing.is_empty() {
                return;
            }
            match run.queue.pop_front() {
                Some(job) => {
                    run.current = Some(job);
                    run.reset_step();
                }
                None => {
                    if run.repairing.is_empty() && run.repair_waiting.is_empty() {
                        end_run(app, None);
                    } else {
                        app.workflow.message = "Waiting for repairs to finish".into();
                    }
                    return;
                }
            }
            continue;
        }
        let run = app.workflow.run.as_ref().unwrap();
        let job = run.current.as_ref().unwrap();
        let count = if job.live { Step::ALL.len() } else { Step::ALL.len() - 1 };
        if run.step == count {
            let note = if !job.live { "Safe checks passed; live test still required" }
                else if run.warned { "Validated with warnings; review harness evidence" } else { "Validated" };
            complete_current(app, true, note.into());
            continue;
        }
        let step = Step::ALL[run.step];
        let id = job.target.id.clone();
        let attempt = job.attempt;
        let waiting = run.queue.len();
        let queued = if waiting > 0 { format!(" · {waiting} waiting to test") } else { String::new() };
        app.workflow.message = format!("{}: {} (attempt {attempt}/{}){queued}", id, step.title(), run.options.attempts);
        let consent = if step == Step::Live && job.live { Consent::Confirmed } else { Consent::None };
        let Some(path) = recipe_path(app, &id, job.repair) else { return };
        if !ystudio_core::recipe::is_valid_id(&id) || !path.is_file() {
            complete_current(app, false, format!("Recipe {id} is missing; create its Development copy first."));
            continue;
        }
        if step == Step::Lint {
            app.bench.steps.retain(|(recipe_id, _), _| recipe_id != &id);
            let text = match ystudio_core::read_text(&path) {
                Ok(text) => text,
                Err(e) => { complete_current(app, false, format!("Could not read {id}: {e:#}")); continue; }
            };
            let diagnostics = match app.lint_diagnostics(&text, &id) {
                Ok(diagnostics) => diagnostics,
                Err(e) => { complete_current(app, false, e); continue; }
            };
            let failed = lint::count(&diagnostics, Severity::Error) > 0;
            let state = if failed { StepState::Fail } else if lint::count(&diagnostics, Severity::Warning) > 0 { StepState::Warn } else { StepState::Pass };
            app.bench.steps.insert((id, step), state);
            if failed {
                let errors: Vec<&str> = diagnostics.iter().filter(|d| d.severity == Severity::Error).map(|d| d.message.as_str()).collect();
                let summary = format!("Studio lint: {}", errors.join("; "));
                fail(app, format!("{diagnostics:?}"), summary, false);
                return;
            }
            app.workflow.run.as_mut().unwrap().step += 1;
            continue;
        }
        let target = if step == Step::Live { crate::views::vm::live_target(app, job.vm) } else { Ok(ystudio_core::vm::TestTarget::ThisComputer) };
        let target = match target {
            Ok(target) => target,
            Err(reason) => {
                complete_current(app, false, format!("Blocked: {reason} The live test did not run."));
                continue;
            }
        };
        if step == Step::Live && target == ystudio_core::vm::TestTarget::Vm {
            let proc = match crate::elevation::vm_test(app, &path, &InstallTestOptions::live()) {
                crate::elevation::Live::Started(proc) => proc,
                crate::elevation::Live::Waiting => {
                    app.workflow.message = format!("{id}: waiting for UAC approval to run the live test in the test VM");
                    app.workflow.run.as_mut().unwrap().waiting_elevation = true;
                    return;
                }
                crate::elevation::Live::Blocked(reason) => {
                    complete_current(app, false, format!("Blocked: {reason} The live test did not run in the test VM."));
                    continue;
                }
            };
            app.workflow.run.as_mut().unwrap().elevated = Some(true);
            let job = app.add_job(*proc, JobKind::WorkflowHarness { step, recipe_id: id.clone() });
            track(app, id, step, Some(job), " · test VM");
            return;
        }
        if step == Step::Live && harness::runs_elevated(&path) {
            let proc = match crate::elevation::install_test(app, &path) {
                crate::elevation::Live::Started(proc) => proc,
                crate::elevation::Live::Waiting => {
                    app.workflow.message = format!("{id}: waiting for UAC approval to run the system-context live test");
                    app.workflow.run.as_mut().unwrap().waiting_elevation = true;
                    return;
                }
                crate::elevation::Live::Blocked(reason) => {
                    complete_current(app, false, format!("Blocked: {reason} The system-context live test did not run."));
                    continue;
                }
            };
            app.workflow.run.as_mut().unwrap().elevated = Some(true);
            let job = app.add_job(*proc, JobKind::WorkflowHarness { step, recipe_id: id.clone() });
            track(app, id, step, Some(job), " · elevated session");
            return;
        }
        let action = match step {
            Step::Schema => HarnessAction::Schema { recipe: path },
            Step::Download => HarnessAction::Lab { recipe: path, stage: LabStage::Download },
            Step::Package => HarnessAction::Lab { recipe: path, stage: LabStage::Package },
            Step::DryRun => HarnessAction::InstallTest { recipes: vec![path], options: InstallTestOptions::dry_run() },
            // User scope: the harness must never raise a UAC prompt of its own.
            Step::Live => HarnessAction::InstallTest { recipes: vec![path], options: InstallTestOptions { no_elevate: true, ..InstallTestOptions::live() } },
            Step::Lint => unreachable!(),
        };
        let Some(ws) = &app.ws else { return };
        let spec = match harness::build(ws, &action, consent, &app.pwsh()) {
            Ok(spec) => spec,
            Err(e) => { complete_current(app, false, format!("Could not build harness command: {e:#}")); continue; }
        };
        let job = app.start_job(spec, JobKind::WorkflowHarness { step, recipe_id: id.clone() });
        let context = if step == Step::Live {
            app.workflow.run.as_mut().unwrap().elevated = Some(false);
            " · unelevated (user scope)"
        } else { "" };
        track(app, id, step, job, context);
        return;
    }
}

/// Points the logs at a started harness job and marks the step running.
fn track(app: &mut StudioApp, id: String, step: Step, job: Option<u64>, context: &str) {
    app.workflow.last_job = job;
    app.bench.last_job = job;
    app.agent.job = job;
    let items = app.workflow.run.as_ref().and_then(|r| r.current.as_ref()).map(|j| j.target.items.clone()).unwrap_or_default();
    if !items.is_empty() {
        app.batch.run_job = job;
    }
    app.console_open = true;
    if job.is_some() {
        crate::views::batch::checks_progress(app, &items, &format!("{}{context}", step.title()));
        app.bench.steps.insert((id, step), StepState::Running);
    } else {
        complete_current(app, false, "Could not start the harness; check the console.".into());
        advance(app);
    }
}

/// A zero exit code is not sufficient: dry/live runs must contain matching, fresh evidence.
fn evidence_passes(step: Step, ok: bool, result: Option<&RecipeResult>) -> bool {
    ok && match step {
        Step::Live => result.is_some_and(|r| matches!(r.verdict(), Verdict::Validated | Verdict::ValidatedWithWarnings)),
        Step::DryRun => result.is_some_and(|r| r.verdict() == Verdict::DryRunPassed),
        _ => true,
    }
}

fn environmental(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["msi 1618", "exit code 1618", "exitcode: 1618", "another installation is already in progress",
        "access is denied", "requires elevation", "elevation was cancelled", "user canceled", "user cancelled",
        "intunewin32app module is not", "no licensed installer", "no installer found in",
        "already installed", "already detected", "elevated worker ended", "refused by the elevated worker",
        // The VM test script failed before or around the harness: the VM, not the recipe.
        "yds-result {\"ok\":false",
        // manualDownload media the user has to stage: no agent can fix that.
        "no softwaredropbox path is configured", "nothing is staged in the software dropbox"].iter().any(|s| text.contains(s))
}

pub fn harness_finished(app: &mut StudioApp, step: Step, id: &str, ok: bool, started: SystemTime, text: String) {
    if app.workflow.run.as_ref().and_then(|r| r.current.as_ref()).is_none() { return; }
    let run = if matches!(step, Step::DryRun | Step::Live) {
        app.ws.as_ref().and_then(|w| results::newest_run_since(&w.layout.harness_artifacts, started))
    } else { None };
    let result = run.as_ref().and_then(|r| r.summary.as_ref()).and_then(|s| s.results.iter().find(|r| r.id == id));
    let passed = evidence_passes(step, ok, result)
        && (!matches!(step, Step::DryRun | Step::Live) || run.as_ref().is_some_and(|r| r.error.is_none()));
    let warning = result.is_some_and(|r| r.verdict() == Verdict::ValidatedWithWarnings);
    let details = result.map(|r| format!("\nHarness evidence: {r:#?}")).unwrap_or_default();
    let evidence = format!("{} for {id}\n{text}{details}", step.title());
    let why = match result {
        Some(r) => r.problems(),
        None if matches!(step, Step::DryRun | Step::Live) && ok => "no matching harness evidence".into(),
        None => last_error(&text),
    };
    let summary = format!("{}: {why}", step.title());
    app.bench.steps.insert((id.into(), step), if passed {
        if warning { StepState::Warn } else { StepState::Pass }
    } else { StepState::Fail });
    if let Some(run) = run {
        app.workflow.run.as_mut().unwrap().summary_dir = Some(run.dir.clone());
        app.refresh_runs();
        if passed && step == Step::Live {
            app.record_validation(id, started, &run);
        }
        app.bench.last_run = Some(run);
    }
    if app.workflow.run.as_ref().is_some_and(|r| r.cancelled) {
        end_run(app, Some("Cancelled; live-test cleanup may need manual review."));
    } else if passed {
        app.workflow.run.as_mut().unwrap().warned |= warning;
        app.workflow.run.as_mut().unwrap().step += 1;
        advance(app);
    } else {
        // Missing/skipped evidence is not a recipe defect and must not trigger edits.
        let blocker = environmental(&evidence) || (ok && !passed);
        fail(app, evidence, summary, blocker);
    }
}

/// The most telling output line: the last one mentioning an error, else the last one.
fn last_error(text: &str) -> String {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("> ") && !l.starts_with("Exited with code"));
    let lines: Vec<&str> = lines.collect();
    let line = lines.iter().rev().find(|l| l.to_ascii_lowercase().contains("error")).or(lines.last());
    line.map_or_else(|| "no output".into(), |l| l.to_string())
}

/// The current recipe failed a check. `evidence` is the full record for the
/// repair agent; `summary` is one line for status messages and batch notes.
fn fail(app: &mut StudioApp, evidence: String, summary: String, blocker: bool) {
    let Some(run) = &mut app.workflow.run else { return };
    let Some(job) = run.current.clone() else { return };
    if !run.can_repair(&job, blocker) {
        let prefix = if blocker { "Blocked (environment or incomplete harness evidence)" } else { "Checks failed" };
        complete_current(app, false, format!("{prefix}: {summary}"));
        advance(app);
        return;
    }
    run.current = None;
    run.reset_step();
    let job = TestJob { attempt: job.attempt + 1, ..job };
    let parallel = run.parallel;
    if parallel > 1 && agents_running(app) >= parallel {
        app.workflow.message = format!("{}: repair waiting for a free agent", job.target.id);
        app.workflow.run.as_mut().unwrap().repair_waiting.push_back((job, evidence));
    } else {
        start_repair(app, job, evidence);
    }
    advance(app);
}

/// Starts a repair agent for `job`; a recipe that cannot be repaired is recorded as failed.
fn start_repair(app: &mut StudioApp, job: TestJob, evidence: String) {
    let id = job.target.id.clone();
    // A recipe that came from a Yardstick log keeps that failure in view.
    let production = crate::views::batch::log_evidence(app, &job.target.items);
    let evidence = if production.is_empty() { evidence } else { format!("{evidence}\n\n--- The failure in production that brought this recipe here ---\n{production}") };
    let task = AgentTask::Fix {
        id: id.clone(), evidence,
        notes: "Fix only this recipe's failure. Studio will re-run every check after your reply. Do not run live installs yourself. For environmental blockers report STUDIO-BLOCKED: <reason> without editing the recipe.".into(),
    };
    if app.ws.is_none() {
        return;
    }
    #[cfg(test)]
    if app.workflow.fake_repairs.is_some() {
        let ws = app.ws.as_ref().unwrap();
        let spec = ystudio_core::process::ProcessSpec::new(format!("fake repair {id}"), "agent", &ws.root);
        let before = Snapshot::take(ws);
        let (proc, feed) = ystudio_core::process::RunningProcess::remote(spec, "test", None, Box::new(|| {}));
        app.workflow.fake_repairs.as_mut().unwrap().push(feed);
        let jid = app.add_job(proc, JobKind::WorkflowRepair { before });
        app.workflow.run.as_mut().unwrap().repairing.push((jid, job));
        return;
    }
    let mut options = crate::views::settings::agent_options(app);
    // The Studio runs the agents in parallel; each one works alone.
    options.multi_agent &= parallel_agents(app) <= 1;
    let attempts = app.workflow.run.as_ref().map(|r| r.options.attempts).unwrap_or(job.attempt);
    let note = crate::views::chat::repair_starting(app, &id, job.attempt, attempts);
    // The repair is the next turn of the recipe's conversation, so it resumes the
    // session that wrote the recipe.
    let (spec, key) = match crate::views::chat::prepare_turn(app, &task, crate::views::chat::Said::Studio(note), options) {
        Ok(turn) => turn,
        Err(e) => { record_check(app, &job, false, format!("Could not start repair: {e:#}"), None, None); return; }
    };
    let Some(ws) = app.ws.as_ref() else { return };
    let before = Snapshot::take(ws);
    app.workflow.message = format!("Repairing {id}; next test attempt {}", job.attempt);
    let started = app.start_job(spec, JobKind::WorkflowRepair { before });
    crate::views::chat::bind(app, &key, started);
    app.agent.job = started;
    if !job.target.items.is_empty() {
        app.batch.run_job = started;
        crate::views::batch::checks_progress(app, &job.target.items, "Repairing");
    }
    match started {
        Some(jid) => app.workflow.run.as_mut().unwrap().repairing.push((jid, job)),
        None => record_check(app, &job, false, "Could not start the repair agent.".into(), None, None),
    }
}

/// Starts waiting repairs while agents are free (parallel mode).
fn start_waiting_repairs(app: &mut StudioApp) {
    loop {
        let Some(run) = &app.workflow.run else { return };
        if run.repair_waiting.is_empty() || run.cancelled || agents_running(app) >= run.parallel {
            return;
        }
        let (job, evidence) = app.workflow.run.as_mut().unwrap().repair_waiting.pop_front().unwrap();
        start_repair(app, job, evidence);
    }
}

/// `text` on one line, cut to `limit` characters.
fn brief(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit { line } else { format!("{}…", line.chars().take(limit).collect::<String>()) }
}

pub fn repair_finished(app: &mut StudioApp, job_id: u64, before: Snapshot, ok: bool, text: &str) {
    let Some(run) = &mut app.workflow.run else { return };
    let Some(pos) = run.repairing.iter().position(|(j, _)| *j == job_id) else { return };
    let (_, job) = run.repairing.remove(pos);
    let mut reload = None;
    if let Some(ws) = &app.ws {
        let changes = before.diff(&Snapshot::take(ws));
        reload = app.recipe.as_ref().filter(|r| !r.dirty() && changes.iter()
            .any(|c| ystudio_core::same_path(c.path(), &r.path))).map(|r| r.path.clone());
        app.agent.changes.extend(changes);
    }
    app.refresh_recipes();
    if let Some(path) = reload { app.open_recipe(&path); }
    let cancelled = app.workflow.run.as_ref().is_some_and(|r| r.cancelled || r.stopped);
    if cancelled {
        record_check(app, &job, false, "Not tested: run stopped or cancelled".into(), None, None);
    } else if agent::needs_approval(text) {
        record_check(app, &job, false, format!("Repair agent stopped: {NEEDS_APPROVAL_NOTE}"), None, None);
    } else if !ok || agent::blocked_reason(text).is_some() {
        let why = agent::blocked_reason(text).unwrap_or_else(|| "it exited with an error; see the console".into());
        record_check(app, &job, false, format!("Repair agent stopped: {why}"), None, None);
    } else {
        if !job.target.items.is_empty() {
            crate::views::batch::checks_progress(app, &job.target.items, "Waiting to test");
        }
        // Sequential: the repaired recipe is tested next. Parallel: after the
        // requests that arrived while it was being repaired.
        let run = app.workflow.run.as_mut().unwrap();
        if run.parallel > 1 { run.queue.push_back(job) } else { run.queue.push_front(job) }
    }
    start_waiting_repairs(app);
    if app.workflow.run.as_ref().is_some_and(|r| r.parallel > 1) {
        crate::views::batch::start_next(app);
    }
    if app.workflow.run.as_ref().is_some_and(|r| r.current.is_none() && !r.waiting_elevation) {
        advance(app);
    }
}

/// Records a check result on every batch item that asked for `job`'s recipe.
fn record_check(app: &mut StudioApp, job: &TestJob, passed: bool, note: String, summary_dir: Option<PathBuf>, elevated: Option<bool>) {
    let note = brief(&note, 400);
    let context = match elevated {
        Some(true) => ", live test elevated",
        Some(false) => ", live test unelevated",
        None => "",
    };
    let live = passed && job.live;
    let check = BatchCheck {
        recipe: job.target.id.clone(), passed, note: format!("{note} ({} test attempt(s){context})", job.attempt),
        timestamp: ystudio_core::intake::timestamp(), summary_dir, live,
    };
    for (batch_id, idx) in &job.target.items {
        crate::views::batch::check_finished(app, batch_id, *idx, check.clone());
    }
    crate::views::chat::checks_done(app, &job.target.id, passed, live, &note);
    app.workflow.message = format!("{}: {note}", job.target.id);
    if passed { app.notify(app.workflow.message.clone()); } else { app.error(app.workflow.message.clone()); }
}

/// The app in the harness is done: record it and free the harness for the next.
fn complete_current(app: &mut StudioApp, passed: bool, note: String) {
    let Some(run) = &mut app.workflow.run else { return };
    let Some(job) = run.current.take() else { return };
    let (summary_dir, elevated) = (run.summary_dir.take(), run.elevated);
    run.reset_step();
    record_check(app, &job, passed, note, summary_dir, elevated);
}

/// Ends the coordinator. Anything still queued or being repaired is recorded
/// as not tested; with `note`, the app in the harness fails with that note.
fn end_run(app: &mut StudioApp, note: Option<&str>) {
    if let Some(note) = note {
        complete_current(app, false, note.into());
    }
    let Some(run) = app.workflow.run.take() else { return };
    let message = app.workflow.message.clone();
    let leftovers: Vec<TestJob> = run.current.into_iter().chain(run.queue).chain(run.repairing.into_iter().map(|(_, j)| j))
        .chain(run.repair_waiting.into_iter().map(|(j, _)| j)).collect();
    for job in &leftovers {
        crate::views::batch::check_finished_all(app, &job.target, "Not tested: run stopped or cancelled");
    }
    if !message.is_empty() {
        app.workflow.message = message;
    }
    if run.resume_batch && !run.cancelled && !run.stopped {
        crate::views::batch::start_next(app);
    }
}

pub fn stop(app: &mut StudioApp, cancel: bool) {
    let mut repairs = Vec::new();
    if let Some(run) = &mut app.workflow.run {
        run.stopped = true;
        run.cancelled |= cancel;
        // Nothing is running that could finish; let advance() see the cancellation.
        app.workflow.advance_pending |= cancel && run.waiting_elevation || run.current.is_none();
        if cancel {
            repairs = run.repairing.iter().map(|(j, _)| *j).collect();
        }
    }
    if cancel {
        for id in app.workflow.last_job.into_iter().chain(repairs) {
            if let Some(job) = app.job_mut(id) {
                job.proc.cancel();
            }
        }
    }
    crate::views::batch::stop_queue(app);
}

pub fn progress(app: &mut StudioApp, ui: &mut Ui) {
    crate::elevation::strip(app, ui);
    // One line: a long blocker reason must not push the page over the logs.
    let message = |ui: &mut Ui, text: &str| {
        ui.add(egui::Label::new(text).truncate()).on_hover_text(text);
    };
    if app.workflow.run.is_none() {
        if !app.workflow.message.is_empty() {
            ui.horizontal(|ui| message(ui, &app.workflow.message));
        }
        return;
    }
    ui.horizontal(|ui| {
        ui.spinner();
        if ui.button("Stop after this recipe").clicked() {
            stop(app, false);
        }
        if ui.button("Cancel now").clicked() {
            stop(app, true);
        }
        message(ui, &app.workflow.message);
    });
    // In parallel mode, who is where: the harness takes one app at a time.
    if app.workflow.run.as_ref().is_some_and(|r| r.parallel > 1)
        && let Some((testing, waiting, repairing)) = app.workflow.queue_summary()
    {
        let researching = app.jobs.iter().filter(|j| j.proc.is_running() && matches!(j.kind, JobKind::Agent { batch_item: Some(_), .. })).count();
        let mut parts = vec![format!("Testing: {}", testing.unwrap_or_else(|| "none".into()))];
        if !waiting.is_empty() {
            parts.push(format!("waiting: {}", waiting.join(", ")));
        }
        if !repairing.is_empty() {
            parts.push(format!("repairing: {}", repairing.join(", ")));
        }
        if researching > 0 {
            parts.push(format!("researching: {researching}"));
        }
        ui.label(RichText::new(parts.join(" · ")).small().weak());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn live_requires_complete_matching_evidence_and_successful_exit() {
        assert!(!evidence_passes(Step::Live, true, None));
        assert!(!evidence_passes(Step::Live, true, Some(&RecipeResult::default())));
        let result = RecipeResult {
            phases: results::VALIDATION_PHASES.iter().map(|name| results::Phase {
                name: Some((*name).into()), status: "Pass".into(), ..Default::default()
            }).collect(), ..Default::default()
        };
        assert!(evidence_passes(Step::Live, true, Some(&result)));
        assert!(!evidence_passes(Step::Live, false, Some(&result)));
    }

    #[test]
    fn environmental_failures_do_not_trigger_recipe_repairs() {
        assert!(environmental("MSI exit code 1618"));
        assert!(environmental("App already installed; refusing without -Force"));
        assert!(environmental("Recipe sets manualDownload but no SoftwareDropbox path is configured in preferences.yaml."));
        assert!(environmental("Nothing is staged in the software dropbox for 'autodeskrevit' (folder 'Revit')."));
        assert!(!environmental("PostInstallDetect failed: wrong detection rule"));
    }

    #[test]
    fn creation_consent_is_scoped_to_one_known_recipe_id() {
        let task = AgentTask::Create { app: "My App".into(), id_hint: String::new(), vendor_url: String::new(), notes: String::new() };
        assert_eq!(task_id(&task), Some("myapp".into()));
        assert_eq!(task_id(&AgentTask::Review { id: "x".into() }), None);
    }

    #[test]
    fn five_attempts_allow_exactly_four_repairs_and_never_repair_blockers() {
        let mut job = TestJob { target: Target { id: "test".into(), items: Vec::new() }, attempt: 1, live: false, repair: true, vm: None };
        let mut run = Run {
            root: PathBuf::new(), queue: VecDeque::new(), current: Some(job.clone()), repairing: Vec::new(), repair_waiting: VecDeque::new(),
            options: Options::default(), resume_batch: false, parallel: 1, step: 0,
            stopped: false, cancelled: false, summary_dir: None, warned: false, elevated: None, waiting_elevation: false,
        };
        for expected in 1..=5 {
            assert_eq!(job.attempt, expected);
            assert!(!run.can_repair(&job, true));
            assert_eq!(run.can_repair(&job, false), expected < 5);
            if run.can_repair(&job, false) { job.attempt += 1; }
        }
        job.attempt = 1;
        run.cancelled = true;
        assert!(!run.can_repair(&job, false));
        run.cancelled = false;
        job.repair = false;
        assert!(!run.can_repair(&job, false));
    }

    #[test]
    fn default_live_option_is_not_consent() {
        let options = Options::default();
        assert!(options.live);
        assert_eq!(options.consent, Consent::None);
    }

    pub(crate) fn fake_app() -> (tempfile::TempDir, StudioApp) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Yardstick.Project.psd1"), "@{\nRuntimeRoot = '.'\nRecipesPath = 'Recipes'\nDevelopmentRecipes = 'Recipes\\Development'\n}\n").unwrap();
        std::fs::write(root.join("Yardstick.ps1"), "# never executed").unwrap();
        std::fs::create_dir_all(root.join(r"Recipes\Development")).unwrap();
        std::fs::create_dir_all(root.join("Icons")).unwrap();
        std::fs::write(root.join(r"Icons\app.png"), [0]).unwrap();
        std::fs::write(root.join(r"Recipes\Development\app.yaml"), "id: app\nurl: https://example.com/app.msi\nversion: '1.0'\ninstallScript: msiexec /i <filename> /qn\nuninstallScript: msiexec /x <productcode> /qn\niconFile: app.png\ndisplayName: App\npublisher: Test\ndescription: Fake harness app\ndetectionType: msi\n").unwrap();
        let text = std::fs::read_to_string(root.join(r"Recipes\Development\app.yaml")).unwrap().replace("id: app", "id: broken");
        std::fs::write(root.join(r"Recipes\Development\broken.yaml"), &text).unwrap();
        let user = text.replace("id: broken", "id: user").replace("displayName: App", "displayName: App\ninstallExperience: user");
        std::fs::write(root.join(r"Recipes\Development\user.yaml"), user).unwrap();
        std::fs::write(root.join(r"Recipes\Development\present.yaml"), text.replace("id: broken", "id: present")).unwrap();
        let ws = ystudio_core::workspace::Workspace::open(root, &[], &[]).unwrap();
        std::fs::create_dir_all(&ws.layout.harness).unwrap();
        let trace = harness::ps_quote(&root.join("trace.txt").to_string_lossy());
        std::fs::write(ws.layout.harness.join("Test-RecipeSchema.ps1"),
            format!("param([string]$RecipePath)\nAdd-Content -LiteralPath {trace} -Value Schema\nif ([IO.Path]::GetFileNameWithoutExtension($RecipePath) -eq 'broken') {{ throw 'Fake schema failure' }}\n")).unwrap();
        std::fs::write(ws.layout.harness.join("Invoke-RecipeLab.ps1"),
            format!("param([string]$RecipePath, [string]$Stage)\nAdd-Content -LiteralPath {trace} -Value $Stage\n")).unwrap();
        let artifacts = harness::ps_quote(&ws.layout.harness_artifacts.to_string_lossy());
        std::fs::write(ws.layout.harness.join("Invoke-RecipeInstallTest.ps1"), format!(r#"
param([string[]]$RecipePath, [switch]$WhatIf, [switch]$NoElevate, [switch]$DiscardInstaller, [switch]$ElevatedChild,
[int]$InstallTimeoutMinutes, [int]$DetectionSettleSeconds, [int]$ResidueSettleSeconds)
$label = if ($WhatIf) {{ 'DryRun' }} elseif ($ElevatedChild) {{ 'Live elevated' }} elseif ($NoElevate) {{ 'Live user' }} else {{ 'Live prompting' }}
Add-Content -LiteralPath {trace} -Value $label
$names = if ($WhatIf) {{ @('Schema','Download','PreDetect') }} else {{
    @('Schema','Download','PreDetect','Install','PostInstallDetect','Uninstall','PostUninstallDetect','Residue')
}}
$phases = @($names | ForEach-Object {{ @{{ Name = $_; Status = 'Pass' }} }})
if ($WhatIf) {{ $phases += @{{ Name = 'Install'; Status = 'Skip' }} }}
$id = [IO.Path]::GetFileNameWithoutExtension($RecipePath[0])
$overall = 'Pass'
if ($id -eq 'present') {{ $phases[2] = @{{ Name = 'PreDetect'; Status = 'Blocked'; Detail = 'App is already installed' }}; $overall = 'Blocked' }}
$dir = Join-Path (Join-Path {artifacts} '_install-tests') ([DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss-fffffff'))
New-Item -ItemType Directory -Path $dir -Force | Out-Null
@{{ Results = @(@{{ Id = $id; Overall = $overall; Phases = $phases }}) }} |
    ConvertTo-Json -Depth 8 | Set-Content (Join-Path $dir 'summary.json')
"#)).unwrap();
        (dir, StudioApp::isolated_for_tests(ws))
    }

    fn drain(app: &mut StudioApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while app.workflow.run.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_for_tests();
        }
        if app.workflow.run.is_some() {
            stop(app, true);
            panic!("Fake harness pipeline timed out: {}", app.workflow.message);
        }
    }

    #[test]
    fn fake_harness_runs_all_stages_and_continues_after_missing_and_failed_recipes() {
        let (dir, mut app) = fake_app();
        let mut batch = ystudio_core::intake::Batch::new(ystudio_core::intake::Document {
            path: dir.path().join("requests.txt"), format: "text".into(), records: Vec::new(),
        }, &[]);
        // Absolute id keeps this test's batch persistence entirely in its temporary folder.
        batch.id = dir.path().join("saved-batch").to_string_lossy().into_owned();
        assert!(batch.dir().starts_with(dir.path()));
        batch.items = vec![
            ystudio_core::intake::BatchItem { app: "Missing".into(), ..Default::default() },
            ystudio_core::intake::BatchItem { app: "Broken".into(), ..Default::default() },
            ystudio_core::intake::BatchItem { app: "App".into(), ..Default::default() },
        ];
        let batch_id = batch.id.clone();
        let batch_dir = batch.dir();
        app.batch.batch = Some(batch);
        let options = Options { consent: Consent::Confirmed, ..Options::default() };
        connect_in_process(&mut app);
        start(&mut app, vec![
            Target { id: "missing".into(), items: vec![(batch_id.clone(), 0)] },
            Target { id: "broken".into(), items: vec![(batch_id.clone(), 1)] },
            Target { id: "app".into(), items: vec![(batch_id, 2)] },
        ], options, false, false);
        drain(&mut app);
        let trace = std::fs::read_to_string(dir.path().join("trace.txt")).unwrap();
        assert_eq!(trace.lines().collect::<Vec<_>>(), ["Schema", "Schema", "Download", "Package", "DryRun", "Live elevated"]);
        assert!(Step::ALL.iter().all(|step| app.step_state("app", *step) == Some(StepState::Pass)));
        assert!(app.workflow.message.contains("Validated"));
        let saved = ystudio_core::intake::Batch::load(&batch_dir).unwrap();
        assert_eq!(saved.items[0].status, ystudio_core::intake::ItemStatus::Failed);
        assert_eq!(saved.items[1].status, ystudio_core::intake::ItemStatus::Failed);
        assert_eq!(saved.items[2].status, ystudio_core::intake::ItemStatus::Done);
        assert!(saved.items[2].checks[0].passed);
        // The passing live run is recorded against the recipe's contents.
        assert!(app.completion("app").is_complete());
        assert!(!app.completion("broken").is_complete());
        let recipe = dir.path().join(r"Recipes\Development\app.yaml");
        std::fs::write(&recipe, std::fs::read_to_string(&recipe).unwrap() + "notes: edited\n").unwrap();
        app.refresh_recipes();
        assert!(matches!(app.completion("app"), ystudio_core::validation::Completion::Changed(_)));
        assert!(saved.items[2].checks[0].summary_dir.as_ref().unwrap().is_dir());
        assert!(saved.report().contains("app: Validated"));
        assert!(saved.items[2].checks[0].note.contains("live test elevated"), "{}", saved.items[2].checks[0].note);
        assert!(matches!(app.elevation, crate::elevation::State::Off), "the session ends with the run");
    }

    fn connect_in_process(app: &mut StudioApp) {
        let session = ystudio_core::elevation::Session::in_process(None).unwrap();
        app.elevation = crate::elevation::State::Ready { session, since: std::time::Instant::now(), tests: 0 };
    }

    fn trace(dir: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(dir.path().join("trace.txt")).unwrap().lines().map(str::to_string).collect()
    }

    fn wait_for_uac_step(app: &mut StudioApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while !app.workflow.message.contains("waiting for UAC") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_for_tests();
        }
        assert!(app.workflow.message.contains("waiting for UAC"), "{}", app.workflow.message);
    }

    #[test]
    fn blocked_evidence_is_summarised_in_one_line_and_never_repaired() {
        let (_dir, mut app) = fake_app();
        start(&mut app, vec![Target { id: "present".into(), items: Vec::new() }], Options { live: false, ..Options::default() }, true, false);
        drain(&mut app);
        let message = &app.workflow.message;
        assert_eq!(
            message,
            "present: Blocked (environment or incomplete harness evidence): Install test (dry run): overall Blocked: PreDetect Blocked (App is already installed)"
        );
        assert!(!app.jobs.iter().any(|j| matches!(j.kind, JobKind::WorkflowRepair { .. })));
    }

    #[test]
    fn repair_copies_shipped_recipes_to_development_and_leaves_passing_ones_alone() {
        let (dir, mut app) = fake_app();
        let original = std::fs::read_to_string(dir.path().join(r"Recipes\Development\app.yaml")).unwrap().replace("id: app", "id: shipped");
        let shipped = dir.path().join(r"Recipes\shipped.yaml");
        std::fs::write(&shipped, &original).unwrap();
        app.refresh_recipes();
        let targets = vec![Target { id: "shipped".into(), items: Vec::new() }];
        copy_shipped_to_development(&mut app, &targets).unwrap();
        let copy = app.ws.as_ref().unwrap().development_recipe_path("shipped");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), original);
        // Already copied: nothing to do, and the copy is not overwritten.
        copy_shipped_to_development(&mut app, &targets).unwrap();

        connect_in_process(&mut app);
        start(&mut app, targets, Options { consent: Consent::Confirmed, ..Options::default() }, true, false);
        drain(&mut app);
        assert!(app.workflow.message.starts_with("shipped: Validated"), "{}", app.workflow.message);
        assert!(!app.jobs.iter().any(|j| matches!(j.kind, JobKind::WorkflowRepair { .. })));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&shipped).unwrap(), original);
    }

    #[test]
    fn user_scope_live_tests_run_unelevated_without_asking_for_elevation() {
        let (dir, mut app) = fake_app();
        let options = Options { consent: Consent::Confirmed, ..Options::default() };
        start(&mut app, vec![Target { id: "user".into(), items: Vec::new() }], options, false, false);
        drain(&mut app);
        assert_eq!(trace(&dir).last().map(String::as_str), Some("Live user"));
        assert_eq!(app.step_state("user", Step::Live), Some(StepState::Pass));
        assert!(matches!(app.elevation, crate::elevation::State::Off));
    }

    #[test]
    fn unavailable_elevation_blocks_system_recipes_without_repair_and_continues() {
        let (dir, mut app) = fake_app();
        app.elevation = crate::elevation::State::Unavailable("The UAC prompt was declined.".into());
        let options = Options { consent: Consent::Confirmed, ..Options::default() };
        start(&mut app, vec![
            Target { id: "app".into(), items: Vec::new() },
            Target { id: "user".into(), items: Vec::new() },
        ], options, true, false);
        drain(&mut app);
        let trace = trace(&dir);
        assert!(!trace.iter().any(|l| l == "Live elevated" || l == "Live prompting"), "{trace:?}");
        assert_eq!(trace.last().map(String::as_str), Some("Live user"));
        assert!(!app.jobs.iter().any(|j| matches!(j.kind, JobKind::WorkflowRepair { .. })));
        assert_eq!(app.step_state("app", Step::Live), None);
        assert_eq!(app.step_state("user", Step::Live), Some(StepState::Pass));
    }

    #[test]
    fn live_step_waits_for_the_uac_answer_then_runs_elevated() {
        let (dir, mut app) = fake_app();
        let (tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        let options = Options { consent: Consent::Confirmed, ..Options::default() };
        start(&mut app, vec![Target { id: "app".into(), items: Vec::new() }], options, false, false);
        wait_for_uac_step(&mut app);
        assert_eq!(trace(&dir).last().map(String::as_str), Some("DryRun"));
        tx.send(ystudio_core::elevation::Session::in_process(None)).unwrap();
        drain(&mut app);
        assert_eq!(trace(&dir).last().map(String::as_str), Some("Live elevated"));
        assert!(app.workflow.message.contains("Validated"), "{}", app.workflow.message);
    }

    fn ready_vm(app: &mut StudioApp, dir: &std::path::Path) {
        let state = ystudio_core::vm::VmState {
            vm_name: app.settings.vm.name.clone(),
            vm_id: "id".into(),
            checkpoint: ystudio_core::vm::CLEAN_CHECKPOINT.into(),
            checkpoint_unix: 1_796_339_540,
            os_build: "26300.9974".into(),
            edition: "Windows 11 Enterprise 26H2".into(),
        };
        app.vm_ui = crate::views::vm::VmUiState::with_state_for_tests(Some(state), dir);
    }

    #[test]
    fn a_ready_preferred_vm_takes_the_live_test_and_waits_for_uac() {
        let (dir, mut app) = fake_app();
        ready_vm(&mut app, dir.path());
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        start(&mut app, vec![Target { id: "app".into(), items: Vec::new() }], Options { consent: Consent::Confirmed, ..Options::default() }, false, false);
        wait_for_uac_step(&mut app);
        assert!(app.workflow.message.contains("in the test VM"), "{}", app.workflow.message);
        assert_eq!(trace(&dir).last().map(String::as_str), Some("DryRun"), "nothing ran live on this computer");
    }

    #[test]
    fn a_run_that_chose_the_vm_never_falls_back_to_this_computer() {
        let (dir, mut app) = fake_app();
        // Not built: the VM is not ready.
        let options = Options { consent: Consent::Confirmed, vm: Some(true), ..Options::default() };
        start(&mut app, vec![Target { id: "app".into(), items: Vec::new() }], options, false, false);
        drain(&mut app);
        assert!(app.workflow.message.contains("not ready") || app.status.text.contains("not ready"), "{} / {}", app.workflow.message, app.status.text);
        assert_ne!(trace(&dir).last().map(String::as_str), Some("Live elevated"));
        assert!(!trace(&dir).iter().any(|t| t.starts_with("Live")));
    }

    /// The Test tab with `app` open and its live consent given.
    fn bench_live(app: &mut StudioApp, dir: &std::path::Path) {
        app.open_recipe(&dir.join(r"Recipes\Development\app.yaml"));
        app.bench.live_ack = true;
    }

    #[test]
    fn the_test_tab_sends_its_live_test_to_a_ready_vm_and_waits_for_uac() {
        let (dir, mut app) = fake_app();
        ready_vm(&mut app, dir.path());
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        bench_live(&mut app, dir.path());
        assert!(app.run_step(Step::Live));
        assert!(app.bench.vm_pending.as_ref().is_some_and(|(id, _)| id == "app"));
        assert_eq!(app.step_state("app", Step::Live), Some(StepState::Running));
        assert!(app.jobs.is_empty(), "nothing runs on this computer");
        // The pending test keeps the session from closing.
        app.poll_for_tests();
        assert!(crate::elevation::waiting(&app));
        // A declined prompt fails the step instead of leaving it waiting.
        app.elevation = crate::elevation::State::Unavailable("The UAC prompt was declined.".into());
        app.poll_for_tests();
        assert!(app.bench.vm_pending.is_none());
        assert_eq!(app.step_state("app", Step::Live), Some(StepState::Fail));
        assert!(app.status.text.contains("declined"), "{}", app.status.text);
    }

    #[test]
    fn the_test_tab_never_moves_a_vm_test_to_this_computer() {
        let (dir, mut app) = fake_app();
        bench_live(&mut app, dir.path());
        app.bench.vm = Some(true);
        assert!(!app.run_step(Step::Live));
        assert!(app.status.text.contains("not ready"), "{}", app.status.text);
        assert!(app.jobs.is_empty());
        // Choosing this computer over a ready VM runs the harness here.
        ready_vm(&mut app, dir.path());
        bench_live(&mut app, dir.path());
        app.bench.vm = Some(false);
        assert!(app.run_step(Step::Live));
        assert!(app.bench.vm_pending.is_none());
        assert_eq!(app.jobs.len(), 1);
    }

    #[test]
    fn the_test_tab_live_dialog_offers_the_ready_vm() {
        let (dir, mut app) = fake_app();
        app.open_recipe(&dir.path().join(r"Recipes\Development\app.yaml"));
        app.view = crate::app::View::TestBench;
        app.bench.live_modal = true;
        ready_vm(&mut app, dir.path());
        render(&mut app, "live-modal-vm", 1400, 900);
        app.bench.vm = Some(false);
        render(&mut app, "live-modal-this-computer", 1400, 900);
    }

    #[test]
    fn the_consent_dialog_offers_the_ready_vm() {
        let (dir, mut app) = fake_app();
        app.workflow.request = Some(Request::BatchTests(vec![Target { id: "app".into(), items: Vec::new() }]));
        render(&mut app, "consent-no-vm", 1400, 900);
        ready_vm(&mut app, dir.path());
        render(&mut app, "consent-vm", 1400, 900);
        app.workflow.options.vm = Some(false);
        render(&mut app, "consent-vm-unticked", 1400, 900);
    }

    #[test]
    fn a_run_can_choose_this_computer_over_a_ready_vm() {
        let (dir, mut app) = fake_app();
        ready_vm(&mut app, dir.path());
        let (tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        let options = Options { consent: Consent::Confirmed, vm: Some(false), ..Options::default() };
        start(&mut app, vec![Target { id: "app".into(), items: Vec::new() }], options, false, false);
        wait_for_uac_step(&mut app);
        assert!(!app.workflow.message.contains("test VM"), "{}", app.workflow.message);
        tx.send(ystudio_core::elevation::Session::in_process(None)).unwrap();
        drain(&mut app);
        assert_eq!(trace(&dir).last().map(String::as_str), Some("Live elevated"));
    }

    #[test]
    fn cancelling_while_waiting_for_uac_stops_the_run() {
        let (_dir, mut app) = fake_app();
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        let options = Options { consent: Consent::Confirmed, ..Options::default() };
        start(&mut app, vec![Target { id: "app".into(), items: Vec::new() }], options, false, false);
        wait_for_uac_step(&mut app);
        stop(&mut app, true);
        app.poll_for_tests();
        assert!(app.workflow.run.is_none());
        assert!(app.workflow.message.contains("Cancelled"), "{}", app.workflow.message);
        // The next frame notices nothing needs the session any more.
        app.poll_for_tests();
        assert!(matches!(app.elevation, crate::elevation::State::Off));
    }

    #[test]
    fn safe_pipeline_never_runs_live_and_unconfirmed_live_starts_nothing() {
        let (dir, mut app) = fake_app();
        let target = Target { id: "app".into(), items: Vec::new() };
        start(&mut app, vec![target.clone()], Options::default(), false, false);
        assert!(app.jobs.is_empty());
        assert!(app.status.error);
        start(&mut app, vec![target], Options { live: false, ..Options::default() }, false, false);
        drain(&mut app);
        let trace = std::fs::read_to_string(dir.path().join("trace.txt")).unwrap();
        assert_eq!(trace.lines().collect::<Vec<_>>(), ["Schema", "Download", "Package", "DryRun"]);
        assert_eq!(app.step_state("app", Step::Live), None);
        assert!(app.workflow.message.contains("live test still required"));
    }

    /// Polls until no harness job runs (repairs are fake jobs the test finishes).
    fn settle(app: &mut StudioApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.jobs.iter().any(|j| j.proc.is_running() && matches!(j.kind, JobKind::WorkflowHarness { .. })) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_for_tests();
        }
        app.poll_for_tests();
    }

    #[test]
    fn multi_agent_mode_tests_the_next_app_while_a_failed_one_is_repaired() {
        let (_dir, mut app) = fake_app();
        app.settings.agent_multi = true;
        app.settings.agent_backend = ystudio_core::agent::AgentBackend::ClaudeCode;
        app.settings.agent_parallel = 3;
        assert_eq!(parallel_agents(&app), 3);
        app.workflow.fake_repairs = Some(Vec::new());
        let targets = vec![Target { id: "broken".into(), items: Vec::new() }, Target { id: "app".into(), items: Vec::new() }];
        start(&mut app, targets, Options { live: false, attempts: 2, ..Options::default() }, true, false);
        settle(&mut app);
        // broken failed its schema check and went to a repair agent; the harness
        // moved on and finished app meanwhile instead of waiting.
        let run = app.workflow.run.as_ref().expect("the coordinator waits for the repair");
        assert!(run.current.is_none() && run.queue.is_empty());
        assert_eq!(run.repairing.iter().map(|(_, j)| (j.target.id.as_str(), j.attempt)).collect::<Vec<_>>(), [("broken", 2)]);
        assert_eq!(app.step_state("app", Step::DryRun), Some(StepState::Pass));
        assert_eq!(agents_running(&app), 1);

        // The repair ends: broken rejoins the queue and is tested again; with
        // two attempts it then fails for good and the coordinator ends.
        let feed = app.workflow.fake_repairs.as_mut().unwrap().remove(0);
        feed.exited(Some(0));
        app.poll_for_tests();
        settle(&mut app);
        assert!(app.workflow.run.is_none(), "{}", app.workflow.message);
        assert!(app.workflow.message.starts_with("broken: Checks failed"), "{}", app.workflow.message);
    }

    #[test]
    fn sequential_mode_waits_for_the_repair_before_testing_the_next_app() {
        let (_dir, mut app) = fake_app();
        app.settings.agent_parallel = 1;
        assert_eq!(parallel_agents(&app), 1);
        app.workflow.fake_repairs = Some(Vec::new());
        let targets = vec![Target { id: "broken".into(), items: Vec::new() }, Target { id: "app".into(), items: Vec::new() }];
        start(&mut app, targets, Options { live: false, attempts: 2, ..Options::default() }, true, false);
        settle(&mut app);
        let run = app.workflow.run.as_ref().unwrap();
        assert_eq!(run.queue.iter().map(|j| j.target.id.as_str()).collect::<Vec<_>>(), ["app"], "app waits");
        assert_eq!(app.step_state("app", Step::DryRun), None);
        app.workflow.fake_repairs.as_mut().unwrap().remove(0).exited(Some(0));
        app.poll_for_tests();
        settle(&mut app);
        assert!(app.workflow.run.is_none());
        assert_eq!(app.step_state("app", Step::DryRun), Some(StepState::Pass));
    }

    #[test]
    fn agents_at_once_applies_to_every_backend_and_is_capped() {
        let (_dir, mut app) = fake_app();
        assert_eq!(parallel_agents(&app), 3, "three at once by default");
        app.settings.agent_parallel = 4;
        app.settings.agent_backend = ystudio_core::agent::AgentBackend::Codex;
        assert_eq!(parallel_agents(&app), 4, "separate Codex processes run side by side");
        app.settings.agent_parallel = 50;
        assert_eq!(parallel_agents(&app), 8);
        app.settings.agent_parallel = 0;
        assert_eq!(parallel_agents(&app), 1);
    }

    /// A recipe that joins a running coordinator gets a live test only with its
    /// own consent, never with the consent given for the run's other recipes.
    #[test]
    fn a_joining_recipe_brings_its_own_live_consent() {
        let (_dir, mut app) = fake_app();
        app.workflow.fake_repairs = Some(Vec::new());
        let consented = Options { live: true, consent: Consent::Confirmed, attempts: 2, vm: None };
        start(&mut app, vec![Target { id: "broken".into(), items: Vec::new() }], consented.clone(), true, false);
        assert!(app.workflow.run.is_some());
        enqueue(&mut app, Target { id: "app".into(), items: Vec::new() }, Options { live: false, ..consented.clone() }, true, false);
        enqueue(&mut app, Target { id: "user".into(), items: Vec::new() }, Options { live: true, consent: Consent::None, attempts: 2, vm: None }, false, false);
        let run = app.workflow.run.as_ref().unwrap();
        let joined: Vec<(&str, bool, bool)> = run.queue.iter().map(|j| (j.target.id.as_str(), j.live, j.repair)).collect();
        assert_eq!(joined, [("app", false, true), ("user", false, false)]);
        assert!(testing(&app, "APP") && !testing(&app, "present"));
    }

    #[test]
    fn cancelling_a_harness_job_never_starts_a_repair_or_the_next_recipe() {
        let (_dir, mut app) = fake_app();
        start(&mut app, vec![
            Target { id: "app".into(), items: Vec::new() },
            Target { id: "broken".into(), items: Vec::new() },
        ], Options { live: false, ..Options::default() }, true, false);
        // Exercise the shared console's cancellation path, not just the workflow button.
        let id = app.workflow.last_job.unwrap();
        app.job_mut(id).unwrap().proc.cancel();
        drain(&mut app);
        assert_eq!(app.jobs.len(), 1);
        assert!(app.workflow.message.contains("Cancelled"));
        assert_eq!(app.step_state("app", Step::Download), None);
    }

    pub(crate) fn render(app: &mut StudioApp, name: &str, width: u32, height: u32) {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, app.settings.dark_mode);
        let mut renderer = crate::soft::SoftRenderer::new();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32))),
                time: Some(frame as f64 * 0.5),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.frame(ui));
            renderer.set_textures(&output.textures_delta);
            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
            assert!(!primitives.is_empty());
            renderer.paint(width as usize, height as usize, output.pixels_per_point, ctx.global_style().visuals.panel_fill, &primitives);
            renderer.free_textures(&output.textures_delta);
            output.textures_delta.clear();
        }
        save_screenshot(&renderer, name, width, height);
    }

    /// Writes what `renderer` painted to `YSTUDIO_TEST_SCREENSHOT_DIR`, when set.
    pub(crate) fn save_screenshot(renderer: &crate::soft::SoftRenderer, name: &str, width: u32, height: u32) {
        assert_eq!(renderer.pixels().len(), (width * height) as usize);
        if let Some(dir) = std::env::var_os("YSTUDIO_TEST_SCREENSHOT_DIR") {
            let dir = PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let bytes = renderer.pixels().iter().flat_map(|pixel| [
                (pixel >> 16) as u8, (pixel >> 8) as u8, *pixel as u8,
            ]).collect();
            image::RgbImage::from_raw(width, height, bytes).unwrap().save(dir.join(format!("{name}.png"))).unwrap();
        }
    }

    /// A short window with the console open: the request log must not cover
    /// the header, and the table must stay between the two.
    #[test]
    fn requests_log_leaves_room_for_the_table_in_a_short_window() {
        let (dir, mut app) = fake_app();
        let mut batch = ystudio_core::intake::Batch::from_items("short", vec![ystudio_core::intake::BatchItem {
            app: "App".into(), source: "#1".into(), include: true, existing_recipe: "app".into(), ..Default::default()
        }]);
        batch.id = dir.path().join("short-batch").to_string_lossy().into_owned();
        assert!(crate::views::batch::open_made(&mut app, batch));
        let spec = |n: u32| ystudio_core::process::ProcessSpec::new("log", "cmd", dir.path()).args(["/d", "/c", &format!("for /l %i in (1,1,{n}) do @echo line %i")]);
        let log = app.start_job(spec(40), JobKind::GitFetch).unwrap();
        let console = app.start_job(spec(10), JobKind::GitFetch).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while [log, console].iter().any(|j| app.job(*j).unwrap().proc.is_running()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_for_tests();
        }
        app.batch.run_job = Some(log);
        app.batch.show_log = true;
        app.console_open = true;
        app.console_job = Some(console);
        render(&mut app, "requests-log-short", 1315, 697);
        render(&mut app, "requests-log-minimum", 900, 600);
        app.console_open = false;
        render(&mut app, "requests-log-tall", 1400, 900);
        // Licensed media with nowhere to stage it: warned before anything runs.
        let recipe = dir.path().join(r"Recipes\Development\app.yaml");
        let text = std::fs::read_to_string(&recipe).unwrap();
        std::fs::write(&recipe, text + "manualDownload: true\n").unwrap();
        app.refresh_recipes();
        render(&mut app, "requests-no-dropbox", 1400, 900);
    }

    #[test]
    fn batch_agent_and_consent_surfaces_render_at_normal_and_minimum_widths() {
        let (_dir, mut app) = fake_app();
        let mut batch = ystudio_core::intake::Batch::new(ystudio_core::intake::Document {
            path: PathBuf::from("requests.txt"), format: "text".into(), records: Vec::new(),
        }, &[]);
        batch.items = vec![ystudio_core::intake::BatchItem {
            app: "App".into(), source: "TEST-1".into(), include: true, existing_recipe: "app".into(), ..Default::default()
        }];
        app.batch.batch = Some(batch);
        render(&mut app, "batch-wide", 1400, 900);
        app.batch.selected_items.insert(0);
        render(&mut app, "batch-selected-controls", 1400, 900);
        app.batch.selected_items.clear();
        app.batch.selected = Some(0);
        render(&mut app, "batch-single-recipe-controls", 1400, 900);
        app.batch.selected = None;
        request(&mut app, Request::BatchRepair(vec![Target { id: "app".into(), items: Vec::new() }]));
        render(&mut app, "batch-repair-consent", 1400, 900);
        app.workflow.request = None;
        let targets = vec![Target { id: "app".into(), items: Vec::new() }];
        request(&mut app, Request::BatchTests(targets));
        render(&mut app, "batch-consent-narrow", 900, 600);
        assert!(app.workflow.request.is_some());
        assert!(app.jobs.is_empty());
        app.workflow.request = None;
        app.open_recipe_by_id("app");
        app.view = crate::app::View::Designer;
        crate::views::chat::open_for(&mut app, "app");
        render(&mut app, "chat-narrow", 900, 600);
        app.chat.open = false;
        app.recipe.as_mut().unwrap().text.push_str("description: unsaved edit\n");
        crate::views::batch::prompt_clear_for_tests(&mut app);
        render(&mut app, "batch-clear-open-dirty", 1400, 900);
        crate::views::batch::dismiss_removal_for_tests(&mut app);
        let recipe = app.recipe.as_mut().unwrap();
        recipe.text.clone_from(&recipe.saved);
        app.view = crate::app::View::Batch;
        app.settings.dark_mode = false;
        render(&mut app, "batch-light", 1400, 900);
        // The elevated session's states, kept alive by a pending consent request.
        app.settings.dark_mode = true;
        app.workflow.request = Some(Request::BatchTests(vec![Target { id: "app".into(), items: Vec::new() }]));
        connect_in_process(&mut app);
        render(&mut app, "elevation-ready", 1400, 900);
        app.elevation = crate::elevation::State::Unavailable("The UAC prompt was declined.".into());
        render(&mut app, "elevation-unavailable-narrow", 900, 600);
        let (_tx, rx) = std::sync::mpsc::channel();
        app.elevation = crate::elevation::State::Waiting { rx, since: std::time::Instant::now() };
        app.workflow.request = None;
        app.workflow.run = Some(Run {
            root: app.ws.as_ref().unwrap().root.clone(), queue: VecDeque::new(),
            current: Some(TestJob { target: Target { id: "app".into(), items: Vec::new() }, attempt: 1, live: true, repair: false, vm: None }),
            repairing: Vec::new(), repair_waiting: VecDeque::new(), parallel: 1,
            options: Options::default(), resume_batch: false, step: 5,
            stopped: false, cancelled: false, summary_dir: None, warned: false, elevated: None, waiting_elevation: true,
        });
        app.workflow.message = "app: waiting for UAC approval to run the system-context live test".into();
        render(&mut app, "elevation-waiting", 1400, 900);
        app.workflow.run = None;
    }

    #[test]
    fn settings_update_banner_current_icon_and_completion_render() {
        let (dir, mut app) = fake_app();
        let icon = image::RgbaImage::from_fn(64, 64, |x, y| image::Rgba([40, 120 + (x * 2) as u8, 200 - (y * 2) as u8, 255]));
        icon.save(dir.path().join(r"Icons\app.png")).unwrap();
        let ws = app.ws.clone().unwrap();
        let mut ledger = ystudio_core::validation::Ledger::load(&ws.layout.harness_artifacts);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        assert!(ledger.record("app", &ws.development_recipe_path("app"), later, results::Verdict::Validated, "2026-11-09 10:00:00", None).unwrap());
        ledger.save().unwrap();
        app.refresh_runs();
        assert!(app.completion("app").is_complete());

        app.update.status = crate::views::update::Status::Available(ystudio_core::update::Release {
            version: "9.9.9".into(), notes: "Big release".into(), html_url: String::new(),
            asset_name: "x.msi".into(), asset_url: String::new(), size: 1, sha256: None,
        });
        app.view = crate::app::View::Recipes;
        render(&mut app, "recipes-complete-update-banner", 1400, 900);
        app.view = crate::app::View::Settings;
        app.settings.repositories.push(ystudio_core::settings::RepoEntry { url: "https://github.com/acme/Yardstick".into(), label: "Acme".into() });
        render(&mut app, "settings", 1400, 1100);
        render(&mut app, "settings-narrow", 900, 600);
        crate::views::icons::prepare_for_recipe(&mut app, "app");
        app.icons.auto_search = false;
        app.view = crate::app::View::Icons;
        render(&mut app, "icons-current", 1400, 900);
        std::fs::remove_file(dir.path().join(r"Icons\app.png")).unwrap();
        render(&mut app, "icons-current-missing", 1400, 900);
    }

    #[test]
    fn launcher_recipe_tabs_and_studio_made_requests_render() {
        let (dir, mut app) = fake_app();
        std::fs::create_dir_all(dir.path().join(r".claude\skills\yardstick-recipes")).unwrap();
        std::fs::write(dir.path().join(r".claude\skills\yardstick-recipes\SKILL.md"), "# skill").unwrap();
        app.refresh_recipes();
        app.view = crate::app::View::Home;
        render(&mut app, "home-launcher", 1400, 1000);
        render(&mut app, "home-launcher-narrow", 900, 700);

        // Every page of the open recipe shares its header and tabs.
        assert!(app.open_recipe_by_id("app"));
        for (view, _, name) in crate::views::RECIPE_TABS {
            crate::views::open_recipe_tab(&mut app, view);
            app.icons.auto_search = false;
            render(&mut app, &format!("recipe-tab-{}", name.to_lowercase()), 1400, 900);
        }
        assert_eq!(app.icons.recipe_id.as_deref(), Some("app"));

        app.view = crate::app::View::Recipes;
        app.library.selecting = true;
        app.library.picked.extend(["app".to_string(), "user".to_string()]);
        render(&mut app, "library-update-several", 1400, 900);
        app.library.selecting = false;
        app.library.adding_to_builder = true;
        render(&mut app, "library-add-to-builder", 1400, 900);
        let items = crate::views::batch::update_items(&app, &["app".into(), "user".into()], "vendor moved");
        assert_eq!(items[0].app, "App");
        assert!(items.iter().all(|i| i.request == ystudio_core::intake::RequestKind::Update && i.notes == "vendor moved"));
        assert_eq!(items[1].existing_recipe, "user");

        app.library.adding_to_builder = false;
        crate::views::batch::show_new_recipe(&mut app);
        app.batch.new_recipe.display = "Obsidian".into();
        app.batch.new_recipe.id = "obsidian".into();
        render(&mut app, "recipe-builder-new-recipe", 1400, 900);
        app.batch.paste = Some("Notepad++\n7-Zip 24.08".into());
        render(&mut app, "paste-requests", 1400, 900);
        app.batch.paste = None;

        // A new recipe is a one-item request that goes straight to authoring.
        let mut batch = ystudio_core::intake::Batch::from_items("new Obsidian", vec![ystudio_core::intake::BatchItem {
            app: "Obsidian".into(), suggested_id: "obsidian".into(), ..Default::default()
        }]);
        batch.id = dir.path().join("made-batch").to_string_lossy().into_owned();
        assert!(crate::views::batch::open_made(&mut app, batch));
        assert_eq!(app.view, crate::app::View::Batch);
        request(&mut app, Request::BatchAuthor(vec![0]));
        assert!(app.workflow.request.is_some() && app.jobs.is_empty());
        render(&mut app, "requests-new-recipe-consent", 1400, 900);
        app.workflow.request = None;
        render(&mut app, "requests-new-recipe", 1400, 900);
    }

    #[test]
    fn publish_pushes_a_branch_and_offers_the_compare_page() {
        let Ok(git_exe) = ystudio_core::git::git_exe() else { return };
        let (dir, mut app) = fake_app();
        let root = dir.path().to_path_buf();
        let origin = tempfile::tempdir().unwrap();
        let g = |cwd: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new(&git_exe).args(args).current_dir(cwd).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        g(origin.path(), &["init", "--bare", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "/Recipes/Development/*\n/Icons/*\n/Artifacts/\n").unwrap();
        g(&root, &["init", "-b", "main"]);
        g(&root, &["config", "user.name", "Studio Test"]);
        g(&root, &["config", "user.email", "studio@example.com"]);
        g(&root, &["add", "-A"]);
        g(&root, &["commit", "-m", "base"]);
        g(&root, &["remote", "add", "origin", &origin.path().to_string_lossy()]);
        g(&root, &["push", "-u", "origin", "main"]);
        g(&root, &["remote", "set-head", "origin", "main"]);

        app.view = crate::app::View::Promote;
        render(&mut app, "publish-local-remote", 1400, 900);
        // The bare remote has no GitHub address; point the view at one.
        app.promote.repo = Some(((root.clone(), app.settings.repo_url.clone()), Ok(ystudio_core::promote::Repo {
            remote_url: origin.path().to_string_lossy().into_owned(), web_url: "https://github.com/o/r".into(), base: "main".into(),
        }), None));
        app.promote.selected.insert("app".into());
        app.promote.pull_requests_loaded = true;
        app.promote.pull_requests = vec![ystudio_core::promote::PullRequestStatus {
            number: 42,
            recipe_id: "app".into(),
            branch: "studio/app".into(),
            title: "Update recipe: app".into(),
            url: "https://github.com/o/r/pull/42".into(),
            state: "OPEN".into(),
            merged_at: String::new(),
            draft: false,
            merge_state: "BLOCKED".into(),
            review_decision: "CHANGES_REQUESTED".into(),
            updated_at: "2026-11-16T12:30:00Z".into(),
            checks: vec![
                ystudio_core::promote::PullCheck { name: "Recipe evidence".into(), workflow: "CI".into(), state: "SUCCESS".into(), url: "https://github.com/o/r/actions/runs/1".into() },
                ystudio_core::promote::PullCheck { name: "Windows runner".into(), workflow: "CI".into(), state: "IN_PROGRESS".into(), url: "https://github.com/o/r/actions/runs/2".into() },
            ],
            activity: vec![ystudio_core::promote::PullActivity {
                author: "copilot-pull-request-reviewer[bot]".into(), kind: "Review · COMMENTED".into(),
                body: "Consider preserving the existing validation evidence when this branch is updated.".into(),
                at: "2026-11-16T12:10:00Z".into(), url: "https://github.com/o/r/pull/42#pullrequestreview-1".into(),
            }],
        }];
        render(&mut app, "publish", 1400, 900);
        render(&mut app, "publish-narrow", 900, 700);
        app.promote.modal = true;
        render(&mut app, "publish-confirm", 1400, 900);
        app.promote.modal = false;

        crate::views::promote::start(&mut app, &["app".to_string()]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.promote.running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.poll_for_tests();
            crate::views::promote::poll(&mut app);
        }
        assert_eq!(app.promote.prompts.len(), 1, "{:?}", app.jobs.last().map(|j| j.proc.text()));
        assert_eq!(app.promote.prompts[0].1.url(), "https://github.com/o/r/compare/main...studio/app?expand=1");
        assert!(app.promote.selected.is_empty());
        let shipped = std::process::Command::new(&git_exe).args(["show", "studio/app:Recipes/app.yaml"]).current_dir(origin.path()).output().unwrap();
        assert!(String::from_utf8_lossy(&shipped.stdout).contains("id: app"));
        // Never tested here, so the evidence says so and Yardstick's check will ask for a test or a waiver.
        let evidence = std::process::Command::new(&git_exe).args(["show", "studio/app:Tests/RecipeEvidence/app.json"]).current_dir(origin.path()).output().unwrap();
        let evidence: serde_json::Value = serde_json::from_slice(&evidence.stdout).unwrap();
        assert_eq!((evidence["recipePath"].as_str(), evidence["validated"].as_bool()), (Some("Recipes/app.yaml"), Some(false)));
        render(&mut app, "publish-browser-prompt", 1400, 900);
    }

    /// Runs from a recipe's conversation are tracked as requests and re-run as asked.
    #[test]
    fn agent_tab_runs_become_requests_that_repeat_the_task() {
        let (dir, mut app) = fake_app();
        assert!(app.open_recipe_by_id("app"));
        crate::views::chat::open_for(&mut app, "app");
        let fix = AgentTask::Fix { id: "app".into(), evidence: "MSI 1603 in the install log".into(), notes: "x64 only".into() };
        let review = AgentTask::Review { id: "app".into() };
        let tracked = crate::views::agent::tracking_request(&app, &fix).unwrap();
        assert_eq!(crate::views::home::request_label(&tracked), "fix app");
        assert_eq!(tracked.items[0].app, "App");
        assert_eq!(crate::views::batch::task_for(&app, &tracked, 0), Some(fix.clone()));

        let mut items = tracked.items.clone();
        items.extend(crate::views::agent::tracking_request(&app, &review).unwrap().items);
        let mut batch = ystudio_core::intake::Batch::from_items("agent tab runs", items);
        batch.id = dir.path().join("agent-tab-runs").to_string_lossy().into_owned();
        let batch_id = batch.id.clone();
        assert!(crate::views::batch::open_made(&mut app, batch));
        assert_eq!(crate::views::batch::task_for(&app, app.batch.batch.as_ref().unwrap(), 1), Some(review));
        // Both finish without checks: the fix wrote the recipe, the review only read it.
        app.agent.reported = vec!["app".into()];
        crate::views::batch::agent_finished(&mut app, &batch_id, 0, Ok(()), false);
        crate::views::batch::agent_finished(&mut app, &batch_id, 1, Ok(()), false);
        let saved = ystudio_core::intake::Batch::load(std::path::Path::new(&batch_id)).unwrap();
        assert!(saved.items.iter().all(|i| i.status == ystudio_core::intake::ItemStatus::Done));
        assert_eq!(saved.items[1].action, ystudio_core::intake::ItemAction::Review);
        app.batch.selected = Some(0);
        render(&mut app, "requests-agent-tab-runs", 1400, 900);
    }

    /// A finished agent run's credits are read, logged and shown per run, per
    /// app and per model.
    #[test]
    fn agent_credits_are_recorded_and_shown() {
        let (dir, mut app) = fake_app();
        let rec = |model: &str, recipe: Option<&str>, credits: f64| ystudio_core::usage::UsageRecord {
            model: model.into(), recipe: recipe.map(String::from), credits, backend: "GitHub Copilot CLI".into(), ..Default::default()
        };
        app.usage = vec![
            rec("gpt-5.4", Some("app"), 4.0), rec("gpt-5.4", Some("app"), 2.0), rec("gpt-5.4", Some("user"), 3.0), rec("gpt-5.4", None, 1.0),
            rec("claude-opus-5.5", Some("app"), 10.0), rec("claude-opus-5.5", Some("broken"), 6.5),
            rec("claude-sonnet-5.5", Some("present"), 5.2), rec("claude-haiku-4.5", None, 2.7),
        ];

        // A run whose CLI wrote its usage file: the real JSON of a two-subagent fleet run.
        let usage_file = dir.path().join("usage.json");
        std::fs::write(&usage_file, r#"{"totalNanoAiu": 9191115000, "currentModel": "claude-haiku-4.5",
            "modelMetrics": {"claude-haiku-4.5": {"totalNanoAiu": 9191115000}},
            "agentMetrics": {"main": {}, "a": {"agentName": "general-purpose"}, "b": {"agentName": "general-purpose"}}}"#).unwrap();
        let mut spec = ystudio_core::process::ProcessSpec::new("agent", "cmd", dir.path()).args(["/d", "/c", "exit 0"]);
        spec.usage = Some(ystudio_core::usage::Pending { file: usage_file.clone(), kind: "fix".into(), recipe: Some("app".into()), backend: "GitHub Copilot CLI".into(), multi_agent: true });
        let id = app.start_job(spec, JobKind::GitFetch).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !app.usage_by_job.contains_key(&id) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll_for_tests();
        }
        let recorded = &app.usage_by_job[&id];
        assert!((recorded.credits - 9.191115).abs() < 1e-6 && recorded.subagents == 2 && recorded.recipe.as_deref() == Some("app"));
        assert!(app.job(id).unwrap().proc.text().contains("Used 9.19 AI credits (claude-haiku-4.5, 2 subagent(s))."));
        assert!(!usage_file.exists(), "the usage file is consumed");
        assert_eq!(app.usage.len(), 9);

        app.settings.agent_model = "claude-opus-5.5".into();
        app.settings.agent_multi = true;
        app.view = crate::app::View::Runs;
        render(&mut app, "usage-runs-dark", 1400, 900);
        app.settings.dark_mode = false;
        render(&mut app, "usage-runs-light", 1400, 900);
        app.settings.dark_mode = true;
        assert!(app.open_recipe_by_id("app"));
        crate::views::chat::open_for(&mut app, "app");
        render(&mut app, "usage-agent-picker", 1400, 900);
        app.chat.open = false;
        let mut batch = ystudio_core::intake::Batch::from_items("credits", vec![ystudio_core::intake::BatchItem {
            app: "App".into(), existing_recipe: "app".into(), request: ystudio_core::intake::RequestKind::Update, ..Default::default()
        }]);
        batch.id = dir.path().join("credits-batch").to_string_lossy().into_owned();
        assert!(crate::views::batch::open_made(&mut app, batch));
        render(&mut app, "usage-requests", 1400, 900);
    }

    /// The wizard against a stand-in Install-Yardstick.ps1 that follows the
    /// installer's -Status / -ResultPath contract.
    #[test]
    fn setup_wizard_reads_status_and_runs_development_only_setup() {
        if ystudio_core::setup::pwsh7(None).is_none() {
            return;
        }
        let (dir, mut app) = fake_app();
        let root = dir.path();
        std::fs::write(root.join("status.fake.json"), r#"{
          "schemaVersion": 1, "powerShellVersion": "7.6.9", "powershellYaml": { "installed": true, "version": "0.4.12" },
          "optionalModules": [
            { "name": "Selenium", "purpose": "recipes that drive a browser", "usedByRecipes": true, "minimumVersion": "4.0.0-preview3", "installedVersion": null, "isCurrent": false },
            { "name": "TUN.CredentialManager", "purpose": "recipes that sign in to a vendor portal", "usedByRecipes": true, "minimumVersion": null, "installedVersion": "3.0.2", "isCurrent": true },
            { "name": "Pester", "purpose": "running the unit tests in Tests\\Unit", "usedByRecipes": false, "minimumVersion": "5.0.0", "installedVersion": null, "isCurrent": false }
          ],
          "executionPolicy": { "policy": "Restricted", "scope": "CurrentUser", "groupPolicy": false, "allowsScripts": false },
          "preferences": { "exists": false, "path": "x", "readError": null, "developmentOnly": false, "sharedIcons": "", "sharedRecipeOverrides": "", "syncSharedContent": false },
          "unwritablePaths": { "count": 2, "examples": ["C:\\x\\Tools"] },
          "intuneWinAppUtil": { "present": false, "path": "x" }
        }"#).unwrap();
        std::fs::write(root.join("result.fake.json"), r#"{
          "schemaVersion": 1, "succeeded": true, "developmentOnly": true,
          "steps": [
            { "step": "Prerequisites", "result": "Done", "level": "OK", "detail": "" },
            { "step": "Preferences", "result": "Done", "level": "OK", "detail": "" },
            { "step": "AppRegistration", "result": "Skipped", "level": "Skip", "detail": "development-only instance" },
            { "step": "Verify", "result": "Problems found", "level": "Warn", "detail": "" }
          ],
          "messages": [ { "step": "Verify", "level": "Warn", "message": "225 recipe icon(s) missing" } ]
        }"#).unwrap();
        let trace = harness::ps_quote(&root.join("setup-trace.txt").to_string_lossy());
        std::fs::write(root.join("Install-Yardstick.ps1"), format!(r#"
param([switch]$Status, [string]$ResultPath, [switch]$DevelopmentOnly, [switch]$NonInteractive,
      [string]$SharedIcons, [string]$SharedRecipeOverrides, [string[]]$InstallOptionalModule, [switch]$SetExecutionPolicy)
if ($Status) {{ Copy-Item (Join-Path $PSScriptRoot 'status.fake.json') $ResultPath; exit 0 }}
Add-Content -LiteralPath {trace} -Value "dev=$DevelopmentOnly ni=$NonInteractive modules=$($InstallOptionalModule -join '+') policy=$SetExecutionPolicy icons=[$SharedIcons]"
New-Item -ItemType Directory -Force (Join-Path $PSScriptRoot 'Local') | Out-Null
Set-Content (Join-Path $PSScriptRoot 'Local\preferences.yaml') 'developmentOnly: true'
Copy-Item (Join-Path $PSScriptRoot 'result.fake.json') $ResultPath
"#)).unwrap();
        app.reload_workspace();
        assert_eq!(app.ws.as_ref().unwrap().kind, ystudio_core::workspace::WorkspaceKind::Unconfigured);

        crate::views::setup::open(&mut app, crate::views::setup::Step::Workspace);
        render(&mut app, "setup-workspace", 1400, 900);
        app.setup.step = crate::views::setup::Step::Tools;
        render(&mut app, "setup-tools-checking", 1400, 900);
        use ystudio_core::agent::AgentBackend;
        use ystudio_core::prereqs::{Report, SignIn, Tool};
        app.tools.report = Some(Report {
            paths: vec![
                (Tool::PowerShell, Some(r"C:\Program Files\PowerShell\7\pwsh.exe".into())),
                (Tool::Git, None),
                (Tool::Gh, Some(r"C:\Program Files\GitHub CLI\gh.exe".into())),
                (Tool::Agent(AgentBackend::CopilotCli), Some(r"C:\Users\me\AppData\Local\GitHubCopilotCLI\copilot.exe".into())),
                (Tool::Agent(AgentBackend::ClaudeCode), None),
            ],
            sign_in: vec![
                (Tool::Gh, SignIn::SignedOut("You are not logged into any GitHub hosts.".into())),
                (Tool::Agent(AgentBackend::CopilotCli), SignIn::SignedIn { account: Some("octocat".into()) }),
            ],
            git_checked_push: false,
            winget: Some("winget.exe".into()),
        });
        render(&mut app, "setup-tools", 1400, 900);
        app.settings.setup_done = true;
        app.view = crate::app::View::Home;
        render(&mut app, "home-tools-banner", 1400, 900);
        app.view = crate::app::View::Setup;
        app.tools.report.as_mut().unwrap().paths[1].1 = Some(r"C:\Program Files\Git\cmd\git.exe".into());

        // Entering the Yardstick step reads the status in the background.
        app.setup.step = crate::views::setup::Step::Yardstick;
        render(&mut app, "setup-checking", 1400, 900);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.setup.status_for_tests().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.poll_for_tests();
        }
        assert!(app.setup.status_for_tests().is_some(), "{:?}", app.jobs.last().map(|j| j.proc.text()));
        // Pre-filled: the missing recipe module, not the unit-test one; fix the policy.
        assert_eq!(app.setup.answers_for_tests(), (vec!["Selenium".to_string()], true));
        render(&mut app, "setup-yardstick", 1400, 1000);

        crate::views::setup::run_setup(&mut app);
        while app.setup.result_for_tests().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.poll_for_tests();
        }
        let trace = std::fs::read_to_string(root.join("setup-trace.txt")).unwrap();
        assert_eq!(trace.trim(), "dev=True ni=True modules=Selenium policy=True icons=[]");
        assert!(matches!(app.setup.result_for_tests(), Some(Ok(r)) if r.succeeded));
        assert_eq!(app.ws.as_ref().unwrap().kind, ystudio_core::workspace::WorkspaceKind::Development);
        render(&mut app, "setup-finished", 1400, 1000);
        app.setup.step = crate::views::setup::Step::Done;
        render(&mut app, "setup-done", 1400, 900);
    }
    #[test]
    fn the_test_tab_uses_the_coordinator_and_asks_for_consent_up_front() {
        let (_dir, mut app) = fake_app();
        // Safe checks need no approval: the coordinator starts on them at once.
        check_recipe(&mut app, "user", false);
        assert!(testing(&app, "user") && app.workflow.request.is_none());
        assert!(app.jobs.iter().any(|j| matches!(&j.kind, JobKind::WorkflowHarness { recipe_id, .. } if recipe_id == "user")));
        stop(&mut app, true);
        // All checks: one consent dialog, which raises the UAC prompt when started.
        app.workflow.options.live = false;
        check_recipe(&mut app, "app", true);
        assert!(matches!(&app.workflow.request, Some(Request::BatchTests(t)) if t.len() == 1 && t[0].id == "app"));
        assert!(app.workflow.options.live, "Run all checks always includes the live test");
        assert_eq!(app.workflow.contexts, Contexts { system: 1, ..Contexts::default() }, "a system-context recipe gets the elevated session");
        render(&mut app, "testbench-consent", 1200, 800);
    }

    #[test]
    fn an_agent_that_renames_its_recipe_moves_the_working_list_with_it() {
        let (dir, mut app) = fake_app();
        let ws = app.ws.clone().unwrap();
        let mut list = ystudio_core::intake::Batch::from_items("working", vec![ystudio_core::intake::BatchItem {
            app: "App".into(), existing_recipe: "app".into(), recipes: vec!["app".into()], ..Default::default()
        }]);
        list.id = dir.path().join("working-list").to_string_lossy().into_owned();
        let batch_id = list.id.clone();
        app.batch.batch = Some(list);
        crate::views::chat::say(&mut app, "app", ystudio_core::chat::Role::User, "Fix it", ystudio_core::chat::Detail::None);
        let before = Snapshot::take(&ws);
        let spec = ystudio_core::process::ProcessSpec::new("agent", "agent", &ws.root);
        let (proc, feed) = ystudio_core::process::RunningProcess::remote(spec, "test", None, Box::new(|| {}));
        app.add_job(proc, JobKind::Agent { before, batch_item: Some((batch_id, 0)), verification: None });
        // The agent renames app to app-suite.
        let dev = &ws.layout.development_recipes;
        let text = std::fs::read_to_string(dev.join("app.yaml")).unwrap().replace("id: app", "id: app-suite");
        std::fs::write(dev.join("app-suite.yaml"), text).unwrap();
        std::fs::remove_file(dev.join("app.yaml")).unwrap();
        feed.exited(Some(0));
        render(&mut app, "agent-rename", 600, 400);
        let item = &app.batch.batch.as_ref().unwrap().items[0];
        assert_eq!((item.existing_recipe.as_str(), item.recipes.as_slice()), ("app-suite", ["app-suite".to_string()].as_slice()));
        assert!(app.chat.threads.iter().any(|t| t.key == "app-suite") && !app.chat.threads.iter().any(|t| t.key == "app"), "the conversation follows");
        assert!(app.status.text.contains("It renamed app to app-suite."), "{}", app.status.text);
    }
}
