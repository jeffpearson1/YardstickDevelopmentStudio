//! Agent runs on a recipe: GitHub Copilot CLI, Claude Code or Codex with the
//! yardstick-recipes skill and the Studio's guardrails. Each run is a turn in the
//! recipe's conversation (see `chat`), which is where the user writes to the
//! agent; this module keeps each recipe's draft, the prompt history, and starts
//! the runs.

use eframe::egui::{self, RichText, Ui};
use ystudio_core::agent::{AgentBackend, AgentTask, Change, Snapshot};
use ystudio_core::intake::{Batch, BatchItem, ItemStatus};

use crate::app::{JobKind, StudioApp};

/// What the user is writing for one recipe's agent. Each recipe keeps its
/// own, so switching recipes never carries a message across.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Draft {
    /// The message being written.
    pub freeform: String,
    /// Failure evidence attached for a Fix (harness output, a log excerpt).
    pub evidence: String,
    /// Files the user attached (logs, screenshots), as they were picked. They
    /// are copied into the workspace when the message is sent.
    pub attachments: Vec<std::path::PathBuf>,
}

impl Draft {
    pub fn clear_prompt(&mut self) {
        self.evidence.clear();
        self.freeform.clear();
    }
}

#[derive(Default)]
pub struct AgentState {
    /// The open conversation's draft; others wait in `drafts`.
    pub draft: Draft,
    drafts: std::collections::HashMap<String, Draft>,
    /// The recipe (or new conversation) `draft` belongs to.
    pub target_id: String,
    /// The latest agent run, whichever recipe it is for.
    pub job: Option<u64>,
    /// The recipe the latest run is for.
    pub job_recipe: String,
    pub changes: Vec<Change>,
    pub reported: Vec<String>,
    /// Whether each of [`AgentBackend::ALL`] is installed; probed once (PATH scan).
    pub backends_found: Option<[bool; AgentBackend::ALL.len()]>,
    /// The request tracking the latest run: (request id, name).
    pub request: Option<(String, String)>,
}

impl AgentState {
    /// Makes `id`'s draft the active one, keeping the previous recipe's aside.
    pub fn focus(&mut self, id: &str) {
        if self.target_id.eq_ignore_ascii_case(id) {
            self.target_id = id.to_string();
            return;
        }
        let previous = std::mem::take(&mut self.draft);
        if !self.target_id.is_empty() && previous != Draft::default() {
            self.drafts.insert(self.target_id.to_lowercase(), previous);
        }
        self.draft = self.drafts.remove(&id.to_lowercase()).unwrap_or_default();
        self.target_id = id.to_string();
    }

    /// A recipe was renamed: its draft follows it.
    pub fn rename(&mut self, old: &str, new: &str) {
        if self.target_id.eq_ignore_ascii_case(old) {
            self.target_id = new.to_string();
        }
        if self.job_recipe.eq_ignore_ascii_case(old) {
            self.job_recipe = new.to_string();
        }
        if let Some(d) = self.drafts.remove(&old.to_lowercase()) {
            self.drafts.insert(new.to_lowercase(), d);
        }
    }

    pub fn prepare_fix(&mut self, id: &str, evidence: String) {
        self.focus(id);
        self.draft.evidence = evidence;
    }

    /// Starts `task`. With `options`, a Fix, Update or Create is then tested and
    /// repaired automatically (see `workflow`).
    pub fn start(app: &mut StudioApp, task: AgentTask, options: Option<crate::workflow::Options>) {
        let verification = options.and_then(|options| crate::workflow::task_id(&task)
            .map(|recipe_id| crate::workflow::Verification { recipe_id, options, only_if_changed: false }));
        Self::start_with(app, task, verification, true);
    }

    /// Starts `task` as the next turn of its recipe's conversation. `verification`
    /// is the test-and-repair run that follows; `track` keeps the run as a
    /// one-item request in Recipe Builder.
    pub fn start_with(app: &mut StudioApp, mut task: AgentTask, verification: Option<crate::workflow::Verification>, track: bool) {
        if let AgentTask::Create { id_hint, .. } = &mut task
            && let Some(verification) = &verification
        {
            *id_hint = verification.recipe_id.clone();
        }
        if app.ws.is_none() {
            app.error("Open a development workspace before starting the agent.");
            return;
        }
        let options = super::settings::agent_options(app);
        match super::chat::prepare_turn(app, &task, super::chat::Said::Nothing, options) {
            Ok((spec, key)) => {
                let before = Snapshot::take(app.ws.as_ref().unwrap());
                app.agent.changes.clear();
                app.agent.reported.clear();
                app.workflow.message.clear();
                let mut request = if track { tracking_request(app, &task) } else { None };
                let batch_item = request.as_ref().map(|b| (b.id.clone(), 0));
                let job = app.start_job(spec, JobKind::Agent { before, batch_item, verification });
                super::chat::bind(app, &key, job);
                app.agent.job = job;
                app.agent.job_recipe = task.recipe_id().unwrap_or_default();
                if let Some(b) = &mut request {
                    let started = job.is_some();
                    b.items[0].status = if started { ItemStatus::Running } else { ItemStatus::Failed };
                    b.items[0].status_note = if started { format!("{} started", app.settings.agent_backend.label()) } else { "could not start the agent".into() };
                    match b.save() {
                        Ok(()) => app.agent.request = Some((b.id.clone(), super::home::request_label(b))),
                        Err(e) => app.error(format!("Could not save the request for this run: {e:#}")),
                    }
                    app.batch.saved = None;
                }
                app.save_settings();
            }
            Err(e) => app.error(format!("{e:#}")),
        }
    }
}

