//! The agent chat: a panel docked on the right of every page, one conversation
//! per recipe. Every agent edit to a recipe is a turn in its conversation, whether
//! the user typed it, chose Fix/Review/Update, or Recipe Builder's test-and-repair
//! loop asked for it. Turns run hands-off: edits apply, checks follow, and a
//! conversation stops for the user only when the agent asks, a live test needs
//! consent, or repairs give up.
//!
//! The conversations themselves (threads, sessions, outcomes, saving) live in
//! `ystudio_core::chat`; this module ties them to the Studio's jobs and draws them.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use eframe::egui::{self, RichText, Ui, vec2};
use ystudio_core::agent::{AgentTask, Change};
use ystudio_core::chat::{self, Check, Detail, Outcome, Role, Status, Store, Thread};
use ystudio_core::process::{ProcessSpec, Stream};

use crate::app::{Step, StepState, StudioApp, View};
use crate::theme::{self, FluentText as _};

/// Wider windows dock the panel beside the page; narrower ones float it over the
/// page, so Recipe Builder's list and table keep their room.
pub const DOCK_MIN_WIDTH: f32 = 1400.0;
const PANEL_WIDTH: f32 = 400.0;
/// Messages drawn before "Show earlier messages".
const SHOWN_MESSAGES: usize = 60;
const COMPOSER_ID: &str = "chat-composer";

/// A message waiting for a free agent.
#[derive(Debug, Clone)]
pub struct QueuedTurn {
    pub key: String,
    pub task: AgentTask,
    /// Test and repair after the turn (an explicit Fix/Update task).
    pub tests: bool,
}

#[derive(Default)]
pub struct ChatState {
    pub open: bool,
    /// The open workspace's conversations, most recently updated first.
    pub threads: Vec<Thread>,
    /// The workspace `threads` were loaded for.
    loaded: Option<PathBuf>,
    /// The conversation shown. It may not exist yet: one is saved only once
    /// something is said in it.
    pub selected: Option<String>,
    /// The open recipe the panel last followed.
    followed: Option<String>,
    /// Agent jobs and the conversation each is a turn of.
    jobs: HashMap<u64, String>,
    pub queue: VecDeque<QueuedTurn>,
    /// Show each turn's thinking and tool calls in full.
    pub narration: bool,
    /// How many older messages the user asked to see.
    earlier: usize,
    focus_composer: bool,
    /// Bring the selected tab into view on the next frame.
    scroll_to_tab: bool,
    /// Tabs the user closed, with how their conversation stood then. A closed
    /// tab stays hidden until something new happens in it.
    closed: HashMap<String, ClosedAt>,
    /// Stepping through the conversation's own earlier messages with Up/Down.
    recall: Option<Recall>,
    /// The names of the files attached to the message being sent, for the
    /// transcript line `send` adds.
    sent_files: Option<Vec<String>>,
}

/// Where Up/Down has got to in a conversation's earlier messages.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Recall {
    key: String,
    /// 0 is the newest message.
    index: usize,
    /// What was in the box before the first Up, for Down to bring back.
    draft: String,
    /// What Up/Down put in the box; once the user edits it, the recall ends.
    shown: String,
}

/// Who asked for a turn, for the line the transcript shows above it. The
/// user's own messages are recorded when they send them.
pub enum Said {
    Nothing,
    Studio(String),
}

/// How a conversation stood when its tab was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClosedAt {
    updated: u64,
    messages: usize,
    active: bool,
}

impl ClosedAt {
    fn of(t: &Thread, status: Status) -> Self {
        ClosedAt { updated: t.updated, messages: t.messages.len(), active: status.is_active() }
    }

    /// Nothing new has happened since: no message, and the agent has not
    /// started working on it.
    fn still(&self, t: &Thread, status: Status) -> bool {
        t.updated <= self.updated && t.messages.len() == self.messages && (self.active || !status.is_active())
    }
}

/// What a finished turn did, for the caller deciding whether checks follow.
#[derive(Debug, Default)]
pub struct TurnEnd {
    /// Development recipe files the turn created or changed (lower-case ids).
    pub changed: Vec<String>,
}

impl TurnEnd {
    pub fn changed_recipe(&self, id: &str) -> bool {
        self.changed.iter().any(|c| c.eq_ignore_ascii_case(id))
    }
}

// ---------------------------------------------------------------- state

/// Loads the open workspace's conversations when the workspace changes.
fn sync(app: &mut StudioApp) {
    let root = app.ws.as_ref().map(|w| w.root.clone());
    if app.chat.loaded.as_ref().map(|p| ystudio_core::normalize_path(p)) == root.as_ref().map(|p| ystudio_core::normalize_path(p)) {
        return;
    }
    app.chat.threads = root.as_ref().map(|r| Store::for_workspace(r).load_all()).unwrap_or_default();
    app.chat.loaded = root;
    app.chat.selected = None;
    app.chat.followed = None;
    app.chat.queue.clear();
}

fn store(app: &StudioApp) -> Option<Store> {
    app.ws.as_ref().map(|w| Store::for_workspace(&w.root))
}

fn index(app: &StudioApp, key: &str) -> Option<usize> {
    app.chat.threads.iter().position(|t| t.key == key)
}

/// The conversation for `recipe` (or the selected unattached one), created if needed.
fn ensure(app: &mut StudioApp, key: &str, recipe: Option<&str>) -> usize {
    if let Some(i) = index(app, key) {
        return i;
    }
    let t = match recipe {
        Some(id) => Thread::for_recipe(id),
        None => {
            let mut t = Thread::unattached("New recipe");
            t.key = key.to_string();
            t
        }
    };
    app.chat.threads.insert(0, t);
    0
}

fn save(app: &mut StudioApp, i: usize) {
    let Some(store) = store(app) else { return };
    if let Err(e) = store.save(&app.chat.threads[i]) {
        app.error(format!("Could not save the conversation: {e:#}"));
    }
}

/// Adds a message to `key`'s conversation and saves it.
pub fn say(app: &mut StudioApp, recipe: &str, role: Role, text: impl Into<String>, detail: Detail) {
    let key = chat::key_for(recipe);
    let i = ensure(app, &key, Some(recipe));
    app.chat.threads[i].say(role, text, detail);
    save(app, i);
}

fn set_status(app: &mut StudioApp, key: &str, status: Status) {
    if let Some(i) = index(app, key) {
        app.chat.threads[i].status = status;
        save(app, i);
    }
}

/// What a conversation's dot shows now: a running or queued turn, or checks in
/// progress, outrank what was saved.
pub fn status_of(app: &StudioApp, t: &Thread) -> Status {
    let running = app.chat.jobs.iter().any(|(j, k)| *k == t.key && app.job(*j).is_some_and(|job| job.proc.is_running()));
    if running {
        return Status::Working;
    }
    if app.chat.queue.iter().any(|q| q.key == t.key) {
        return Status::Queued;
    }
    if t.recipe.as_deref().is_some_and(|id| crate::workflow::testing(app, id)) {
        return Status::Working;
    }
    // A test step run from the Test tab, or a tenant run, for this recipe.
    let tested = app.jobs.iter().any(|j| j.proc.is_running() && recipe_of(&j.kind).is_some_and(|id| chat::key_for(&id) == t.key));
    if tested {
        return Status::Working;
    }
    t.status
}

/// How long an idle conversation keeps its tab after its last message.
const TAB_IDLE_SECS: u64 = 8 * 3600;

/// The conversations with a tab, oldest first so tabs keep their places:
/// every one with a dot, and idle ones from the last few hours.
pub fn tabs(app: &StudioApp) -> Vec<(String, String, Status)> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut v: Vec<(&Thread, Status)> = app.chat.threads.iter()
        .map(|t| (t, status_of(app, t)))
        .filter(|(t, s)| {
            let selected = app.chat.selected.as_deref() == Some(t.key.as_str());
            let closed = app.chat.closed.get(&t.key).is_some_and(|at| at.still(t, *s));
            selected || (!closed && (*s != Status::Idle || (!t.messages.is_empty() && now.saturating_sub(t.updated) < TAB_IDLE_SECS)))
        })
        .collect();
    v.sort_by(|a, b| a.0.created.cmp(&b.0.created).then(a.0.key.cmp(&b.0.key)));
    v.into_iter().map(|(t, s)| (t.key.clone(), t.title.clone(), s)).collect()
}

/// Keeps a finished job in the conversation it belongs to: an agent turn's own,
/// or the conversation of the recipe a harness or tenant run tested.
pub fn record_job(app: &mut StudioApp, job: u64) {
    let Some(j) = app.job(job) else { return };
    let (key, recipe) = match app.chat.jobs.get(&job) {
        Some(k) => (k.clone(), None),
        None => match recipe_of(&j.kind) {
            Some(id) => (chat::key_for(&id), Some(id)),
            None => return,
        },
    };
    let detail = Detail::job(&j.proc.spec.label, crate::app::job_status(&j.proc), j.proc.elapsed().as_secs(), j.proc.lines.iter().map(|l| l.text.as_str()));
    let i = match recipe {
        Some(id) => ensure(app, &key, Some(&id)),
        None => match index(app, &key) {
            Some(i) => i,
            None => return,
        },
    };
    app.chat.threads[i].say(Role::Studio, "", detail);
    save(app, i);
}

/// The recipe a job tested, for jobs that are not a conversation's turn.
fn recipe_of(kind: &crate::app::JobKind) -> Option<String> {
    use crate::app::JobKind;
    match kind {
        JobKind::Harness { recipe_id, .. } | JobKind::WorkflowHarness { recipe_id, .. } | JobKind::TenantRun { recipe_id, .. } | JobKind::TenantRemove { recipe_id, .. } => Some(recipe_id.clone()),
        _ => None,
    }
}

