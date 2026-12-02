//! Agent conversations: one per recipe, each a series of turns in the agent
//! CLI's own saved session, so a reply carries on where the agent stopped.
//!
//! Everything here is headless. The Studio's chat panel renders it, and a future
//! command-line front end can drive the same conversations from the same files.
//!
//! A turn is one agent run. The first starts a session with the Studio's full
//! prompt (guardrails, approvals, task); later turns resume it with just the next
//! message. When there is no session to resume (another backend was chosen, or
//! the CLI lost it) a new one starts with the full prompt and a recap of the
//! conversation so far.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::{self, AgentBackend, AgentOptions, AgentTask, SessionArg};
use crate::process::{LogLine, ProcessSpec, Stream};
use crate::workspace::Workspace;

static CHAT_ROOT_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Messages kept per conversation; the oldest go first.
pub const MAX_MESSAGES: usize = 400;
/// Characters kept per message.
pub const MAX_MESSAGE_CHARS: usize = 24_000;
/// Messages replayed into a new session as a recap.
const RECAP_MESSAGES: usize = 12;
const RECAP_CHARS: usize = 1_500;

/// What a conversation's status dot shows. Ordered by how much it needs the
/// user, most first, which is the order the dots are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// The agent asked a question, needs an approval, or a live test needs consent.
    NeedsInput,
    /// The agent errored or repairs gave up.
    Failed,
    /// An agent turn or the recipe's checks are running.
    Working,
    /// Waiting for a free agent slot.
    Queued,
    /// The last turn (and its checks) finished cleanly.
    Complete,
    /// Nothing has happened yet, or the user stopped the last turn.
    #[default]
    Idle,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::NeedsInput => "Needs your input",
            Status::Failed => "Failed",
            Status::Working => "Working",
            Status::Queued => "Queued",
            Status::Complete => "Complete",
            Status::Idle => "Idle",
        }
    }

    /// Whether the dot asks for the user's attention (drawn with a halo).
    pub fn wants_attention(self) -> bool {
        matches!(self, Status::NeedsInput | Status::Failed)
    }

    /// Whether something is under way: only these survive a restart as "interrupted".
    pub fn is_active(self) -> bool {
        matches!(self, Status::Working | Status::Queued)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Something the user wrote (or a quick action they chose).
    User,
    /// The agent's reply.
    Agent,
    /// What the Studio did between turns: checks, edits, notes.
    Studio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Pass,
    Warn,
    Fail,
    Running,
    Skipped,
}

/// One check of a test-and-repair round, as a chip in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub outcome: Outcome,
}

/// What a message carries besides its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Detail {
    #[default]
    None,
    /// Files the agent's turn created, changed or removed (workspace-relative).
    Edits { files: Vec<String> },
    /// A round of checks.
    Checks { checks: Vec<Check> },
    /// The agent's question; the text is the question.
    Question,
    /// A live install test is waiting for the user's consent.
    Consent,
    /// Evidence handed to the agent (a log excerpt, harness output).
    Evidence { label: String },
    /// The turn or the Studio failed; the text says how.
    Error,
    /// A console job that ran for this recipe (an agent turn, a harness step),
    /// with the end of its log, so the history outlives the console.
    Job {
        label: String,
        status: Status,
        seconds: u64,
        #[serde(default)]
        lines: Vec<String>,
    },
}

/// Log lines a [`Detail::Job`] keeps: the last ones.
pub const JOB_LINES: usize = 300;
const JOB_LINE_CHARS: usize = 400;

impl Detail {
    /// A job row keeping the last [`JOB_LINES`] non-blank lines of its log.
    pub fn job<'a>(label: &str, status: Status, seconds: u64, lines: impl DoubleEndedIterator<Item = &'a str>) -> Detail {
        let mut kept: Vec<String> = lines.rev().filter(|l| !l.trim().is_empty()).take(JOB_LINES).map(|l| {
            if l.chars().count() > JOB_LINE_CHARS { format!("{}…", l.chars().take(JOB_LINE_CHARS).collect::<String>()) } else { l.to_string() }
        }).collect();
        kept.reverse();
        Detail::Job { label: label.to_string(), status, seconds, lines: kept }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    /// Seconds since the Unix epoch.
    pub at: u64,
    #[serde(default)]
    pub detail: Detail,
}