/// Most prompts kept in the history.
const HISTORY_LIMIT: usize = 50;

/// What the user wrote for `task`, for the prompt history.
fn prompt_of(task: &AgentTask) -> Option<(&'static str, &str)> {
    let (kind, text) = match task {
        AgentTask::Fix { notes, .. } => ("Fix", notes.as_str()),
        AgentTask::Update { notes, .. } => ("Update", notes.as_str()),
        AgentTask::Freeform { prompt, .. } => ("Freeform", prompt.as_str()),
        _ => return None,
    };
    Some((kind, text.trim())).filter(|(_, t)| !t.is_empty())
}

/// Records the prompt the user just sent (newest first, no repeats).
pub fn remember(app: &mut StudioApp, task: &AgentTask) {
    let Some((kind, text)) = prompt_of(task) else { return };
    let recipe = task.recipe_id().unwrap_or_default();
    let history = &mut app.settings.agent_prompt_history;
    history.retain(|h| !(h.text == text && h.kind == kind && h.recipe.eq_ignore_ascii_case(&recipe)));
    history.insert(0, ystudio_core::settings::PromptRecord {
        recipe,
        kind: kind.to_string(),
        text: text.to_string(),
        at: ystudio_core::intake::timestamp(),
    });
    history.truncate(HISTORY_LIMIT);
}

/// Recent prompts, this recipe's first, then other recipes'. Picking one puts
/// it back in the message box.
pub fn history_menu(app: &mut StudioApp, ui: &mut Ui, recipe: &str) {
    let (mine, others): (Vec<_>, Vec<_>) = app.settings.agent_prompt_history.iter().cloned().partition(|h| h.recipe.eq_ignore_ascii_case(recipe));
    let mut picked = None;
    ui.add_enabled_ui(!(mine.is_empty() && others.is_empty()), |ui| {
        ui.menu_button(format!("Recent prompts ({})", mine.len() + others.len()), |ui| {
            ui.set_max_width(420.0);
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (heading, list) in [(recipe.to_string(), &mine), ("Other recipes".to_string(), &others)] {
                    if list.is_empty() {
                        continue;
                    }
                    ui.label(RichText::new(heading).small().weak());
                    for h in list {
                        let first = h.text.lines().next().unwrap_or_default();
                        let short: String = first.chars().take(70).collect();
                        let more = if short.len() < h.text.trim_end().len() { "…" } else { "" };
                        let hover = format!("{} · {} · {}\n\n{}", h.kind, if h.recipe.is_empty() { "no recipe" } else { &h.recipe }, h.at, h.text);
                        if ui.button(format!("{short}{more}")).on_hover_text(hover).clicked() {
                            picked = Some(h.text.clone());
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                }
            });
        });
    });
    if let Some(text) = picked {
        app.agent.draft.freeform = text;
    }
}

/// A one-item request recording a recipe's agent run, so its status and test
/// results are kept in Recipe Builder like any other work. It is saved, not
/// opened: the request open in Recipe Builder stays as it is.
pub(crate) fn tracking_request(app: &StudioApp, task: &AgentTask) -> Option<Batch> {
    let recipe = task.recipe_id()?.trim().to_string();
    if recipe.is_empty() {
        return None;
    }
    let name = app.recipes.iter().find(|r| r.id == recipe).map(|r| r.meta.display_name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| recipe.clone());
    let verb = match task {
        AgentTask::Create { .. } => "new",
        AgentTask::Fix { .. } => "fix",
        AgentTask::Review { .. } => "review",
        AgentTask::Update { .. } => "update",
        AgentTask::Freeform { .. } => "agent task on",
    };
    Some(Batch::from_items(&format!("{verb} {recipe}"), vec![BatchItem::for_task(task, &recipe, &name)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tests::fake_app;

    #[test]
    fn each_recipe_keeps_its_own_draft() {
        let mut st = AgentState::default();
        st.focus("one");
        st.draft.freeform = "for one".into();
        st.focus("two");
        assert_eq!(st.draft, Draft::default(), "a new recipe starts empty");
        st.draft.freeform = "for two".into();
        st.focus("ONE");
        assert_eq!(st.draft.freeform, "for one");
        st.prepare_fix("two", "evidence".into());
        assert_eq!((st.draft.freeform.as_str(), st.draft.evidence.as_str()), ("for two", "evidence"));
    }

    #[test]
    fn sent_prompts_go_to_history_newest_first_without_repeats() {
        let (_dir, mut app) = fake_app();
        for text in ["first", "second", "first"] {
            remember(&mut app, &AgentTask::Freeform { prompt: text.into(), recipe: Some("app".into()) });
        }
        let texts: Vec<_> = app.settings.agent_prompt_history.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["first", "second"]);
        assert_eq!(app.settings.agent_prompt_history[0].recipe, "app");
        // A review, or a fix with no notes, has no prompt to remember.
        remember(&mut app, &AgentTask::Review { id: "app".into() });
        remember(&mut app, &AgentTask::Fix { id: "app".into(), evidence: "e".into(), notes: " ".into() });
        assert_eq!(app.settings.agent_prompt_history.len(), 2);
    }
}