/// The running turn of `key`, if any.
fn running_job(app: &StudioApp, key: &str) -> Option<u64> {
    app.chat.jobs.iter().filter(|(_, k)| *k == key).map(|(j, _)| *j).filter(|j| app.job(*j).is_some_and(|job| job.proc.is_running())).max()
}

/// The conversations that have a dot, in the order they are listed: needs
/// input first, then failed, working, queued, complete; newest first within each.
pub fn dots(app: &StudioApp) -> Vec<(String, String, Status)> {
    let mut v: Vec<(String, String, Status, u64)> = app.chat.threads.iter()
        .map(|t| (t.key.clone(), t.title.clone(), status_of(app, t), t.updated))
        .filter(|(k, _, s, _)| *s != Status::Idle || app.chat.selected.as_deref() == Some(k.as_str()))
        .collect();
    v.sort_by(|a, b| a.2.cmp(&b.2).then(b.3.cmp(&a.3)));
    v.into_iter().map(|(k, t, s, _)| (k, t, s)).collect()
}

/// Opens the panel on `recipe`'s conversation.
pub fn open_for(app: &mut StudioApp, recipe: &str) {
    app.chat.open = true;
    app.chat.selected = Some(chat::key_for(recipe));
    app.chat.followed = Some(chat::key_for(recipe));
    app.chat.earlier = 0;
    app.chat.focus_composer = true;
}

/// Opens `recipe`'s conversation with failure evidence attached, ready to send as a Fix.
pub fn attach_evidence(app: &mut StudioApp, recipe: &str, evidence: String) {
    app.agent.prepare_fix(recipe, evidence);
    open_for(app, recipe);
}

/// A recipe was renamed: its conversation follows.
pub fn rename(app: &mut StudioApp, old: &str, new: &str) {
    let old_key = chat::key_for(old);
    let new_key = chat::key_for(new);
    // The new id already has a conversation: the old one's messages join it.
    if old_key != new_key
        && let (Some(i), Some(_)) = (index(app, &old_key), index(app, &new_key))
    {
        let moved = app.chat.threads.remove(i).messages;
        let j = index(app, &new_key).unwrap();
        let t = &mut app.chat.threads[j];
        t.messages.extend(moved);
        t.messages.sort_by_key(|m| m.at);
        if let Some(store) = store(app) {
            let _ = store.remove(&old_key);
        }
        save(app, j);
    } else if let Some(i) = index(app, &old_key) {
        app.chat.threads[i].attach(new);
        if let Some(store) = store(app) {
            let _ = store.remove(&old_key);
        }
        save(app, i);
    }
    for key in app.chat.jobs.values_mut().chain(app.chat.queue.iter_mut().map(|q| &mut q.key)).chain(app.chat.selected.iter_mut()) {
        if *key == old_key {
            *key = new_key.clone();
        }
    }
}

// ---------------------------------------------------------------- turns

/// Records who asked for a turn, plans it in the recipe's conversation (a new
/// session or the next message in the saved one) and builds the agent command.
/// Returns the command and the conversation's key; [`bind`] the started job to it.
pub fn prepare_turn(app: &mut StudioApp, task: &AgentTask, said: Said, options: ystudio_core::agent::AgentOptions) -> anyhow::Result<(ProcessSpec, String)> {
    sync(app);
    let Some(ws) = app.ws.clone() else { anyhow::bail!("Open a development workspace before starting the agent.") };
    let recipe = task.recipe_id();
    let key = match &recipe {
        Some(id) => chat::key_for(id),
        None => app.chat.selected.clone().filter(|k| k.starts_with("new-")).unwrap_or_else(|| Thread::unattached("").key),
    };
    let i = ensure(app, &key, recipe.as_deref());
    if let Said::Studio(text) = said {
        app.chat.threads[i].say(Role::Studio, text, Detail::None);
    }
    let backend = app.settings.agent_backend;
    let plan = app.chat.threads[i].plan_turn(&ws, &app.settings.production_paths, backend, task, options);
    save(app, i);
    let spec = chat::turn_command(&ws, backend, &app.settings.agent_model, task, options, &plan)?;
    Ok((spec, key))
}

/// Ties a started agent job to its conversation (or records that it did not start).
pub fn bind(app: &mut StudioApp, key: &str, job: Option<u64>) {
    match job {
        Some(j) => {
            app.chat.jobs.insert(j, key.to_string());
            set_status(app, key, Status::Working);
        }
        None => {
            if let Some(i) = index(app, key) {
                app.chat.threads[i].say(Role::Studio, "The agent could not be started; see the status bar.", Detail::Error);
                app.chat.threads[i].status = Status::Failed;
                save(app, i);
            }
        }
    }
}

/// A turn's job ended: its reply, edits and question go into the conversation,
/// and the conversation's status follows from how it ended.
pub fn turn_finished(app: &mut StudioApp, job: u64, changes: &[Change], ok: bool, cancelled: bool) -> TurnEnd {
    let mut end = TurnEnd::default();
    let Some(ws) = app.ws.clone() else { return end };
    for c in changes.iter().filter(|c| !matches!(c, Change::Removed(_))) {
        let p = c.path();
        let in_dev = p.parent().is_some_and(|d| ystudio_core::same_path(d, &ws.layout.development_recipes));
        if in_dev
            && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("yaml"))
            && let Some(stem) = p.file_stem()
        {
            end.changed.push(stem.to_string_lossy().to_lowercase());
        }
    }
    let Some(key) = app.chat.jobs.get(&job).cloned() else { return end };
    let Some(j) = app.job(job) else { return end };
    let lines = j.proc.lines.clone();
    let report = j.proc.report_text();
    let Some(i) = index(app, &key) else { return end };
    let outcome = chat::outcome(&lines, ok, cancelled);
    let t = &mut app.chat.threads[i];
    t.turn_started(&lines);
    if !outcome.reply.trim().is_empty() {
        t.say(Role::Agent, outcome.reply.clone(), Detail::None);
    }
    if !changes.is_empty() {
        let files = changes.iter().map(|c| {
            let rel = c.path().strip_prefix(&ws.root).unwrap_or(c.path()).display().to_string();
            match c { Change::Added(_) => format!("+ {rel}"), Change::Modified(_) => rel, Change::Removed(_) => format!("- {rel}") }
        }).collect();
        t.say(Role::Studio, "", Detail::Edits { files });
    }
    if let Some(q) = &outcome.question {
        t.say(Role::Agent, q.clone(), Detail::Question);
    } else if ystudio_core::agent::needs_approval(&report) {
        t.say(Role::Studio, crate::workflow::NEEDS_APPROVAL_NOTE, Detail::Question);
    } else if let Some(why) = ystudio_core::agent::blocked_reason(&report) {
        t.say(Role::Studio, format!("Blocked: {why}"), Detail::Error);
    } else if cancelled {
        t.say(Role::Studio, "Stopped.", Detail::None);
    } else if outcome.lost_session {
        t.lose_session();
        t.say(Role::Studio, "The agent no longer had this conversation's session. Send the message again: it starts a new session with a recap.", Detail::Error);
    } else if !ok {
        t.say(Role::Studio, "The agent exited with an error; its log is in the console.", Detail::Error);
    }
    t.status = outcome.status;
    // A new recipe's conversation joins the recipe the agent wrote.
    if t.recipe.is_none()
        && let Some(id) = ystudio_core::agent::reported_recipes(&report).into_iter().next()
        && !app.chat.threads.iter().any(|o| o.key == chat::key_for(&id))
    {
        let old = app.chat.threads[i].key.clone();
        app.chat.threads[i].attach(&id);
        if let Some(store) = store(app) {
            let _ = store.remove(&old);
        }
        let new = app.chat.threads[i].key.clone();
        if app.chat.selected.as_deref() == Some(old.as_str()) {
            app.chat.selected = Some(new.clone());
        }
        app.chat.jobs.insert(job, new);
    }
    save(app, i);
    end
}

/// The round of checks a recipe just went through, from the Test bench's step states.
fn checks_snapshot(app: &StudioApp, recipe: &str) -> Vec<Check> {
    Step::ALL.iter().filter_map(|step| {
        let state = app.bench.steps.get(&(recipe.to_string(), *step))?;
        let outcome = match state {
            StepState::Pass => Outcome::Pass,
            StepState::Warn => Outcome::Warn,
            StepState::Fail => Outcome::Fail,
            StepState::Running => Outcome::Running,
        };
        Some(Check { name: step.title().to_string(), outcome })
    }).collect()
}

/// A failed round goes to a repair agent: the conversation shows the checks and why.
pub fn repair_starting(app: &mut StudioApp, recipe: &str, attempt: u32, attempts: u32) -> String {
    let checks = checks_snapshot(app, recipe);
    if !checks.is_empty() && app.chat.threads.iter().any(|t| t.key == chat::key_for(recipe)) {
        say(app, recipe, Role::Studio, "", Detail::Checks { checks });
    }
    format!("A check failed, so the Studio asked the agent to fix it (test attempt {attempt} of {attempts}).")
}