impl Message {
    pub fn new(role: Role, text: impl Into<String>, detail: Detail) -> Self {
        Message { role, text: clip(&text.into(), MAX_MESSAGE_CHARS), at: now(), detail }
    }
}

/// The agent CLI's saved conversation a thread continues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub backend: AgentBackend,
    /// Empty until Codex reports the id it chose.
    pub id: String,
    /// Whether a turn has run in it (otherwise the id is only reserved).
    #[serde(default)]
    pub started: bool,
}

/// One conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    /// The file name: the recipe id in lower case, or `new-<n>` before there is one.
    pub key: String,
    pub recipe: Option<String>,
    pub title: String,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub session: Option<Session>,
    #[serde(default)]
    pub messages: Vec<Message>,
    pub created: u64,
    pub updated: u64,
}

impl Thread {
    pub fn for_recipe(id: &str) -> Self {
        let t = now();
        Thread { key: key_for(id), recipe: Some(id.to_string()), title: id.to_string(), status: Status::Idle, session: None, messages: Vec::new(), created: t, updated: t }
    }

    /// A conversation with no recipe yet (a new recipe being described).
    pub fn unattached(title: &str) -> Self {
        let t = now();
        let key = format!("new-{}", new_uuid().split('-').next().unwrap_or("0"));
        Thread { key, recipe: None, title: title.to_string(), status: Status::Idle, session: None, messages: Vec::new(), created: t, updated: t }
    }

    pub fn push(&mut self, message: Message) {
        self.messages.push(message);
        if self.messages.len() > MAX_MESSAGES {
            let extra = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(..extra);
        }
        self.updated = now();
    }

    pub fn say(&mut self, role: Role, text: impl Into<String>, detail: Detail) {
        self.push(Message::new(role, text, detail));
    }

    /// The question the conversation is waiting on, if the last thing the agent did was ask.
    pub fn open_question(&self) -> Option<&Message> {
        if self.status != Status::NeedsInput {
            return None;
        }
        // The newest question or consent request, unless someone spoke after it.
        for m in self.messages.iter().rev() {
            if matches!(m.detail, Detail::Question | Detail::Consent) {
                return Some(m);
            }
            if m.role != Role::Studio {
                return None;
            }
        }
        None
    }

    /// The thread now belongs to `id` (the agent named the recipe it wrote,
    /// or the recipe was renamed).
    pub fn attach(&mut self, id: &str) {
        self.recipe = Some(id.to_string());
        self.key = key_for(id);
        self.title = id.to_string();
    }

    /// A restart found this thread mid-turn: nothing is running any more.
    pub fn interrupted(&mut self) {
        if self.status.is_active() {
            self.status = Status::Idle;
            self.say(Role::Studio, "The Studio closed while this was running. Send a message to carry on.", Detail::None);
        }
    }

    /// Plans the next turn: which session to use and the prompt to send. The
    /// session is reserved on the thread straight away, so the id is the one the
    /// CLI is given.
    pub fn plan_turn(&mut self, ws: &Workspace, production_paths: &[PathBuf], backend: AgentBackend, task: &AgentTask, options: AgentOptions) -> TurnPlan {
        let resumable = self.session.as_ref().filter(|s| s.backend == backend && s.started && !s.id.is_empty());
        if let Some(session) = resumable {
            let prompt = resume_prompt(task);
            return TurnPlan { prompt, session: SessionArg::Resume(session.id.clone()) };
        }
        let mut prompt = agent::full_prompt(ws, production_paths, task, agent::options_for(backend, options));
        let recap = self.recap();
        if !recap.is_empty() {
            prompt = format!("{prompt}\n\n---\n\nThe conversation with the user so far, for context (the task above is the latest message):\n{recap}");
        }
        let id = if backend == AgentBackend::Codex { String::new() } else { new_uuid() };
        self.session = Some(Session { backend, id: id.clone(), started: false });
        TurnPlan { prompt, session: SessionArg::New(id) }
    }