/// The test-and-repair loop is done with `recipe`. A pass that skipped the live
/// test the user wants asks for consent to run it; otherwise the conversation is
/// complete or failed.
pub fn checks_done(app: &mut StudioApp, recipe: &str, passed: bool, live_ran: bool, note: &str) {
    if !app.chat.threads.iter().any(|t| t.key == chat::key_for(recipe)) {
        return;
    }
    let checks = checks_snapshot(app, recipe);
    if !checks.is_empty() {
        say(app, recipe, Role::Studio, "", Detail::Checks { checks });
    }
    let status = if !passed {
        say(app, recipe, Role::Studio, note, Detail::Error);
        Status::Failed
    } else if !live_ran && app.workflow.options.live {
        say(app, recipe, Role::Studio, "Safe checks passed. A live install test needs your consent.", Detail::Consent);
        Status::NeedsInput
    } else {
        say(app, recipe, Role::Studio, if live_ran { "Every check passed, including the live install test." } else { "Every check passed." }, Detail::None);
        Status::Complete
    };
    set_status(app, &chat::key_for(recipe), status);
}

/// Whether a turn of `key` can start now: a slot is free (conversations,
/// Recipe Builder and repairs share *Agents at once*), nothing that must run
/// alone is running, no consent dialog is open, and the conversation has no
/// turn running already.
fn can_start(app: &StudioApp, key: &str) -> bool {
    !crate::workflow::exclusive_busy(app)
        && app.workflow.request.is_none()
        && crate::workflow::agents_running(app) < crate::workflow::parallel_agents(app)
        && running_job(app, key).is_none()
}

/// Starts waiting turns as agents come free, in the order they were sent, and
/// lets Recipe Builder's waiting apps have the slots a conversation freed.
/// Called every frame.
pub fn poll(app: &mut StudioApp) {
    sync(app);
    follow_open_recipe(app);
    while let Some(pos) = app.chat.queue.iter().position(|q| can_start(app, &q.key)) {
        let q = app.chat.queue.remove(pos).unwrap();
        start_now(app, q);
    }
    let parallel = crate::workflow::parallel_agents(app);
    if parallel > 1 && !app.batch.queue.is_empty() && crate::workflow::agents_running(app) < parallel {
        super::batch::start_next(app);
    }
}

/// With the panel open, opening another recipe shows its conversation.
fn follow_open_recipe(app: &mut StudioApp) {
    let open = app.recipe.as_ref().map(|r| chat::key_for(&r.id));
    if open.is_some() && open != app.chat.followed {
        app.chat.followed = open.clone();
        app.chat.selected = open;
        app.chat.earlier = 0;
    }
}

fn start_now(app: &mut StudioApp, q: QueuedTurn) {
    let explicit_tests = q.tests && crate::workflow::task_id(&q.task).is_some();
    if explicit_tests {
        if app.workflow.options.live {
            // Live tests need the consent dialog first; it starts the agent.
            crate::workflow::request(app, crate::workflow::Request::Agent(q.task));
        } else {
            let options = app.workflow.options.clone();
            super::agent::AgentState::start(app, q.task, Some(options));
        }
        return;
    }
    // A message: safe checks follow only if the recipe changed; the live test
    // then waits for consent in the conversation.
    let verification = q.task.recipe_id().filter(|_| q.task.writes()).map(|recipe_id| {
        let mut options = app.workflow.options.clone();
        options.live = false;
        crate::workflow::Verification { recipe_id, options, only_if_changed: true }
    });
    super::agent::AgentState::start_with(app, q.task, verification, false);
}

/// Sends what the user wrote (or chose) as the next turn of the selected conversation.
fn send(app: &mut StudioApp, key: &str, recipe: Option<String>, task: AgentTask, shown: String, tests: bool) {
    let i = ensure(app, key, recipe.as_deref());
    app.chat.threads[i].say(Role::User, shown, Detail::None);
    if !app.agent.draft.evidence.trim().is_empty() && matches!(task, AgentTask::Fix { .. }) {
        let lines = app.agent.draft.evidence.lines().count();
        app.chat.threads[i].say(Role::Studio, format!("Attached evidence ({lines} lines)."), Detail::Evidence { label: "Evidence".into() });
    }
    if let Some(files) = std::mem::take(&mut app.chat.sent_files) {
        app.chat.threads[i].say(Role::Studio, format!("Attached {}.", files.join(", ")), Detail::None);
    }
    save(app, i);
    app.agent.draft.clear_prompt();
    app.chat.recall = None;
    let q = QueuedTurn { key: key.to_string(), task, tests };
    if can_start(app, key) {
        start_now(app, q);
    } else {
        app.chat.queue.push_back(q);
    }
    app.chat.earlier = 0;
}

/// The live test a conversation asked consent for: the consent dialog lists it.
fn run_live_test(app: &mut StudioApp, recipe: &str) {
    app.workflow.options.live = true;
    let target = crate::workflow::Target { id: recipe.to_string(), items: Vec::new() };
    crate::workflow::request(app, crate::workflow::Request::BatchTests(vec![target]));
}

/// The consent dialog for a conversation's turn was dismissed.
pub fn not_sent(app: &mut StudioApp, recipe: &str) {
    if app.chat.threads.iter().any(|t| t.key == chat::key_for(recipe)) {
        say(app, recipe, Role::Studio, "Not sent: the live-test consent dialog was closed.", Detail::None);
        set_status(app, &chat::key_for(recipe), Status::Idle);
    }
}

fn stop(app: &mut StudioApp, key: &str) {
    app.chat.queue.retain(|q| q.key != key);
    if let Some(j) = running_job(app, key)
        && let Some(job) = app.job_mut(j)
    {
        job.proc.cancel();
    }
}

fn clear(app: &mut StudioApp, key: &str) {
    if let Some(i) = index(app, key) {
        app.chat.threads.remove(i);
    }
    if let Some(store) = store(app)
        && let Err(e) = store.remove(key)
    {
        app.error(format!("Could not delete the conversation: {e:#}"));
    }
}

// ---------------------------------------------------------------- drawing

/// Ctrl+Alt+I shows or hides the panel, as in VS Code.
pub fn shortcut(app: &mut StudioApp, ctx: &egui::Context) {
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, egui::Key::I)) {
        app.chat.open = !app.chat.open;
        app.chat.focus_composer = app.chat.open;
    }
}

/// With the panel closed, the status bar shows the conversations' dots, so
/// work going on elsewhere stays in sight. A dot opens its conversation.
pub fn status_dots(app: &mut StudioApp, ui: &mut Ui) {
    if app.chat.open {
        return;
    }
    const SHOWN: usize = 6;
    let dots: Vec<_> = dots(app).into_iter().filter(|(_, _, s)| *s != Status::Idle).collect();
    if dots.is_empty() {
        return;
    }
    let mut pick = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (key, title, status) in dots.iter().take(SHOWN) {
            if theme::status_dot(ui, *status, false, title).clicked() {
                pick = Some(key.clone());
            }
        }
        if dots.len() > SHOWN {
            let rest = dots[SHOWN..].iter().map(|(_, t, s)| format!("{t} · {}", s.label())).collect::<Vec<_>>().join("\n");
            if ui.add(egui::Button::new(RichText::new(format!("+{}", dots.len() - SHOWN)).small()).frame_when_inactive(false))
                .on_hover_text(rest).clicked()
            {
                app.chat.open = true;
            }
        }
    });
    if let Some(key) = pick {
        app.chat.open = true;
        app.chat.selected = Some(key);
        app.chat.earlier = 0;
        app.chat.focus_composer = true;
    }
}

/// The status-bar button that shows and hides the panel.
pub fn toggle(app: &mut StudioApp, ui: &mut Ui) {
    let resp = ui.selectable_label(app.chat.open, format!("{}  Chat", theme::icon::CHAT))
        .on_hover_text("Show or hide the agent chat (Ctrl+Alt+I)");
    if resp.clicked() {
        app.chat.open = !app.chat.open;
        app.chat.focus_composer = app.chat.open;
    }
}

/// Draws the panel into `layout`'s remaining space: docked beside the page on
/// wide windows, floating over it on narrow ones.
pub fn panel(app: &mut StudioApp, ui: &mut Ui) {
    if !app.chat.open {
        return;
    }
    let p = theme::palette();
    if ui.ctx().content_rect().width() >= DOCK_MIN_WIDTH {
        egui::Panel::right("chat")
            .resizable(true)
            .default_size(PANEL_WIDTH)
            .size_range(340.0..=640.0)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p.base).inner_margin(egui::Margin { left: 8, right: 12, top: 8, bottom: 8 }))
            .show(ui, |ui| body(app, ui));
    } else {
        // The whole content area, whatever the page above has used of it.
        let area = ui.max_rect();
        let width = PANEL_WIDTH.min(area.width());
        let rect = egui::Rect::from_min_max(egui::pos2(area.right() - width, area.top()), area.max);
        let inner = (rect.size() - vec2(20.0, 20.0)).max(vec2(0.0, 0.0));
        egui::Area::new(egui::Id::unique("chat-overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.base)
                    .stroke(egui::Stroke::new(1.0, p.overlay_stroke))
                    .corner_radius(egui::CornerRadius { nw: 8, sw: 8, ..Default::default() })
                    .shadow(ui.visuals().window_shadow)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_size(inner);
                        ui.set_max_size(inner);
                        body(app, ui);
                    });
            });
    }
}

fn body(app: &mut StudioApp, ui: &mut Ui) {
    header(app, ui);
    if app.ws.is_none() {
        empty_note(ui, "Open a development workspace to work with the agent.");
        return;
    }
    let Some(key) = app.chat.selected.clone() else {
        empty_note(ui, "Open a recipe, or start a new one with +. Each recipe has its own conversation with the agent.");
        return;
    };
    egui::Panel::bottom("chat-composer-panel")
        .resizable(false)
        .show_separator_line(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 0 }))
        .show(ui, |ui| composer(app, ui, &key));
    egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| transcript(app, ui, &key));
}

fn empty_note(ui: &mut Ui, text: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(280.0);
        ui.label(RichText::new(text).weak());
    });
}

/// A 28 px icon button that shows its frame only when hovered, like a title-bar button.
fn icon_button(glyph: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(glyph.to_string()).family(theme::icon_family()).size(14.0))
        .frame_when_inactive(false)
        .min_size(vec2(28.0, 28.0))
}

/// One row: the conversations' dots (or the panel's name when there are none)
/// and the panel's actions; under it, the selected conversation's recipe.
/// Closes a tab: the conversation is kept, and its tab comes back when
/// something new happens in it. Closing the selected tab selects a neighbour.
fn close_tab(app: &mut StudioApp, key: &str) {
    let shown = tabs(app);
    if let Some(t) = app.chat.threads.iter().find(|t| t.key == key) {
        let at = ClosedAt::of(t, status_of(app, t));
        app.chat.closed.insert(key.to_string(), at);
    }
    if app.chat.selected.as_deref() == Some(key) {
        let at = shown.iter().position(|(k, _, _)| k == key).unwrap_or(0);
        let next = shown.get(at + 1).or_else(|| at.checked_sub(1).and_then(|i| shown.get(i))).map(|(k, _, _)| k.clone());
        app.chat.selected = next;
        app.chat.earlier = 0;
        app.chat.scroll_to_tab = true;
    }
}

fn header(app: &mut StudioApp, ui: &mut Ui) {
    // A conversation chosen any other way (a status dot, opening its recipe)
    // has its tab back.
    if let Some(k) = &app.chat.selected {
        app.chat.closed.remove(k);
    }
    let dots = tabs(app);
    let key = app.chat.selected.clone();
    let thread = key.as_ref().and_then(|k| app.chat.threads.iter().find(|t| &t.key == k));
    let has_thread = thread.is_some_and(|t| !t.messages.is_empty());
    let working = thread.is_some_and(|t| status_of(app, t).is_active());
    let recipe = thread.and_then(|t| t.recipe.clone()).or_else(|| key.clone().filter(|k| !k.starts_with("new-")));
    let mut pick = None;
    let mut close_tab_key = None;
    let mut new = false;
    let mut close = false;
    let mut action = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let actions_width = 3.0 * 30.0;
        if dots.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new("Chat").semibold());
        } else {
            // The wheel scrolls the tabs sideways, as tilting it does.
            ui.style_mut().always_scroll_the_only_direction = true;
            egui::ScrollArea::horizontal().id_salt("chat-dots").max_width((ui.available_width() - actions_width).max(40.0)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for (k, title, status) in &dots {
                        let selected = key.as_deref() == Some(k.as_str());
                        let tab = theme::status_tab(ui, *status, selected, title);
                        if selected && app.chat.scroll_to_tab {
                            tab.response.scroll_to_me(None);
                        }
                        if tab.close {
                            close_tab_key = Some(k.clone());
                        } else if tab.response.clicked() {
                            pick = Some(k.clone());
                        }
                    }
                    app.chat.scroll_to_tab = false;
                });
            });
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if ui.add(icon_button(theme::icon::CLOSE)).on_hover_text("Hide the chat (Ctrl+Alt+I)").clicked() {
                close = true;
            }
            if ui.add_enabled(app.writable(), icon_button(theme::icon::ADD)).on_hover_text("New conversation for a new recipe").clicked() {
                new = true;
            }
            egui::containers::menu::MenuButton::from_button(icon_button(theme::icon::MORE))
                .ui(ui, |ui| {
                    ui.checkbox(&mut app.chat.narration, "Show thinking and tool calls");
                    super::agent::history_menu(app, ui, recipe.as_deref().unwrap_or_default());
                    if ui.add_enabled(has_thread, egui::Button::new("Copy conversation")).clicked() {
                        action = Some("copy");
                        ui.close();
                    }
                    if ui.add_enabled(has_thread && !working, egui::Button::new("Clear conversation"))
                        .on_hover_text("Deletes this conversation. The next message starts a new agent session.").clicked()
                    {
                        action = Some("clear");
                        ui.close();
                    }
                })
                .0
                .on_hover_text("More");
        });
    });
    if let Some(k) = close_tab_key {
        close_tab(app, &k);
    }
    if let Some(k) = pick {
        app.chat.scroll_to_tab = true;
        app.chat.selected = Some(k);
        app.chat.earlier = 0;
        app.chat.focus_composer = true;
    }
    if new {
        let t = Thread::unattached("New recipe");
        app.chat.selected = Some(t.key.clone());
        app.chat.threads.insert(0, t);
        app.chat.focus_composer = true;
    }
    if close {
        app.chat.open = false;
    }
    if let Some(k) = &key {
        match action {
            Some("copy") => {
                if let Some(t) = app.chat.threads.iter().find(|t| &t.key == k) {
                    let text = transcript_text(t);
                    ui.ctx().copy_text(text);
                    app.notify("Copied the conversation.");
                }
            }
            Some("clear") => clear(app, k),
            _ => {}
        }
    }
    title(app, ui);
    ui.add_space(2.0);
    ui.separator();
}

/// The selected conversation's recipe, a link back to it.
fn title(app: &mut StudioApp, ui: &mut Ui) {
    let Some(key) = app.chat.selected.clone() else { return };
    let thread = app.chat.threads.iter().find(|t| t.key == key);
    let recipe = thread.and_then(|t| t.recipe.clone()).or_else(|| (!key.starts_with("new-")).then(|| key.clone()));
    let open_id = app.recipe.as_ref().map(|r| r.id.clone()).filter(|id| chat::key_for(id) == key);
    let shown = open_id.or(recipe.clone()).unwrap_or_else(|| "New recipe".into());
    ui.add_space(2.0);
    let clicked = ui.horizontal(|ui| {
        ui.add_space(4.0);
        let name = RichText::new(&shown).size(16.0).semibold();
        match &recipe {
            Some(_) => ui.add(egui::Label::new(name).sense(egui::Sense::click())).on_hover_text("Open this recipe").on_hover_cursor(egui::CursorIcon::PointingHand).clicked(),
            None => {
                ui.label(name);
                false
            }
        }
    }).inner;
    if clicked && let Some(id) = recipe
        && app.open_recipe_by_id(&id)
        && !matches!(app.view, View::Designer | View::Editor | View::TestBench | View::Icons)
    {
        app.view = View::Designer;
    }
}

/// The conversation as plain text, for the clipboard.
fn transcript_text(t: &Thread) -> String {
    t.messages.iter().map(|m| {
        let who = match m.role { Role::User => "You", Role::Agent => "Agent", Role::Studio => "Studio" };
        let body = match &m.detail {
            Detail::Edits { files } => format!("Edited {}", files.join(", ")),
            Detail::Checks { checks } => checks.iter().map(|c| format!("{} {:?}", c.name, c.outcome)).collect::<Vec<_>>().join(" · "),
            _ => m.text.clone(),
        };
        format!("{who}: {body}")
    }).collect::<Vec<_>>().join("\n\n")
}

fn transcript(app: &mut StudioApp, ui: &mut Ui, key: &str) {
    let i = index(app, key);
    let recipe = i.and_then(|i| app.chat.threads[i].recipe.clone()).or_else(|| (!key.starts_with("new-")).then(|| key.to_string()));
    let job = running_job(app, key);
    let testing = recipe.as_deref().is_some_and(|id| crate::workflow::testing(app, id));
    let queued = app.chat.queue.iter().any(|q| q.key == key);
    let mut actions: Vec<(&'static str, String)> = Vec::new();
    egui::ScrollArea::vertical().id_salt(("chat-transcript", key)).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(i) = i.filter(|i| !app.chat.threads[*i].messages.is_empty()) else {
            if job.is_none() && !queued {
                let text = match &recipe {
                    Some(id) => format!("Tell the agent what to change in {id}, or use Fix, Review or Update. Its edits are checked automatically."),
                    None => "Describe the app to package. The agent researches it and writes a new recipe.".to_string(),
                };
                empty_note(ui, &text);
            }
            if queued {
                waiting_row(ui);
            }
            if let Some(j) = job {
                working(app, ui, j);
            }
            return;
        };
        let total = app.chat.threads[i].messages.len();
        let shown = (SHOWN_MESSAGES + app.chat.earlier).min(total);
        if shown < total && ui.small_button(format!("Show earlier messages ({})", total - shown)).clicked() {
            app.chat.earlier += SHOWN_MESSAGES;
        }
        let messages: Vec<chat::Message> = app.chat.threads[i].messages[total - shown..].to_vec();
        let open = app.chat.threads[i].status == Status::NeedsInput && job.is_none();
        let last = messages.len().saturating_sub(1);
        for (n, m) in messages.iter().enumerate() {
            message(app, ui, m, open && n == last, &mut actions);
            ui.add_space(8.0);
        }
        if queued {
            waiting_row(ui);
        }
        if let Some(j) = job {
            working(app, ui, j);
        }
        if testing && job.is_none() && let Some(id) = &recipe {
            live_checks(app, ui, id);
        }
    });
    for (action, arg) in actions {
        match action {
            "live" => run_live_test(app, &arg),
            "open-file" => {
                let path = app.ws.as_ref().map(|w| w.root.join(&arg));
                if let Some(path) = path {
                    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let is_dev_recipe = app.ws.as_ref().is_some_and(|w| path.parent().is_some_and(|d| ystudio_core::same_path(d, &w.layout.development_recipes)));
                    if is_dev_recipe && app.open_recipe_by_id(&stem) {
                        app.view = View::Editor;
                    } else if path.is_file() {
                        super::open_external(&path);
                    }
                }
            }
            _ => {}
        }
    }
}