    /// A turn ran in the planned session. Codex's id is read from its output.
    pub fn turn_started(&mut self, lines: &[LogLine]) {
        if let Some(session) = &mut self.session {
            if session.id.is_empty()
                && let Some(id) = codex_session_id(lines)
            {
                session.id = id;
            }
            session.started = !session.id.is_empty();
        }
    }

    /// The CLI could not find the session: forget it so the next turn starts afresh.
    pub fn lose_session(&mut self) {
        self.session = None;
    }

    fn recap(&self) -> String {
        let shown: Vec<&Message> = self.messages.iter().filter(|m| m.role != Role::Studio || matches!(m.detail, Detail::Checks { .. } | Detail::Error)).collect();
        let start = shown.len().saturating_sub(RECAP_MESSAGES);
        shown[start..]
            .iter()
            .map(|m| {
                let who = match m.role { Role::User => "User", Role::Agent => "Agent", Role::Studio => "Studio" };
                let text = match &m.detail {
                    Detail::Checks { checks } => checks.iter().map(|c| format!("{} {:?}", c.name, c.outcome)).collect::<Vec<_>>().join(", "),
                    _ => clip(&m.text, RECAP_CHARS),
                };
                format!("{who}: {text}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// How the next turn runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnPlan {
    pub prompt: String,
    pub session: SessionArg,
}

/// The agent command for a planned turn.
pub fn turn_command(ws: &Workspace, backend: AgentBackend, model: &str, task: &AgentTask, options: AgentOptions, plan: &TurnPlan) -> Result<ProcessSpec> {
    agent::session_command(ws, backend, model, task, options, &plan.prompt, &plan.session)
}

/// The next message in a resumed session. The guardrails are already in the
/// session; a reminder that they stand keeps a long conversation on track.
fn resume_prompt(task: &AgentTask) -> String {
    let recipe = task.recipe_id().map(|id| format!(" The recipe is still `{id}`.")).unwrap_or_default();
    format!(
        "{}\n\n(The Studio's rules and approvals from the start of this conversation still apply.{recipe} Finish with \
         the report and the `STUDIO-RECIPES:` line as before.)",
        agent::task_prompt(task)
    )
}

/// How a finished turn leaves the conversation, before any checks run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    pub status: Status,
    /// The agent's words for the transcript, without the Studio's control lines.
    pub reply: String,
    /// The question it ended with, if it asked one.
    pub question: Option<String>,
    /// The CLI could not find the session it was asked to resume.
    pub lost_session: bool,
}

/// Reads a finished turn's output.
pub fn outcome(lines: &[LogLine], ok: bool, cancelled: bool) -> TurnOutcome {
    let report: String = lines.iter().filter(|l| !l.stream.is_narration()).map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    let all: String = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    let question = agent::question(&report);
    let lost_session = !ok && !cancelled && session_missing(&all);
    let status = if cancelled {
        Status::Idle
    } else if question.is_some() || agent::needs_approval(&report) {
        Status::NeedsInput
    } else if !ok || agent::blocked_reason(&report).is_some() {
        Status::Failed
    } else {
        Status::Complete
    };
    TurnOutcome { status, reply: reply_text(lines), question, lost_session }
}

/// The agent's own words: its standard output, without the Studio's control
/// lines (which the transcript shows in other ways) or blank runs.
pub fn reply_text(lines: &[LogLine]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in lines.iter().filter(|l| l.stream == Stream::Stdout) {
        let t = line.text.trim_end();
        let bare = t.trim().trim_start_matches(['*', '`']);
        if ["STUDIO-RECIPES:", agent::QUESTION, agent::NEEDS_APPROVAL].iter().any(|p| bare.starts_with(p)) {
            continue;
        }
        if t.trim().is_empty() && out.last().is_none_or(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(t);
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Codex prints `session id: <uuid>` in the header it writes before working.
pub fn codex_session_id(lines: &[LogLine]) -> Option<String> {
    lines.iter().take(80).find_map(|l| {
        let t = l.text.trim();
        let rest = t.strip_prefix("session id:").or_else(|| t.strip_prefix("Session ID:"))?;
        let id = rest.trim();
        (id.len() >= 8 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| id.to_string())
    })
}

/// Whether a failed resume failed because the CLI has no such session (it was
/// deleted, or belongs to another account), rather than for any other reason.
pub fn session_missing(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    ["no conversation found", "session not found", "no saved session", "could not find session", "no session found", "unknown session"]
        .iter()
        .any(|p| lower.contains(p))
}

/// The thread key for a recipe id.
pub fn key_for(id: &str) -> String {
    id.trim().to_lowercase()
}

/// Where a workspace's conversations are kept.
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    /// `%APPDATA%\YardstickStudio\chats`, or the test override.
    pub fn root() -> PathBuf {
        if let Some(root) = CHAT_ROOT_OVERRIDE.get() {
            return root.clone();
        }
        crate::settings::Settings::default_path().parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir).join("chats")
    }

    /// Points [`Store::root`] elsewhere for the rest of the process (tests). The first call wins.
    pub fn override_root(root: PathBuf) {
        let _ = CHAT_ROOT_OVERRIDE.set(root);
    }

    /// The store for the workspace at `root`: each development clone has its own
    /// recipes, so its own conversations.
    pub fn for_workspace(root: &Path) -> Self {
        Store { dir: Self::root().join(workspace_key(root)) }
    }

    pub fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{}.json", safe_name(key)))
    }

    /// Every saved conversation, most recently updated first. Unreadable files are skipped.
    pub fn load_all(&self) -> Vec<Thread> {
        let mut threads: Vec<Thread> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| crate::read_text(&p).ok())
            .filter_map(|t| serde_json::from_str::<Thread>(&t).ok())
            .collect();
        for t in &mut threads {
            t.interrupted();
        }
        threads.sort_by_key(|t| std::cmp::Reverse(t.updated));
        threads
    }

    /// Writes the conversation through a temporary file, so a reader never sees half of it.
    pub fn save(&self, thread: &Thread) -> Result<()> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let path = self.path(&thread.key);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(thread)?).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        let path = self.path(key);
        if path.exists() {
            std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
        Ok(())
    }
}

/// A short, stable folder name for a workspace path.
fn workspace_key(root: &Path) -> String {
    let normal = crate::normalize_path(root);
    let leaf = Path::new(&normal).file_name().and_then(|n| n.to_str()).map(safe_name).unwrap_or_else(|| "workspace".into());
    format!("{leaf}-{:016x}", fnv1a(normal.as_bytes()))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

fn safe_name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

/// A random (version 4) UUID, from the standard library's per-process random
/// hash keys, the clock and a counter: unique enough to name a session.
pub fn new_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let word = |salt: u64| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(n);
        h.write_u64(salt);
        h.write_u32(std::process::id());
        h.finish()
    };
    let (a, b) = (word(1), word(2));
    let a = (a & 0xffff_ffff_ffff_0fff) | 0x0000_0000_0000_4000;
    let b = (b & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000;
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", a >> 32, (a >> 16) & 0xffff, a & 0xffff, b >> 48, b & 0xffff_ffff_ffff)
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n…");
    out
}

// ---- attachments ------------------------------------------------------------

/// The largest file the chat attaches; a bigger log is better trimmed first.
pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

/// Where a conversation's attachments are copied: inside the workspace, so
/// the agent (which works in it) can read them, and out of git.
pub fn attachments_dir(ws: &Workspace, key: &str) -> PathBuf {
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    ws.layout.harness_artifacts.join("_studio").join("attachments").join(safe)
}

/// Copies `files` into `dir` under names that do not collide (a time stamp in
/// front), and returns the copies' paths. Refuses folders and files over
/// [`MAX_ATTACHMENT_BYTES`] before copying anything.
pub fn copy_attachments(dir: &Path, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    for f in files {
        let meta = std::fs::metadata(f).with_context(|| format!("{} cannot be read", f.display()))?;
        if meta.is_dir() {
            anyhow::bail!("{} is a folder. Attach the files in it instead.", f.display());
        }
        if meta.len() > MAX_ATTACHMENT_BYTES {
            anyhow::bail!("{} is {} MB, over the {} MB the chat attaches. Attach the part that matters.", f.display(), meta.len() / (1024 * 1024), MAX_ATTACHMENT_BYTES / (1024 * 1024));
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let stamp = now();
    let mut out = Vec::new();
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "attachment".into());
        let mut dest = dir.join(format!("{stamp}-{name}"));
        let mut n = 2;
        while dest.exists() || out.contains(&dest) {
            dest = dir.join(format!("{stamp}-{n}-{name}"));
            n += 1;
        }
        std::fs::copy(f, &dest).with_context(|| format!("copying {} to {}", f.display(), dest.display()))?;
        out.push(dest);
    }
    Ok(out)
}

/// The lines added to a message so the agent reads the attached files.
pub fn attachment_note(copies: &[PathBuf]) -> String {
    if copies.is_empty() {
        return String::new();
    }
    let list: Vec<String> = copies.iter().map(|p| format!("- {}", p.display())).collect();
    format!("\n\nThe user attached these files. Read them before you answer:\n{}", list.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(lines: &[(Stream, &str)]) -> Vec<LogLine> {
        lines.iter().map(|(s, t)| LogLine { stream: *s, text: t.to_string() }).collect()
    }

    #[test]
    fn attachments_are_copied_into_the_workspace_and_named_for_the_agent() {
        let (dir, ws) = workspace();
        let src = tempfile::tempdir().unwrap();
        let log = src.path().join("install.log");
        std::fs::write(&log, "exit code 1603").unwrap();
        let target = attachments_dir(&ws, "new-ab/c");
        assert!(target.starts_with(dir.path()), "inside the workspace, where the agent works");
        assert!(target.ends_with(r"attachments\new-ab_c"));

        // The same file twice gets two names.
        let copies = copy_attachments(&target, &[log.clone(), log.clone()]).unwrap();
        assert_eq!(copies.len(), 2);
        assert_ne!(copies[0], copies[1]);
        for c in &copies {
            assert_eq!(std::fs::read_to_string(c).unwrap(), "exit code 1603");
            assert!(c.file_name().unwrap().to_string_lossy().ends_with("install.log"));
        }
        let note = attachment_note(&copies);
        assert!(note.starts_with("\n\nThe user attached these files"));
        assert!(note.contains(&copies[1].display().to_string()));
        assert_eq!(attachment_note(&[]), "");

        // A folder, or a missing file, copies nothing.
        let err = copy_attachments(&target, &[log.clone(), src.path().to_path_buf()]).unwrap_err().to_string();
        assert!(err.contains("is a folder"), "{err}");
        assert!(copy_attachments(&target, &[src.path().join("gone.log")]).is_err());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 2);
    }

    fn workspace() -> (tempfile::TempDir, Workspace) {
        let dir = crate::workspace::fake_workspace(Some("developmentOnly: true\n"));
        std::fs::create_dir_all(dir.path().join(r".claude\skills\yardstick-recipes")).unwrap();
        std::fs::write(dir.path().join(r".claude\skills\yardstick-recipes\SKILL.md"), "skill").unwrap();
        let ws = Workspace::open(dir.path(), &[], &[]).unwrap();
        (dir, ws)
    }

    #[test]
    fn uuids_are_version_4_and_distinct() {
        let a = new_uuid();
        let b = new_uuid();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn statuses_sort_by_how_much_they_need_the_user() {
        let mut s = vec![Status::Complete, Status::Queued, Status::Working, Status::Failed, Status::NeedsInput, Status::Idle];
        s.sort();
        assert_eq!(s, [Status::NeedsInput, Status::Failed, Status::Working, Status::Queued, Status::Complete, Status::Idle]);
        assert!(Status::NeedsInput.wants_attention() && Status::Failed.wants_attention() && !Status::Complete.wants_attention());
    }

    #[test]
    fn a_question_needs_input_and_is_kept_out_of_the_reply() {
        let lines = out(&[
            (Stream::Studio, "$ claude -p ..."),
            (Stream::Thinking, "STUDIO-QUESTION: not this one, it is narration"),
            (Stream::Stdout, "I found two editions."),
            (Stream::Stdout, ""),
            (Stream::Stdout, "STUDIO-RECIPES: 7zip"),
            (Stream::Stdout, "**STUDIO-QUESTION: Package the x64 or the arm64 edition?**"),
        ]);
        let o = outcome(&lines, true, false);
        assert_eq!(o.status, Status::NeedsInput);
        assert_eq!(o.question.as_deref(), Some("Package the x64 or the arm64 edition?"));
        assert_eq!(o.reply, "I found two editions.");
        assert!(!o.lost_session);
    }

    #[test]
    fn outcomes_for_success_failure_block_approval_and_cancel() {
        let ok = out(&[(Stream::Stdout, "Done."), (Stream::Stdout, "STUDIO-RECIPES: 7zip")]);
        assert_eq!(outcome(&ok, true, false).status, Status::Complete);
        assert_eq!(outcome(&ok, false, false).status, Status::Failed);
        assert_eq!(outcome(&ok, false, true).status, Status::Idle);
        let blocked = out(&[(Stream::Stdout, "STUDIO-BLOCKED: the vendor site is down")]);
        assert_eq!(outcome(&blocked, true, false).status, Status::Failed);
        let approval = out(&[(Stream::Stdout, "STUDIO-NEEDS-APPROVAL: downloads")]);
        assert_eq!(outcome(&approval, true, false).status, Status::NeedsInput);
        let lost = out(&[(Stream::Stderr, "Error: No conversation found with session ID: 1234")]);
        assert!(outcome(&lost, false, false).lost_session);
        assert!(!outcome(&lost, true, false).lost_session);
    }

    #[test]
    fn reads_the_codex_session_id_from_its_header() {
        let lines = out(&[
            (Stream::Stderr, "OpenAI Codex v0.80.0"),
            (Stream::Stderr, "--------"),
            (Stream::Stderr, "workdir: C:\\ws"),
            (Stream::Stderr, "session id: 0199a2b4-1c2d-7e3f-9a8b-1234567890ab"),
        ]);
        assert_eq!(codex_session_id(&lines).as_deref(), Some("0199a2b4-1c2d-7e3f-9a8b-1234567890ab"));
        assert_eq!(codex_session_id(&out(&[(Stream::Stdout, "session id: not-hex!")])), None);
    }

    #[test]
    fn first_turn_starts_a_named_session_and_the_next_resumes_it() {
        let (_dir, ws) = workspace();
        let mut thread = Thread::for_recipe("7zip");
        let task = AgentTask::Freeform { prompt: "Use the MSI".into(), recipe: Some("7zip".into()) };
        let first = thread.plan_turn(&ws, &[], AgentBackend::ClaudeCode, &task, AgentOptions::default());
        let SessionArg::New(id) = &first.session else { panic!("{first:?}") };
        assert!(first.prompt.contains("Hard rules set by the Studio"));
        // The command itself needs the CLI installed.
        if AgentBackend::ClaudeCode.locate().is_some() {
            let spec = turn_command(&ws, AgentBackend::ClaudeCode, "", &task, AgentOptions::default(), &first).unwrap();
            assert!(spec.args.windows(2).any(|w| w[0] == "--session-id" && &w[1] == id));
        }
        // Until a turn has run in it, the reserved id is not resumed.
        let again = thread.plan_turn(&ws, &[], AgentBackend::ClaudeCode, &task, AgentOptions::default());
        assert!(matches!(again.session, SessionArg::New(_)));
        thread.turn_started(&[]);
        let next = thread.plan_turn(&ws, &[], AgentBackend::ClaudeCode, &task, AgentOptions::default());
        assert!(matches!(next.session, SessionArg::Resume(_)));
        assert!(!next.prompt.contains("Hard rules set by the Studio"));
        assert!(next.prompt.starts_with("Use the MSI"));
        // Another backend cannot resume Claude's session: a new one, with a recap.
        thread.say(Role::User, "Use the MSI", Detail::None);
        thread.say(Role::Agent, "Switched to the MSI.", Detail::None);
        let other = thread.plan_turn(&ws, &[], AgentBackend::CopilotCli, &task, AgentOptions::default());
        assert!(matches!(other.session, SessionArg::New(_)));
        assert!(other.prompt.contains("Agent: Switched to the MSI."));
    }

    #[test]
    fn codex_learns_its_session_id_after_the_first_turn() {
        let (_dir, ws) = workspace();
        let mut thread = Thread::for_recipe("7zip");
        let task = AgentTask::Review { id: "7zip".into() };
        let plan = thread.plan_turn(&ws, &[], AgentBackend::Codex, &task, AgentOptions::default());
        assert_eq!(plan.session, SessionArg::New(String::new()));
        thread.turn_started(&out(&[(Stream::Stderr, "session id: 0199a2b4-1c2d-7e3f-9a8b-1234567890ab")]));
        let next = thread.plan_turn(&ws, &[], AgentBackend::Codex, &task, AgentOptions::default());
        assert_eq!(next.session, SessionArg::Resume("0199a2b4-1c2d-7e3f-9a8b-1234567890ab".into()));
        // A lost session starts over.
        thread.lose_session();
        assert!(matches!(thread.plan_turn(&ws, &[], AgentBackend::Codex, &task, AgentOptions::default()).session, SessionArg::New(_)));
    }

    #[test]
    fn store_round_trips_and_marks_interrupted_turns() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store { dir: dir.path().join("ws") };
        let mut t = Thread::for_recipe("Notepad++");
        assert_eq!(t.key, "notepad++");
        t.say(Role::User, "Fix the download", Detail::None);
        t.status = Status::Working;
        store.save(&t).unwrap();
        assert!(store.path(&t.key).ends_with("notepad__.json"));
        let loaded = store.load_all();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].status, Status::Idle);
        assert!(loaded[0].messages.last().unwrap().text.contains("closed while"));
        store.remove(&t.key).unwrap();
        assert!(store.load_all().is_empty());
    }

    #[test]
    fn workspace_keys_ignore_case_and_trailing_slashes() {
        assert_eq!(workspace_key(Path::new(r"C:\Intune\YardstickDev")), workspace_key(Path::new(r"c:\intune\yardstickdev\")));
        assert_ne!(workspace_key(Path::new(r"C:\A")), workspace_key(Path::new(r"C:\B")));
    }

    #[test]
    fn messages_are_capped() {
        let mut t = Thread::for_recipe("x");
        for n in 0..(MAX_MESSAGES + 5) {
            t.say(Role::User, format!("{n}"), Detail::None);
        }
        assert_eq!(t.messages.len(), MAX_MESSAGES);
        assert_eq!(t.messages[0].text, "5");
        let long = Message::new(Role::Agent, "a".repeat(MAX_MESSAGE_CHARS + 10), Detail::None);
        assert!(long.text.ends_with('…'));
    }

    #[test]
    fn job_rows_keep_the_end_of_the_log_and_round_trip() {
        let log: Vec<String> = (0..JOB_LINES + 120).map(|n| if n % 7 == 0 { " ".into() } else { format!("line {n}") }).collect();
        let Detail::Job { lines, .. } = Detail::job("Lab: download", Status::Failed, 18, log.iter().map(String::as_str)) else { unreachable!() };
        assert_eq!(lines.len(), JOB_LINES);
        assert_eq!(lines.last().map(String::as_str), Some("line 419"));
        assert!(lines.iter().all(|l| !l.trim().is_empty()));
        let mut t = Thread::for_recipe("x");
        t.say(Role::Studio, "", Detail::job("Lint", Status::Complete, 1, ["ok"].into_iter()));
        let back: Thread = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t);
        assert!(t.recap().is_empty(), "job rows stay out of the recap");
    }
}