fn waiting_row(ui: &mut Ui) {
    ui.horizontal(|ui| {
        theme::paint_status_dot(ui, ui.cursor().min + vec2(6.0, 9.0), Status::Queued);
        ui.add_space(16.0);
        ui.label(RichText::new("Waiting for the agent to finish its other work.").small().weak());
    });
}

/// One message of the transcript. `open` marks the question or consent the
/// conversation is waiting on.
fn message(app: &mut StudioApp, ui: &mut Ui, m: &chat::Message, open: bool, actions: &mut Vec<(&'static str, String)>) {
    let p = theme::palette();
    match (&m.role, &m.detail) {
        (Role::User, _) => {
            egui::Frame::new().fill(p.control).stroke(egui::Stroke::new(1.0, p.card_stroke)).corner_radius(4).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(&m.text).wrap().selectable(true));
            });
        }
        (_, Detail::Question) | (_, Detail::Consent) => {
            let consent = m.detail == Detail::Consent;
            let color = if open { theme::amber() } else { theme::grey() };
            egui::Frame::new().fill(if open { theme::signal_bg(color) } else { p.card })
                .stroke(egui::Stroke::new(1.0, if open { color.gamma_multiply(0.6) } else { p.card_stroke }))
                .corner_radius(4).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let heading = if consent { "Live test" } else if m.role == Role::Agent { "The agent asks" } else { "Approval needed" };
                    ui.label(RichText::new(heading).small().semibold().color(color));
                    ui.add(egui::Label::new(&m.text).wrap().selectable(true));
                    if consent && open {
                        ui.add_space(4.0);
                        let recipe = app.chat.selected.clone().unwrap_or_default();
                        if theme::primary(ui, app.writable(), "Run the live test…").on_hover_text("Installs and uninstalls the app on this computer, after you confirm.").clicked() {
                            actions.push(("live", recipe));
                        }
                    } else if open {
                        ui.label(RichText::new("Answer below to carry on.").small().weak());
                    }
                });
        }
        (Role::Agent, _) => {
            crate::markdown::show(ui, &mut app.md_cache, crate::markdown::viewer().max_image_width(Some(320)), &m.text);
        }
        (_, Detail::Edits { files }) => {
            for f in files {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (glyph, path) = match f.split_once(' ') {
                        Some(("+", rest)) => (theme::icon::ADD, rest),
                        Some(("-", rest)) => (theme::icon::DELETE, rest),
                        _ => (theme::icon::EDIT, f.as_str()),
                    };
                    ui.label(RichText::new(glyph).family(theme::icon_family()).small().weak());
                    if glyph == theme::icon::DELETE {
                        ui.label(RichText::new(path).small().weak().strikethrough());
                    } else if ui.link(RichText::new(path).small()).on_hover_text("Open").clicked() {
                        actions.push(("open-file", path.to_string()));
                    }
                });
            }
        }
        (_, Detail::Checks { checks }) => check_chips(ui, checks),
        (_, Detail::Job { label, status, seconds, lines }) => job_row(ui, m.at, label, *status, *seconds, lines),
        (_, Detail::Error) => {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(theme::icon::ERROR).family(theme::icon_family()).small().color(theme::red()));
                ui.add(egui::Label::new(RichText::new(&m.text).small().color(theme::red())).wrap().selectable(true));
            });
        }
        _ => {
            ui.add(egui::Label::new(RichText::new(&m.text).small().weak()).wrap().selectable(true));
        }
    }
}

/// A console job kept in the conversation: one line (status dot, name, how long
/// it took, when) that opens to the end of its log.
fn job_row(ui: &mut Ui, at: u64, label: &str, status: Status, seconds: u64, lines: &[String]) {
    let p = theme::palette();
    let id = ui.make_persistent_id(("chat-job", at, label));
    let state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let open = state.is_open();
    let duration = ystudio_core::process::fmt_duration(std::time::Duration::from_secs(seconds));
    let header = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), egui::Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, 4, p.subtle_hover);
        }
        let chevron = if open { "\u{E70D}" } else { "\u{E76C}" };
        let small = egui::TextStyle::Small.resolve(ui.style());
        ui.painter().text(egui::pos2(rect.left() + 8.0, rect.center().y), egui::Align2::CENTER_CENTER, chevron, egui::FontId::new(9.0, theme::icon_family()), p.text_secondary);
        theme::paint_status_dot(ui, egui::pos2(rect.left() + 24.0, rect.center().y), status);
        let detail = ui.painter().layout_no_wrap(format!("{duration} · {}", ago(at)), small.clone(), p.text_secondary);
        let detail_x = rect.right() - 4.0 - detail.size().x;
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), small, ui.visuals().text_color());
        job.wrap = egui::text::TextWrapping::truncate_at_width((detail_x - 8.0 - (rect.left() + 34.0)).max(20.0));
        let name = ui.painter().layout_job(job);
        ui.painter().galley(egui::pos2(rect.left() + 34.0, rect.center().y - name.size().y / 2.0), name, ui.visuals().text_color());
        ui.painter().galley(egui::pos2(detail_x, rect.center().y - detail.size().y / 2.0), detail, p.text_secondary);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label}, {}, {duration}", status.label().to_lowercase())));
        resp.on_hover_text(if open { "Hide the log" } else { "Show the log" })
    }).inner;
    let mut state = state;
    if header.clicked() {
        state.toggle(ui);
    }
    state.show_body_unindented(ui, |ui| {
        egui::Frame::new().fill(p.control).stroke(egui::Stroke::new(1.0, p.card_stroke)).corner_radius(4).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if lines.is_empty() {
                ui.label(RichText::new("The job wrote nothing.").small().weak());
                return;
            }
            egui::ScrollArea::vertical().id_salt(("chat-job-log", at, label)).max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
                for l in lines {
                    ui.add(egui::Label::new(RichText::new(l).monospace().small()).wrap().selectable(true));
                }
            });
            ui.horizontal(|ui| {
                if ui.small_button("Copy log").clicked() {
                    ui.ctx().copy_text(lines.join("\n"));
                }
                if lines.len() >= chat::JOB_LINES {
                    ui.label(RichText::new(format!("Last {} lines.", chat::JOB_LINES)).small().weak());
                }
            });
        });
    });
}

/// How long ago `at` (seconds since the epoch) was, in words.
fn ago(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(at);
    match now.saturating_sub(at) {
        0..60 => "just now".to_string(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

/// A row of checks: each a glyph in its signal colour and the check's name.
/// Each check is one block, moved whole to the next line when it doesn't fit,
/// so the row never grows wider than the panel.
fn check_chips(ui: &mut Ui, checks: &[Check]) {
    const GLYPH: f32 = 12.0;
    const GAP: f32 = 4.0;
    let font = egui::TextStyle::Small.resolve(ui.style());
    let text_color = ui.visuals().text_color();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
        let row_start = ui.max_rect().left();
        for c in checks {
            let name = ui.painter().layout_no_wrap(c.name.clone(), font.clone(), text_color);
            let size = vec2(GLYPH + GAP + name.size().x, name.size().y.max(14.0));
            if ui.cursor().min.x > row_start + 1.0 && ui.available_width() < size.x {
                ui.end_row();
            }
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            let glyph_center = egui::pos2(rect.left() + GLYPH / 2.0, rect.center().y);
            match c.outcome {
                Outcome::Running => theme::paint_status_dot(ui, glyph_center, Status::Working),
                other => {
                    let (glyph, color) = match other {
                        Outcome::Pass => (theme::icon::CHECK, theme::green()),
                        Outcome::Warn => (theme::icon::WARNING, theme::amber()),
                        Outcome::Fail => (theme::icon::CLOSE, theme::red()),
                        _ => (theme::icon::REMOVE, theme::grey()),
                    };
                    ui.painter().text(glyph_center, egui::Align2::CENTER_CENTER, glyph, egui::FontId::new(font.size, theme::icon_family()), color);
                }
            }
            ui.painter().galley(egui::pos2(rect.left() + GLYPH + GAP, rect.center().y - name.size().y / 2.0), name, text_color);
        }
    });
}

/// Checks running for `recipe` now.
fn live_checks(app: &StudioApp, ui: &mut Ui, recipe: &str) {
    let checks = checks_snapshot(app, recipe);
    ui.label(RichText::new("Checking").small().weak());
    if checks.is_empty() {
        ui.label(RichText::new("Waiting for the test harness.").small().weak());
    } else {
        check_chips(ui, &checks);
    }
}

/// The turn in progress: elapsed time, and the agent's latest narration (or all
/// of it, with *Show thinking and tool calls*).
fn working(app: &mut StudioApp, ui: &mut Ui, job: u64) {
    let narration = app.chat.narration;
    let Some(j) = app.job_mut(job) else { return };
    let elapsed = ystudio_core::process::fmt_duration(j.proc.elapsed());
    let p = theme::palette();
    egui::Frame::new().fill(p.card).stroke(egui::Stroke::new(1.0, p.card_stroke)).corner_radius(4).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(14.0, 16.0), egui::Sense::hover());
            theme::paint_status_dot(ui, rect.center(), Status::Working);
            ui.label(RichText::new(format!("Working · {elapsed}")).small());
        });
        if narration {
            ui.allocate_ui(vec2(ui.available_width(), 260.0), |ui| crate::app::job_log(ui, &mut j.proc, &format!("chat-{job}")));
        } else {
            let recent: Vec<String> = j.proc.lines.iter().rev()
                .filter(|l| matches!(l.stream, Stream::Tool | Stream::Thinking | Stream::Stdout) && !l.text.trim().is_empty())
                .take(4).map(|l| ystudio_core::process::one_line(&l.text).into_owned()).collect();
            for line in recent.into_iter().rev() {
                ui.add(egui::Label::new(RichText::new(line).small().weak()).truncate());
            }
        }
    });
}

/// Adds files to the draft's attachments, skipping ones already there.
fn add_attachments(app: &mut StudioApp, files: Vec<std::path::PathBuf>) {
    for f in files {
        if !app.agent.draft.attachments.contains(&f) {
            app.agent.draft.attachments.push(f);
        }
    }
    app.chat.focus_composer = true;
}

/// Files dropped on the window attach to the open conversation, unless the
/// page in front takes dropped files itself (Recipe Builder's request lists,
/// Icons' installers). Where a drop lands is not known on Windows.
pub fn take_dropped_files(app: &mut StudioApp, ctx: &egui::Context) {
    if !app.chat.open || app.chat.selected.is_none() || app.ws.is_none() || matches!(app.view, View::Batch | View::Icons) {
        return;
    }
    let files: Vec<std::path::PathBuf> = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files))
        .into_iter()
        .map(|f| f.path().to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    if !files.is_empty() {
        add_attachments(app, files);
    }
}

/// One chip per attached file, with a button to take it off.
fn attachment_chips(app: &mut StudioApp, ui: &mut Ui) {
    if app.agent.draft.attachments.is_empty() {
        return;
    }
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (n, f) in app.agent.draft.attachments.iter().enumerate() {
            let name = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned());
            let size = std::fs::metadata(f).map(|m| m.len()).ok();
            let hover = match size {
                Some(b) => format!("{} · {}", f.display(), human_size(b)),
                None => format!("{} · cannot be read", f.display()),
            };
            let color = if size.is_some() { theme::grey() } else { theme::red() };
            theme::badge(ui, format!("{}  {name}", theme::icon::ATTACH), color).on_hover_text(hover);
            if ui.add(egui::Button::new(RichText::new(theme::icon::CLOSE).family(theme::icon_family()).small()).frame(false))
                .on_hover_text(format!("Remove {name}"))
                .clicked()
            {
                remove = Some(n);
            }
            ui.add_space(4.0);
        }
    });
    if let Some(n) = remove {
        app.agent.draft.attachments.remove(n);
    }
    ui.add_space(4.0);
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
        b if b >= 1024 => format!("{} KB", b / 1024),
        b => format!("{b} bytes"),
    }
}

/// Copies the draft's attachments into the workspace and tells the agent to
/// read them, as part of the message. `None` if they cannot be copied (the
/// reason is shown, and nothing is sent). A review takes no message, so its
/// attachments stay for the next one.
fn with_attachments(app: &mut StudioApp, key: &str, task: AgentTask) -> Option<AgentTask> {
    let files = app.agent.draft.attachments.clone();
    if files.is_empty() || matches!(task, AgentTask::Review { .. } | AgentTask::Create { .. }) {
        return Some(task);
    }
    let ws = app.ws.as_ref()?;
    let copies = match chat::copy_attachments(&chat::attachments_dir(ws, key), &files) {
        Ok(c) => c,
        Err(e) => {
            app.error(format!("Not sent: {e:#}"));
            return None;
        }
    };
    let note = chat::attachment_note(&copies);
    app.chat.sent_files = Some(files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect());
    app.agent.draft.attachments.clear();
    Some(match task {
        AgentTask::Fix { id, evidence, notes } => AgentTask::Fix { id, evidence, notes: format!("{notes}{note}") },
        AgentTask::Update { id, notes } => AgentTask::Update { id, notes: format!("{notes}{note}") },
        AgentTask::Freeform { prompt, recipe } => AgentTask::Freeform { prompt: format!("{prompt}{note}"), recipe },
        other => other,
    })
}

/// What the user has said in conversation `key`, newest first, each once.
fn said(app: &StudioApp, key: &str) -> Vec<String> {
    let Some(t) = app.chat.threads.iter().find(|t| t.key == key) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for m in t.messages.iter().rev().filter(|m| m.role == Role::User) {
        let text = m.text.trim();
        if !text.is_empty() && !out.iter().any(|o| o == text) {
            out.push(text.to_string());
        }
    }
    out
}

/// Up on the box's first line puts the conversation's previous message in it;
/// Down on its last line goes back towards the newest, then to what was being
/// written. Editing a recalled message keeps it and ends the stepping.
fn recall(app: &mut StudioApp, ui: &mut Ui, id: egui::Id, key: &str) {
    let text = app.agent.draft.freeform.clone();
    if app.chat.recall.as_ref().is_some_and(|r| r.key != key || r.shown != text) {
        app.chat.recall = None;
    }
    let state = egui::text_edit::TextEditState::load(ui.ctx(), id);
    let caret = state.as_ref().and_then(|s| s.cursor.char_range()).map(|r| r.primary.index.0);
    let first_line_end = text.find('\n').map_or(usize::MAX, |b| text[..b].chars().count());
    let last_line_start = text.rfind('\n').map_or(0, |b| text[..=b].chars().count());
    let on_first = caret.is_none_or(|c| c <= first_line_end);
    let on_last = caret.is_none_or(|c| c >= last_line_start);
    let history = said(app, key);
    let at = app.chat.recall.as_ref().map(|r| r.index);
    let next = if on_first && at.map_or(0, |i| i + 1) < history.len() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
        Some(at.map_or(0, |i| i + 1) as isize)
    } else if on_last && at.is_some() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
        Some(at.unwrap_or(0) as isize - 1)
    } else {
        None
    };
    let Some(next) = next else { return };
    let shown = if next < 0 {
        let draft = app.chat.recall.take().map(|r| r.draft).unwrap_or_default();
        app.agent.draft.freeform = draft.clone();
        draft
    } else {
        let message = history[next as usize].clone();
        let draft = app.chat.recall.as_ref().map_or_else(|| text.clone(), |r| r.draft.clone());
        app.chat.recall = Some(Recall { key: key.to_string(), index: next as usize, draft, shown: message.clone() });
        app.agent.draft.freeform = message.clone();
        message
    };
    if let Some(mut state) = state {
        let end = egui::text::CCursor::new(shown.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), id);
    }
}

fn composer(app: &mut StudioApp, ui: &mut Ui, key: &str) {
    let i = index(app, key);
    let recipe = i.and_then(|i| app.chat.threads[i].recipe.clone()).or_else(|| (!key.starts_with("new-")).then(|| key.to_string()));
    let working = running_job(app, key).is_some() || app.chat.queue.iter().any(|q| q.key == key);
    let asked = i.is_some_and(|i| app.chat.threads[i].open_question().is_some());
    if !app.ws_cache.has_skill {
        theme::banner(ui, theme::amber(), |ui| {
            ui.label(RichText::new("This folder has no yardstick-recipes skill. Pull the latest Yardstick first.").small());
        });
        ui.add_space(6.0);
    }
    // The composer's draft is the recipe's own (see AgentState::focus).
    app.agent.focus(recipe.as_deref().unwrap_or(key));
    if !app.agent.draft.evidence.trim().is_empty() {
        let lines = app.agent.draft.evidence.lines().count();
        let mut remove = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let chip = format!("{}  Evidence · {lines} lines", theme::icon::ATTACH);
            theme::badge(ui, chip, theme::grey()).on_hover_text(app.agent.draft.evidence.chars().take(1200).collect::<String>());
            if ui.add(egui::Button::new(RichText::new(theme::icon::CLOSE).family(theme::icon_family()).small()).frame(false))
                .on_hover_text("Remove the evidence").clicked()
            {
                remove = true;
            }
        });
        if remove {
            app.agent.draft.evidence.clear();
        }
        ui.add_space(4.0);
    }
    attachment_chips(app, ui);
    let id = egui::Id::unique(COMPOSER_ID);
    let focused = ui.memory(|m| m.has_focus(id));
    let enter = focused && ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    if focused {
        recall(app, ui, id, key);
    }
    let hint = if asked {
        "Answer the agent…".to_string()
    } else {
        match &recipe {
            Some(r) => format!("Ask or tell the agent about {r}…"),
            None => "Describe the app to package…".into(),
        }
    };
    let enabled = app.writable() && app.ws_cache.has_skill;
    let edit = ui.add_enabled(enabled, egui::TextEdit::multiline(&mut app.agent.draft.freeform)
        .id(id).hint_text(hint).desired_rows(3).desired_width(ui.available_width()).lock_focus(true))
        .on_hover_text("Enter sends; Shift+Enter starts a new line. Up and Down step through what you have said in this conversation.");
    if std::mem::take(&mut app.chat.focus_composer) {
        edit.request_focus();
    }
    let text = app.agent.draft.freeform.trim().to_string();
    let has_evidence = !app.agent.draft.evidence.trim().is_empty();
    let has_files = !app.agent.draft.attachments.is_empty();
    let mut chosen: Option<(AgentTask, String, bool)> = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add_enabled_ui(enabled && recipe.is_some(), |ui| {
            let id = recipe.clone().unwrap_or_default();
            let quick = |ui: &mut Ui, glyph: &str, label: &str, tip: &str| {
                ui.add(egui::Button::new(RichText::new(format!("{glyph}  {label}")).small())).on_hover_text(tip).clicked()
            };
            if quick(ui, theme::icon::REPAIR, "Fix", "Diagnose and fix a failing recipe, with any evidence attached. What you typed goes with it.") {
                let evidence = app.agent.draft.evidence.clone();
                let shown = if text.is_empty() { "Fix this recipe.".to_string() } else { format!("Fix: {text}") };
                chosen = Some((AgentTask::Fix { id: id.clone(), evidence, notes: text.clone() }, shown, true));
            }
            if quick(ui, theme::icon::SEARCH, "Review", "A read-only review against the skill; no files change.") {
                chosen = Some((AgentTask::Review { id: id.clone() }, "Review this recipe.".into(), false));
            }
            if quick(ui, theme::icon::REFRESH, "Update", "Refresh the download source, version scheme or switches. What you typed goes with it.") {
                let shown = if text.is_empty() { "Update this recipe.".to_string() } else { format!("Update: {text}") };
                chosen = Some((AgentTask::Update { id: id.clone(), notes: text.clone() }, shown, true));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if working {
                if ui.button(format!("{}  Stop", theme::icon::STOP)).on_hover_text("Stop the agent").clicked() {
                    stop(app, key);
                }
            } else {
                let can_send = enabled && (!text.is_empty() || has_evidence || has_files);
                let send = theme::primary(ui, can_send, RichText::new(format!("{}  Send", theme::icon::SEND)));
                if (send.clicked() || enter) && can_send {
                    chosen = Some(match &recipe {
                        Some(id) if has_evidence => {
                            let shown = if text.is_empty() { "Fix this recipe.".to_string() } else { format!("Fix: {text}") };
                            (AgentTask::Fix { id: id.clone(), evidence: app.agent.draft.evidence.clone(), notes: text.clone() }, shown, true)
                        }
                        _ => {
                            let shown = if text.is_empty() { "Look at the attached files.".to_string() } else { text.clone() };
                            (AgentTask::Freeform { prompt: shown.clone(), recipe: recipe.clone() }, shown, false)
                        }
                    });
                }
            }
            if ui.add_enabled(enabled, icon_button(theme::icon::ATTACH))
                .on_hover_text("Attach files, such as a log. You can also drop them on this panel. The agent is given copies to read.")
                .clicked()
                && let Some(files) = rfd::FileDialog::new().set_title("Attach files for the agent").pick_files()
            {
                add_attachments(app, files);
            }
        });
    });
    if let Some((task, shown, tests)) = chosen {
        if working {
            app.error("The agent is still working on this recipe. Stop it, or wait for it to finish.");
        } else if let Some(task) = with_attachments(app, key, task) {
            super::agent::remember(app, &task);
            send(app, key, recipe.clone(), task, shown, tests);
            app.save_settings();
        }
    }
    ui.add_space(2.0);
    ui.add_enabled_ui(!working, |ui| super::settings::run_options(app, ui, "chat", true));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tests::fake_app;

    /// Runs frames of `app`, the composer focused, pressing `keys` one per frame.
    fn press(app: &mut StudioApp, keys: &[egui::Key]) {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0)));
        app.chat.focus_composer = true;
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: screen, events, ..Default::default() };
            ctx.run_ui(input, |ui| app.frame(ui)).textures_delta.clear();
        };
        frame(Vec::new());
        frame(Vec::new());
        for key in keys {
            frame(vec![egui::Event::Key { key: *key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
        }
    }

    fn conversation(app: &mut StudioApp, said: &[&str]) {
        sync(app);
        let mut t = Thread::for_recipe("app");
        for s in said {
            t.say(Role::User, *s, Detail::default());
            t.say(Role::Agent, "ok", Detail::default());
        }
        app.chat.threads.push(t);
        app.chat.selected = Some("app".into());
        app.chat.open = true;
        app.ws_cache.has_skill = true;
    }

    #[test]
    fn up_and_down_step_through_what_was_said_in_this_conversation() {
        use egui::Key::{ArrowDown, ArrowUp};
        let (_dir, mut app) = fake_app();
        conversation(&mut app, &["first", "second", "first"]);
        // Another conversation's messages are not offered.
        let mut other = Thread::for_recipe("other");
        other.say(Role::User, "elsewhere", Detail::default());
        app.chat.threads.push(other);
        app.agent.focus("app");
        app.agent.draft.freeform = "half written".into();

        press(&mut app, &[ArrowUp]);
        assert_eq!(app.agent.draft.freeform, "first", "the newest first");
        press(&mut app, &[ArrowUp]);
        assert_eq!(app.agent.draft.freeform, "second", "each once");
        press(&mut app, &[ArrowUp]);
        assert_eq!(app.agent.draft.freeform, "second", "the oldest is the end");
        press(&mut app, &[ArrowDown]);
        assert_eq!(app.agent.draft.freeform, "first");
        press(&mut app, &[ArrowDown]);
        assert_eq!(app.agent.draft.freeform, "half written", "back to the draft");
        press(&mut app, &[ArrowDown]);
        assert_eq!(app.agent.draft.freeform, "half written");

        // An edited recall stays, and Down no longer replaces it.
        press(&mut app, &[ArrowUp]);
        app.agent.draft.freeform = "first, but more".into();
        press(&mut app, &[ArrowDown]);
        assert_eq!(app.agent.draft.freeform, "first, but more");
    }

    #[test]
    fn attached_files_are_copied_and_named_in_the_message() {
        let (dir, mut app) = fake_app();
        conversation(&mut app, &[]);
        app.agent.focus("app");
        let log = dir.path().join("install.log");
        std::fs::write(&log, "1603").unwrap();
        add_attachments(&mut app, vec![log.clone(), log.clone()]);
        assert_eq!(app.agent.draft.attachments, std::slice::from_ref(&log), "once each");
        crate::workflow::tests::render(&mut app, "chat-attachments", 1400, 900);

        // A review takes no message: the files wait for the next one.
        let review = with_attachments(&mut app, "app", AgentTask::Review { id: "app".into() }).unwrap();
        assert_eq!(review, AgentTask::Review { id: "app".into() });
        assert_eq!(app.agent.draft.attachments.len(), 1);

        let task = with_attachments(&mut app, "app", AgentTask::Freeform { prompt: "Why?".into(), recipe: Some("app".into()) }).unwrap();
        let AgentTask::Freeform { prompt, .. } = task else { panic!() };
        assert!(prompt.starts_with("Why?\n\nThe user attached these files"), "{prompt}");
        let copy = prompt.lines().last().unwrap().trim_start_matches("- ");
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "1603");
        assert!(app.agent.draft.attachments.is_empty());
        assert_eq!(app.chat.sent_files.as_deref(), Some(&["install.log".to_string()][..]));

        // A file that went missing stops the message, and keeps the draft.
        add_attachments(&mut app, vec![dir.path().join("gone.log")]);
        assert!(with_attachments(&mut app, "app", AgentTask::Fix { id: "app".into(), evidence: String::new(), notes: String::new() }).is_none());
        assert_eq!(app.agent.draft.attachments.len(), 1);
    }

    /// A file as the window system hands it over.
    #[derive(Debug)]
    struct TestFile(std::path::PathBuf);

    impl egui::DroppedFile for TestFile {
        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn dropped_files_attach_unless_the_page_takes_them() {
        let (dir, mut app) = fake_app();
        conversation(&mut app, &[]);
        app.agent.focus("app");
        let log = dir.path().join("a.log");
        std::fs::write(&log, "x").unwrap();
        let ctx = egui::Context::default();
        let drop = |app: &mut StudioApp| {
            let input = egui::RawInput { dropped_files: vec![std::sync::Arc::new(TestFile(log.clone()))], ..Default::default() };
            ctx.run_ui(input, |ui| take_dropped_files(app, ui.ctx())).textures_delta.clear();
        };
        app.view = View::Batch;
        drop(&mut app);
        assert!(app.agent.draft.attachments.is_empty(), "Recipe Builder's list opens request lists");
        app.view = View::TestBench;
        drop(&mut app);
        assert_eq!(app.agent.draft.attachments, std::slice::from_ref(&log));
    }

    #[test]
    fn a_closed_tab_stays_hidden_until_something_new_happens() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        for (n, id) in ["one", "two", "three"].into_iter().enumerate() {
            let mut t = Thread::for_recipe(id);
            t.created += n as u64;
            t.say(Role::User, "hello", Detail::default());
            app.chat.threads.push(t);
        }
        let keys = |app: &StudioApp| tabs(app).into_iter().map(|(k, _, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(&app), ["one", "two", "three"]);

        // Closing the selected tab selects the next one, and keeps the conversation.
        app.chat.selected = Some("two".into());
        close_tab(&mut app, "two");
        assert_eq!(app.chat.selected.as_deref(), Some("three"));
        assert_eq!(keys(&app), ["one", "three"]);
        assert_eq!(app.chat.threads.len(), 3);

        // The last tab falls back to the one before it.
        close_tab(&mut app, "three");
        assert_eq!(app.chat.selected.as_deref(), Some("one"));

        // A new message brings a tab back, even within the same second.
        let i = index(&app, "two").unwrap();
        app.chat.threads[i].say(Role::Agent, "done", Detail::default());
        assert_eq!(keys(&app), ["one", "two"]);

        // Choosing a conversation another way brings its tab back for good.
        app.chat.selected = Some("three".into());
        app.chat.open = true;
        crate::workflow::tests::render(&mut app, "chat-tabs", 1400, 900);
        assert!(!app.chat.closed.contains_key("three"));
    }

    /// An agent reply with inline code and code blocks, for checking how code is drawn.
    pub(crate) const CODE_REPLY: &str = "Still the case. The live install test passed on 2026-11-30 (`20261130-113335`, all phases, no residue), and the recipe sets `scopeTags: [Workstations]` on line `12` of the file.

```powershell
# Remove the old version first
$app = Get-Package -Name 'Notepad++' -ErrorAction SilentlyContinue
if ($app) { Uninstall-Package -InputObject $app -Force }
Start-Process -FilePath \"$env:TEMP\\setup.exe\" -ArgumentList '/S' -Wait
```

```yaml
id: notepadplusplus
scopeTags: [Workstations]
version: 8.7.1 # pinned
```
";

    #[test]
    fn code_in_a_reply_is_drawn_in_line_and_highlighted() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        let mut t = Thread::for_recipe("code");
        t.say(Role::User, "Is it still failing?", Detail::default());
        t.say(Role::Agent, CODE_REPLY, Detail::default());
        app.chat.threads.push(t);
        app.chat.selected = Some("code".into());
        app.chat.open = true;
        crate::workflow::tests::render(&mut app, "chat-code", 1400, 900);
    }

    #[test]
    fn dots_list_what_needs_the_user_first() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        for (id, status) in [("done", Status::Complete), ("ask", Status::NeedsInput), ("broke", Status::Failed), ("quiet", Status::Idle)] {
            let mut t = Thread::for_recipe(id);
            t.status = status;
            app.chat.threads.push(t);
        }
        app.chat.queue.push_back(QueuedTurn { key: "done".into(), task: AgentTask::Review { id: "done".into() }, tests: false });
        let order: Vec<(String, Status)> = dots(&app).into_iter().map(|(k, _, s)| (k, s)).collect();
        assert_eq!(order, [("ask".into(), Status::NeedsInput), ("broke".into(), Status::Failed), ("done".into(), Status::Queued)]);
        // Idle conversations have no dot unless selected.
        app.chat.selected = Some("quiet".into());
        assert!(dots(&app).iter().any(|(k, _, s)| k == "quiet" && *s == Status::Idle));
    }

    /// A running agent job, as if a CLI were working; keep the feed to end it.
    fn fake_agent(app: &mut StudioApp) -> (u64, ystudio_core::process::Feed) {
        let spec = ProcessSpec::new("fake agent", "agent", &app.ws.as_ref().unwrap().root);
        let (proc, feed) = ystudio_core::process::RunningProcess::remote(spec, "test", None, Box::new(|| {}));
        let kind = crate::app::JobKind::Agent { before: ystudio_core::agent::Snapshot::default(), batch_item: None, verification: None };
        (app.add_job(proc, kind), feed)
    }

    /// A running harness step for `recipe`, named `label`.
    fn fake_step(app: &mut StudioApp, recipe: &str, label: &str) -> (u64, ystudio_core::process::Feed) {
        let spec = ProcessSpec::new(label, "pwsh", &app.ws.as_ref().unwrap().root);
        let (proc, feed) = ystudio_core::process::RunningProcess::remote(spec, "test", None, Box::new(|| {}));
        let kind = crate::app::JobKind::Harness { step: Step::Download, recipe_id: recipe.into() };
        (app.add_job(proc, kind), feed)
    }

    #[test]
    fn finished_jobs_join_their_recipes_conversation_and_the_console_keeps_ten() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        let mut feeds = Vec::new();
        for n in 0..13 {
            let (_, feed) = fake_step(&mut app, if n % 2 == 0 { "7zip" } else { "notepadplusplus" }, &format!("Lab: download {n}"));
            feed.line(Stream::Stdout, format!("> Invoke-YardstickLab step {n}"));
            feed.line(Stream::Stdout, "Downloaded 1 file".into());
            feed.exited(Some(if n == 12 { 1 } else { 0 }));
            feeds.push(feed);
        }
        let (running, _live) = fake_step(&mut app, "7zip", "Install test (LIVE)");
        let (agent, _agent_feed) = fake_agent(&mut app);
        say(&mut app, "seospider", Role::User, "Fix the 403", Detail::None);
        bind(&mut app, "seospider", Some(agent));
        app.console_open = true;
        app.console_job = Some(running);
        app.chat.open = true;
        app.chat.selected = Some("7zip".into());
        crate::workflow::tests::render(&mut app, "console-jobs", 1500, 900);
        assert_eq!(app.jobs.iter().filter(|j| !j.proc.is_running()).count(), 10, "finished jobs past the newest ten are dropped");
        assert!(app.job(running).is_some() && app.job(agent).is_some(), "running jobs are never dropped");
        let seven = app.chat.threads.iter().find(|t| t.key == "7zip").unwrap();
        let rows: Vec<&str> = seven.messages.iter().filter_map(|m| match &m.detail { Detail::Job { label, .. } => Some(label.as_str()), _ => None }).collect();
        assert_eq!(rows.len(), 7, "every 7zip job is kept in its conversation, even the dropped ones: {rows:?}");
        let Detail::Job { status, lines, .. } = &seven.messages.last().unwrap().detail else { panic!() };
        assert_eq!(*status, Status::Failed);
        assert!(lines.iter().any(|l| l == "Downloaded 1 file"), "{lines:?}");
        let tabs: Vec<(String, Status)> = tabs(&app).into_iter().map(|(k, _, s)| (k, s)).collect();
        assert!(tabs.contains(&("7zip".into(), Status::Working)), "a running test step shows on its recipe's tab: {tabs:?}");
        assert!(tabs.iter().any(|(k, _)| k == "notepadplusplus"), "a recent idle conversation keeps its tab: {tabs:?}");
        crate::workflow::tests::render(&mut app, "console-jobs-narrow", 1100, 700);
    }

    #[test]
    fn conversations_share_the_agent_slots_one_turn_each() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        app.settings.agent_parallel = 2;
        let (job, _feed) = fake_agent(&mut app);
        bind(&mut app, "7zip", Some(job));
        // 7zip already has a turn running; another conversation may start.
        assert!(!can_start(&app, "7zip"));
        assert!(can_start(&app, "notepadplusplus"));
        let (_other, _feed2) = fake_agent(&mut app);
        assert!(!can_start(&app, "notepadplusplus"), "both slots are taken");
        app.settings.agent_parallel = 3;
        assert!(can_start(&app, "notepadplusplus"));
        // Work that must run alone holds every conversation.
        app.bench.live_modal = true;
        assert!(!can_start(&app, "notepadplusplus"));
    }

    #[test]
    fn a_message_waits_while_another_agent_works_and_is_recorded_at_once() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        // Another agent holds the only slot.
        app.settings.agent_parallel = 1;
        let (_job, _feed) = fake_agent(&mut app);
        send(&mut app, "app", Some("app".into()), AgentTask::Freeform { prompt: "Use the MSI".into(), recipe: Some("app".into()) }, "Use the MSI".into(), false);
        assert_eq!(app.chat.queue.len(), 1);
        let t = app.chat.threads.iter().find(|t| t.key == "app").unwrap();
        assert_eq!(t.messages[0].role, Role::User);
        assert_eq!(status_of(&app, t), Status::Queued);
        // Saved where the workspace's conversations live.
        let saved = Store::for_workspace(&app.ws.as_ref().unwrap().root).load_all();
        assert_eq!(saved[0].messages[0].text, "Use the MSI");
        stop(&mut app, "app");
        assert!(app.chat.queue.is_empty());
    }

    #[test]
    fn checks_done_completes_fails_or_asks_for_live_consent() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        say(&mut app, "app", Role::User, "Use the MSI", Detail::None);
        app.bench.steps.insert(("app".into(), Step::Lint), StepState::Pass);
        app.bench.steps.insert(("app".into(), Step::Schema), StepState::Pass);
        app.workflow.options.live = true;
        checks_done(&mut app, "app", true, false, "passed");
        let t = &app.chat.threads[index(&app, "app").unwrap()];
        assert_eq!(t.status, Status::NeedsInput);
        assert!(t.open_question().is_some_and(|m| m.detail == Detail::Consent));
        assert!(t.messages.iter().any(|m| matches!(&m.detail, Detail::Checks { checks } if checks.len() == 2)));
        checks_done(&mut app, "app", false, false, "Schema: bad field");
        assert_eq!(app.chat.threads[index(&app, "app").unwrap()].status, Status::Failed);
        checks_done(&mut app, "app", true, true, "passed");
        assert_eq!(app.chat.threads[index(&app, "app").unwrap()].status, Status::Complete);
        // A recipe with no conversation gets none from its checks.
        checks_done(&mut app, "other", true, true, "passed");
        assert!(index(&app, "other").is_none());
    }

    #[test]
    fn rename_moves_the_conversation() {
        let (_dir, mut app) = fake_app();
        sync(&mut app);
        say(&mut app, "app", Role::User, "hello", Detail::None);
        app.chat.selected = Some("app".into());
        rename(&mut app, "app", "app-two");
        assert!(index(&app, "app").is_none());
        assert_eq!(app.chat.threads[index(&app, "app-two").unwrap()].recipe.as_deref(), Some("app-two"));
        assert_eq!(app.chat.selected.as_deref(), Some("app-two"));
        let saved = Store::for_workspace(&app.ws.as_ref().unwrap().root).load_all();
        assert_eq!(saved.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), ["app-two"]);
    }
}


