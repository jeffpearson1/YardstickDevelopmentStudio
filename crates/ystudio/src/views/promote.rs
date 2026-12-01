//! Publish: each selected development recipe becomes a pull request on
//! GitHub (see `ystudio_core::promote`). Production pulls merged changes
//! itself; the Studio never writes to a production folder.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, RichText, Ui};
use ystudio_core::process::{ProcessSpec, RunningProcess, Stream};
use ystudio_core::promote::{self, Evidence, Outcome, PullRequestStatus, Repo, Retirement};
use ystudio_core::results::{InstallRun, RecipeResult, VALIDATION_PHASES};
use ystudio_core::validation::Completion;
use ystudio_core::workspace::RecipeLocation;

use crate::app::{JobKind, Step, StepState, StudioApp, job_log};
use crate::theme::{self, FluentText as _};

/// The open workspace and the working repository's URL.
pub(crate) type RepoKey = (PathBuf, String);

/// Each recipe's id and what promoting it produced.
type Results = Vec<(String, Result<Outcome, String>)>;
type PullRequestResults = Result<(Vec<PullRequestStatus>, Vec<Retirement>), String>;

#[derive(Default)]
pub struct PromoteState {
    pub(crate) selected: BTreeSet<String>,
    /// The confirmation dialog is open.
    pub(crate) modal: bool,
    job: Option<u64>,
    /// Each recipe's outcome, when the background run finishes.
    rx: Option<Receiver<Results>>,
    /// Pull requests and compare pages waiting for "open in the browser?".
    pub(crate) prompts: Vec<(String, Outcome)>,
    /// The working repository and `gh`, read once per workspace and
    /// repository URL (the key).
    pub(crate) repo: Option<(RepoKey, Result<Repo, String>, Option<PathBuf>)>,
    /// A repository being read off the UI thread (`git ls-remote`).
    repo_rx: Option<(RepoKey, Receiver<Result<Repo, String>>)>,
    /// The clone's own `origin`, when it is not the working repository.
    other_origin: Option<String>,
    /// The open recipe last pre-selected, so unticking it sticks.
    followed: Option<String>,
    /// Open Studio PRs and the background refresh that populates them.
    pub(crate) pull_requests: Vec<PullRequestStatus>,
    retirements: Vec<Retirement>,
    pull_requests_rx: Option<Receiver<PullRequestResults>>,
    pull_requests_error: Option<String>,
    pub(crate) pull_requests_loaded: bool,
    /// "Close this pull request?" or "Delete this recipe?", waiting for an answer.
    removal: Option<Removal>,
    /// Pull requests being closed on GitHub: the result says what happened.
    close_rx: Option<Receiver<Result<String, String>>>,
    /// Recipe pull requests from other people.
    pub(crate) others: super::others::OthersState,
}

enum Removal {
    /// Close pull request `number`, which carries `recipes`.
    ClosePr { number: u64, recipes: Vec<String> },
    /// Move development recipe `id` to the Recycle Bin, and close its open
    /// pull request `pr` too when `close_pr` is ticked.
    Delete { id: String, pr: Option<u64>, close_pr: bool },
}

impl PromoteState {
    pub fn running(&self) -> bool {
        self.rx.is_some()
    }
}

/// The working repository (Settings > Repositories), re-read when the
/// workspace or the working repository changes. When the clone's `origin` is
/// that repository it is read locally; otherwise `git ls-remote` runs on a
/// thread and this returns `None` until it answers.
pub(crate) fn repo(app: &mut StudioApp) -> Option<(Result<Repo, String>, Option<PathBuf>)> {
    let ws = app.ws.as_ref()?;
    let key: RepoKey = (ws.root.clone(), app.settings.repo_url.clone());
    if let Some((pending, rx)) = &app.promote.repo_rx
        && let Ok(result) = rx.try_recv()
    {
        let pending = pending.clone();
        app.promote.repo_rx = None;
        // A newer answer (or one set directly) wins over a late one.
        if pending == key && app.promote.repo.as_ref().is_none_or(|(k, ..)| *k != key) {
            let gh = ystudio_core::process::find_program("gh", &[]);
            app.promote.repo = Some((pending, result, gh));
        }
    }
    let cached = app.promote.repo.as_ref().is_some_and(|(k, ..)| *k == key);
    let reading = app.promote.repo_rx.as_ref().is_some_and(|(k, _)| *k == key);
    if !cached && !reading {
        app.promote.repo = None;
        app.promote.pull_requests.clear();
        app.promote.retirements.clear();
        app.promote.pull_requests_error = None;
        app.promote.pull_requests_loaded = false;
        app.promote.pull_requests_rx = None;
        app.promote.others = Default::default();
        let url = key.1.clone();
        let origin = promote::repo(ws);
        app.promote.other_origin =
            origin.as_ref().ok().filter(|o| !ystudio_core::settings::same_repo(&o.remote_url, &url)).map(|o| o.web_url.clone());
        match origin {
            Ok(origin) if ystudio_core::settings::same_repo(&origin.remote_url, &url) => {
                let gh = ystudio_core::process::find_program("gh", &[]);
                app.promote.repo = Some((key, Ok(origin), gh));
            }
            _ => {
                let (tx, rx) = channel();
                let waker = app.waker.clone();
                let root = key.0.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Repo::from_url(&url, &root).map_err(|e| format!("{e:#}")));
                    waker();
                });
                app.promote.repo_rx = Some((key, rx));
            }
        }
    }
    app.promote.repo.as_ref().map(|(_, r, gh)| (r.clone(), gh.clone()))
}

/// Switches the working repository and saves the choice.
pub(crate) fn set_working_repo(app: &mut StudioApp, url: &str) {
    if ystudio_core::settings::same_repo(&app.settings.repo_url, url) {
        return;
    }
    app.settings.set_working_repo(url);
    app.save_settings();
}

/// The working-repository picker, when more than one repository is set up.
fn repo_picker(app: &mut StudioApp, ui: &mut Ui) {
    if app.settings.repositories.len() < 2 {
        return;
    }
    let current = app.settings.working_repo().display();
    let mut chosen = None;
    egui::ComboBox::from_id_salt("publish-repo").selected_text(current).show_ui(ui, |ui| {
        for r in &app.settings.repositories {
            let on = ystudio_core::settings::same_repo(&r.url, &app.settings.repo_url);
            if ui.selectable_label(on, r.display()).on_hover_text(&r.url).clicked() && !on {
                chosen = Some(r.url.clone());
            }
        }
    });
    if let Some(url) = chosen {
        set_working_repo(app, &url);
    }
}

/// The evidence committed with `id`, from the install test that validated it
/// (else its latest one). `timed` reads when that test ran from the run
/// folder, which touches the disk, so the dialogs leave it out.
fn evidence(app: &StudioApp, id: &str, timed: bool) -> Evidence {
    let completion = app.completion(id);
    let result_in = |run: &InstallRun| run.summary.as_ref().and_then(|s| s.results.iter().find(|r| r.id == id)).is_some();
    let validating = match completion {
        Completion::Complete(r) | Completion::Changed(r) => r.summary_dir.as_ref(),
        Completion::NotValidated => None,
    };
    let run = validating
        .and_then(|dir| app.runs.iter().find(|run| ystudio_core::same_path(&run.dir, dir)))
        .filter(|run| result_in(run))
        .or_else(|| app.runs.iter().find(|run| result_in(run)));
    let result = run.and_then(|run| run.summary.as_ref()?.results.iter().find(|r| r.id == id));
    // The harness names run folders in local time; the folder's creation time is exact.
    let at = run.filter(|_| timed).and_then(|run| std::fs::metadata(&run.dir).and_then(|m| m.created()).ok());
    Evidence::new(id, completion, result, at)
}

pub fn show(app: &mut StudioApp, ui: &mut Ui) {
    if !super::need_workspace(app, ui) {
        return;
    }
    super::production_banner(app, ui);
    theme::page_title(ui, "Publish");
    ui.add_space(6.0);
    let repo = repo(app);
    poll_pull_requests(app);
    if !app.promote.pull_requests_loaded && app.promote.pull_requests_rx.is_none() {
        refresh_pull_requests(app);
    }
    let share = app.ws.as_ref().and_then(|w| w.shared_icons.clone());
    theme::card(ui, |ui| {
        match &repo {
            Some((Ok(r), gh)) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Repository");
                    repo_picker(app, ui);
                    if r.web_url.is_empty() {
                        ui.label(RichText::new(&r.remote_url).monospace());
                    } else {
                        ui.hyperlink_to(RichText::new(&r.web_url).monospace(), &r.web_url);
                    }
                    ui.label(RichText::new(format!("→ {}", r.base)).monospace());
                });
                if let Some(o) = &app.promote.other_origin {
                    ui.label(
                        RichText::new(format!("This clone came from {o}; pull requests go to the working repository above."))
                            .small()
                            .weak(),
                    );
                }
                match gh {
                    _ if !r.is_github() => ui.label(
                        RichText::new("Not a GitHub repository: the Studio pushes each branch, and you open its pull or merge request on your git host.").small().weak(),
                    ),
                    Some(_) => ui.label(RichText::new("gh is installed: pull requests are opened for you.").small().weak()),
                    None => ui.label(RichText::new("gh is not installed: the Studio pushes each branch and offers GitHub's page to open the pull request.").small().weak()),
                };
                super::tools::publish_sign_in(app, ui);
            }
            Some((Err(e), _)) => {
                ui.horizontal_wrapped(|ui| {
                    repo_picker(app, ui);
                    ui.colored_label(theme::red(), format!("\u{E711}  {e}"));
                });
            }
            None => {
                ui.horizontal_wrapped(|ui| {
                    repo_picker(app, ui);
                    ui.spinner();
                    ui.weak(format!("Reading {}…", app.settings.working_repo().display()));
                });
            }
        }
        match &share {
            Some(s) => ui.label(RichText::new(format!("Icons are copied to the shared icon folder {}.", s.display())).small().weak()),
            None => ui.colored_label(
                theme::amber(),
                "No shared icon folder (SharedIcons) is set in Local\\preferences.yaml, so icons will not reach production.",
            ),
        };
    });
    ui.add_space(6.0);

    let dev: Vec<String> = app.recipes.iter().filter(|r| r.location == RecipeLocation::Development).map(|r| r.id.clone()).collect();
    // Start from the recipe being worked on.
    let open_id = app.recipe.as_ref().map(|r| r.id.clone());
    if open_id.is_some() && app.promote.followed != open_id {
        if let Some(id) = open_id.as_ref().filter(|id| dev.contains(id)) {
            app.promote.selected.insert(id.clone());
        }
        app.promote.followed = open_id;
    }
    app.promote.selected.retain(|id| dev.contains(id));
    let list_width = (ui.available_width() * 0.34).clamp(220.0, 420.0);
    egui::Panel::left("promote-list").resizable(true).default_size(list_width).frame(theme::pane_frame()).show(ui, |ui| {
        ui.label(RichText::new(format!("Development recipes ({})", dev.len())).semibold());
        if dev.is_empty() {
            ui.weak("Nothing in Recipes\\Development yet.");
        }
        egui::ScrollArea::vertical().id_salt("promote-scroll").show(ui, |ui| {
            for id in &dev {
                ui.horizontal(|ui| {
                    let mut on = app.promote.selected.contains(id);
                    if ui.checkbox(&mut on, RichText::new(id).monospace()).changed() {
                        if on {
                            app.promote.selected.insert(id.clone());
                        } else {
                            app.promote.selected.remove(id);
                        }
                    }
                    if !super::recipe_status_badge(app, ui, id) {
                        theme::badge(ui, "never tested", theme::grey());
                    }
                    if let Some(w) = super::others::work_for(app, id) {
                        theme::badge(ui, format!("PR #{}", w.number), theme::blue())
                            .on_hover_text(format!("From {} by @{}. Publishing pushes to their branch {}.", w.url, w.author, w.head_branch));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(app.writable() && !app.promote.running(), egui::Button::new(RichText::new(theme::icon::DELETE).family(theme::icon_family())).frame_when_inactive(false))
                            .on_hover_text(format!("Delete {id}…"))
                            .clicked()
                        {
                            let pr = open_pull_request_for(app, id);
                            app.promote.removal = Some(Removal::Delete { id: id.clone(), pr, close_pr: pr.is_some() });
                        }
                    });
                });
            }
        });
    });

    theme::pane(ui, |ui| {
    let ids: Vec<String> = app.promote.selected.iter().cloned().collect();
    let running = app.promote.running();
    let repo_ok = matches!(repo, Some((Ok(_), _)));
    let ready = app.writable() && !ids.is_empty() && repo_ok && !running;
    ui.horizontal(|ui| {
        let label = match ids.len() {
            0 => "\u{E898}  Open pull requests…".to_string(),
            1 => "\u{E898}  Open pull request…".to_string(),
            n => format!("\u{E898}  Open {n} pull requests…"),
        };
        if theme::primary(ui, ready, label)
            .on_hover_text("Each selected recipe goes to GitHub as a pull request. Production picks it up once the pull request is merged.")
            .on_disabled_hover_text("Select development recipes in a writable clone of the GitHub repository.")
            .clicked()
        {
            app.refresh_runs();
            app.promote.modal = true;
        }
        if running {
            ui.spinner();
            ui.label("Pushing…");
        }
    });
    let incomplete: Vec<&String> = ids.iter().filter(|id| !app.completion(id).is_complete()).collect();
    if !incomplete.is_empty() {
        theme::banner(ui, theme::amber(), |ui| {
            ui.label(format!(
                "Not complete (no passing live test of the current contents): {}. You will see the recorded checks and can open the pull request anyway; it says it is not validated.",
                incomplete.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            ));
        });
    }
    ui.add_space(10.0);
    pull_request_monitor(app, ui);
    ui.add_space(10.0);
    super::others::section(app, ui);
    ui.add_space(4.0);
    // The console already shows this job; a second copy only takes space.
    let in_console = app.console_open && app.console_job.is_some() && app.console_job == app.promote.job;
    if !in_console && let Some(job) = app.promote.job.and_then(|j| app.job_mut(j)) {
        job_log(ui, &mut job.proc, "promote");
    }
    });
}

fn refresh_pull_requests(app: &mut StudioApp) {
    if app.promote.pull_requests_rx.is_some() {
        return;
    }
    let Some(ws) = app.ws.clone() else { return };
    let root = ws.root.clone();
    let Some((repo_result, gh)) = repo(app) else { return };
    let Ok(repo) = repo_result else {
        app.promote.pull_requests_loaded = true;
        return;
    };
    if !repo.is_github() {
        app.promote.pull_requests_loaded = true;
        app.promote.pull_requests_error = Some("Pull requests are listed here for GitHub repositories only; check this repository's on its own host.".into());
        return;
    }
    let Some(gh) = gh else {
        app.promote.pull_requests_loaded = true;
        app.promote.pull_requests_error = Some("Install and sign in to GitHub CLI to monitor pull requests here.".into());
        return;
    };
    app.promote.pull_requests_error = None;
    let (tx, rx) = channel();
    let waker = app.waker.clone();
    std::thread::spawn(move || {
        let result = promote::pull_requests(&root, &repo, &gh)
            .map(|prs| {
                let retirements = promote::retire_merged_recipes(&ws, &repo, &prs);
                (prs, retirements)
            })
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(result);
        waker();
    });
    app.promote.pull_requests_rx = Some(rx);
}

fn poll_pull_requests(app: &mut StudioApp) {
    let Some(result) = app.promote.pull_requests_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
    app.promote.pull_requests_rx = None;
    app.promote.pull_requests_loaded = true;
    match result {
        Ok((prs, retirements)) => {
            app.promote.pull_requests = prs;
            let retired = retirements.iter().any(|r| r.retired);
            app.promote.retirements = retirements;
            app.promote.pull_requests_error = None;
            if retired {
                app.refresh_recipes();
            }
        }
        Err(e) => app.promote.pull_requests_error = Some(e),
    }
}

fn pull_request_monitor(app: &mut StudioApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Open pull requests").semibold());
        if app.promote.pull_requests_rx.is_some() {
            ui.spinner();
            ui.label(RichText::new("Refreshing checks and activity…").small().weak());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(app.promote.pull_requests_rx.is_none(), egui::Button::new("\u{E72C}  Refresh")).clicked() {
                refresh_pull_requests(app);
                super::others::refresh(app);
            }
        });
    });
    ui.label(RichText::new("CI/CD checks, reviews and comments for pull requests opened from studio/<recipe> branches.").small().weak());
    for retirement in &app.promote.retirements {
        let color = if retirement.retired { theme::green() } else { theme::amber() };
        theme::banner(ui, color, |ui| {
            ui.label(RichText::new(if retirement.retired { "Development copy retired" } else { "Development copy kept" }).semibold().color(color));
            ui.label(&retirement.message);
        });
        ui.add_space(4.0);
    }
    if let Some(error) = &app.promote.pull_requests_error {
        theme::banner(ui, theme::red(), |ui| {
            ui.label(error);
            if !error.contains("Your sign-in is fine") {
                ui.label(RichText::new("Use Refresh after GitHub CLI is signed in or the connection is restored.").small());
            }
        });
        return;
    }
    let prs: Vec<PullRequestStatus> = app
        .promote
        .pull_requests
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("OPEN") || pr.state.is_empty())
        .cloned()
        .collect();
    if app.promote.pull_requests_loaded && prs.is_empty() {
        ui.weak("No open Recipe Builder pull requests.");
        return;
    }

    egui::ScrollArea::vertical().id_salt("open-pr-monitor").max_height(420.0).show(ui, |ui| {
        for (index, pr) in prs.into_iter().enumerate() {
            let checks = check_summary(&pr);
            let header = format!("{}  ·  PR #{}  ·  {}", pr.recipe_id, pr.number, checks);
            egui::CollapsingHeader::new(RichText::new(header).strong()).id_salt(("pull-request", pr.number)).default_open(index == 0).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if pr.draft { theme::badge(ui, "draft", theme::grey()); }
                    if !pr.review_decision.is_empty() { theme::badge(ui, readable_state(&pr.review_decision), state_color(&pr.review_decision)); }
                    if !pr.merge_state.is_empty() { theme::badge(ui, readable_state(&pr.merge_state), state_color(&pr.merge_state)); }
                    ui.hyperlink_to("Open on GitHub", &pr.url);
                    let has_gh = matches!(app.promote.repo, Some((_, _, Some(_))));
                    if ui.add_enabled(has_gh && app.promote.close_rx.is_none(), egui::Button::new(format!("{}  Close pull request…", theme::icon::CLOSE)).small())
                        .on_hover_text("Close it on GitHub without merging, and delete its branch")
                        .on_disabled_hover_text("Closing a pull request from here needs GitHub CLI (gh), signed in.")
                        .clicked()
                    {
                        let recipes = app.promote.pull_requests.iter().filter(|p| p.number == pr.number).map(|p| p.recipe_id.clone()).collect();
                        app.promote.removal = Some(Removal::ClosePr { number: pr.number, recipes });
                    }
                });
                if !pr.title.is_empty() {
                    ui.label(&pr.title);
                }
                if !pr.updated_at.is_empty() {
                    ui.label(RichText::new(format!("Updated {}", readable_time(&pr.updated_at))).small().weak());
                }
                ui.add_space(4.0);
                ui.label(RichText::new(format!("Checks ({})", pr.checks.len())).small().strong());
                if pr.checks.is_empty() {
                    ui.weak("No CI/CD checks have reported yet.");
                }
                for check in &pr.checks {
                    ui.horizontal_wrapped(|ui| {
                        theme::badge(ui, readable_state(&check.state), state_color(&check.state));
                        let label = if check.workflow.is_empty() { check.name.clone() } else { format!("{} · {}", check.workflow, check.name) };
                        if check.url.is_empty() { ui.label(label); } else { ui.hyperlink_to(label, &check.url); }
                    });
                }
                ui.add_space(6.0);
                ui.label(RichText::new(format!("Activity ({})", pr.activity.len())).small().strong());
                if pr.activity.is_empty() {
                    ui.weak("No comments or reviews yet.");
                }
                for item in &pr.activity {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(if item.author.is_empty() { "Unknown" } else { &item.author }).strong());
                        if item.author.to_ascii_lowercase().contains("copilot") {
                            theme::badge(ui, "Copilot", theme::blue());
                        }
                        ui.label(RichText::new(&item.kind).small().weak());
                        if !item.at.is_empty() { ui.label(RichText::new(readable_time(&item.at)).small().weak()); }
                    });
                    if !item.body.trim().is_empty() {
                        let summary = truncate_text(item.body.trim(), 280);
                        if item.url.is_empty() { ui.label(summary); } else { ui.hyperlink_to(summary, &item.url); }
                    }
                    ui.add_space(4.0);
                }
            });
            ui.separator();
        }
    });
}

fn check_summary(pr: &PullRequestStatus) -> String {
    if pr.checks.is_empty() {
        return "checks pending".into();
    }
    let failed = pr.checks.iter().filter(|c| is_failed(&c.state)).count();
    let running = pr.checks.iter().filter(|c| is_running(&c.state)).count();
    if failed > 0 { format!("{failed} failed") } else if running > 0 { format!("{running} running") } else { format!("{} passed", pr.checks.len()) }
}

pub(super) fn is_failed(state: &str) -> bool {
    matches!(state.to_ascii_uppercase().as_str(), "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED")
}

pub(super) fn is_running(state: &str) -> bool {
    matches!(state.to_ascii_uppercase().as_str(), "" | "EXPECTED" | "PENDING" | "QUEUED" | "IN_PROGRESS" | "WAITING" | "REQUESTED")
}

pub(super) fn state_color(state: &str) -> egui::Color32 {
    let state = state.to_ascii_uppercase();
    if is_failed(&state) || matches!(state.as_str(), "DIRTY" | "CHANGES_REQUESTED") {
        theme::red()
    } else if is_running(&state) || matches!(state.as_str(), "BLOCKED" | "BEHIND" | "UNKNOWN" | "REVIEW_REQUIRED") {
        theme::amber()
    } else {
        theme::green()
    }
}

pub(super) fn readable_state(state: &str) -> String {
    let words = state.replace('_', " ").to_ascii_lowercase();
    let mut chars = words.chars();
    chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

fn readable_time(time: &str) -> String {
    time.trim_end_matches('Z').replace('T', " ")
}

fn truncate_text(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let shortened: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() { shortened + "…" } else { shortened }
}

/// How the selected recipes split into pull requests (see [`promote::group`]).
fn groups(app: &StudioApp, ids: &[String]) -> Vec<promote::Group> {
    let stamp = ystudio_core::intake::timestamp().chars().filter(char::is_ascii_digit).collect::<String>();
    promote::group(ids, &app.promote.pull_requests, app.settings.publish_per_pr as usize, &stamp)
}

/// Opens or updates the pull requests in the background, streaming git's
/// output to the console. New recipes share pull requests of up to
/// `publish_per_pr`; a recipe that already has an open one builds on it.
pub(crate) fn start(app: &mut StudioApp, ids: &[String]) {
    let Some(ws) = app.ws.clone() else { return };
    let Some((Ok(repo), gh)) = repo(app) else { return };
    // Recipes brought in from someone else's pull request go back to it.
    let (theirs, ours): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(|id| super::others::work_for(app, id).is_some());
    let pushes: Vec<(String, Evidence, String)> = theirs
        .iter()
        .filter_map(|id| super::others::work_for(app, id).map(|w| (id.clone(), evidence(app, id, true), w.url)))
        .collect();
    let mut work = Vec::new();
    for group in groups(app, &ours) {
        let mut plans = Vec::new();
        for id in &group.ids {
            match promote::plan(&ws, id) {
                Ok(plan) => plans.push((plan, evidence(app, id, true))),
                Err(e) => app.error(format!("{id}: {e:#}")),
            }
        }
        if !plans.is_empty() {
            work.push((group.branch, plans));
        }
    }
    if work.is_empty() && pushes.is_empty() {
        return;
    }
    let label = format!("Pull requests · {}", ids.join(", "));
    let spec = ProcessSpec::new(label, "git", &ws.root);
    let (proc, feed) = RunningProcess::remote(spec, "branch, push and open pull requests", Some(app.waker.clone()), Box::new(|| {}));
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut results = Vec::new();
        for (id, evidence, url) in pushes {
            feed.line(Stream::Studio, format!("--- {id} → its pull request"));
            let result = ystudio_core::review::push(&ws, &id, &evidence, &mut |l| feed.line(Stream::Stdout, l.to_string()));
            match &result {
                Ok(_) => feed.line(Stream::Studio, format!("{id}: {url}")),
                Err(e) => feed.line(Stream::Stderr, format!("{id}: {e:#}")),
            }
            results.push((id, result.map(|_| Outcome::PullRequest { url, existing: true }).map_err(|e| format!("{e:#}"))));
        }
        for (branch, plans) in work {
            let names = plans.iter().map(|(p, _)| p.id.as_str()).collect::<Vec<_>>().join(", ");
            feed.line(Stream::Studio, format!("--- {names} → {branch}"));
            let result = promote::open_group_pull_request(&ws, &plans, &branch, &repo, gh.as_deref(), &mut |l| feed.line(Stream::Stdout, l.to_string()));
            match &result {
                Ok(o) => feed.line(Stream::Studio, format!("{names}: {}", o.url())),
                Err(e) => feed.line(Stream::Stderr, format!("{names}: {e:#}")),
            }
            let result = result.map_err(|e| format!("{e:#}"));
            results.extend(plans.iter().map(|(p, _)| (p.id.clone(), result.clone())));
        }
        let ok = results.iter().all(|(_, r)| r.is_ok());
        let _ = tx.send(results);
        feed.exited(Some(if ok { 0 } else { 1 }));
    });
    app.promote.rx = Some(rx);
    app.promote.job = Some(app.add_job(proc, JobKind::PullRequests));
    app.console_open = true;
}

/// Collects finished promotions into "open in the browser?" prompts.
pub(crate) fn poll(app: &mut StudioApp) {
    let Some(results) = app.promote.rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
    app.promote.rx = None;
    super::others::forget_ledger(app);
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for (id, result) in results {
        match result {
            Ok(outcome) => {
                done.push(id.clone());
                // Recipes that share a pull request share one prompt.
                match app.promote.prompts.iter_mut().find(|(_, o)| *o == outcome || (!outcome.url().is_empty() && o.url() == outcome.url())) {
                    Some((names, _)) => *names = format!("{names}, {id}"),
                    None => app.promote.prompts.push((id, outcome)),
                }
            }
            Err(e) => failed.push(format!("{id}: {e}")),
        }
    }
    app.promote.selected.retain(|id| !done.contains(id));
    if !failed.is_empty() {
        app.error(format!("Could not publish {}", failed.join("; ")));
    }
    refresh_pull_requests(app);
}

/// The confirmation before pushing, and the browser prompts after.
pub fn modals(app: &mut StudioApp, ctx: &egui::Context) {
    poll(app);
    super::others::poll(app);
    super::others::modal(app, ctx);
    poll_close(app);
    removal_modal(app, ctx);
    confirm_modal(app, ctx);
    browser_prompt(app, ctx);
}

/// The open pull request that carries `id`, if the last refresh saw one.
fn open_pull_request_for(app: &StudioApp, id: &str) -> Option<u64> {
    app.promote.pull_requests.iter()
        .find(|p| p.recipe_id.eq_ignore_ascii_case(id) && (p.state.eq_ignore_ascii_case("OPEN") || p.state.is_empty()))
        .map(|p| p.number)
}

fn removal_modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some(removal) = app.promote.removal.as_mut() else { return };
    let mut choice = None;
    egui::Modal::new(egui::Id::unique("promote-removal")).show(ctx, |ui| {
        ui.set_max_width(460.0);
        match removal {
            Removal::ClosePr { number, recipes } => {
                ui.heading(format!("Close pull request #{number}?"));
                ui.label("GitHub closes it without merging and deletes its branch. Production never sees these changes. The development copy stays, so you can publish it again later.");
                if recipes.len() > 1 {
                    ui.colored_label(theme::amber(), format!("This pull request carries {} recipes: {}.", recipes.len(), recipes.join(", ")));
                }
            }
            Removal::Delete { id, pr, close_pr } => {
                ui.heading(format!("Delete {id}?"));
                ui.label(format!("Recipes\\Development\\{id}.yaml moves to the Recycle Bin, so you can restore it from there. Its icon and test history are kept."));
                if let Some(n) = pr {
                    ui.checkbox(close_pr, format!("Also close its pull request #{n} and delete the branch"));
                }
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = match removal {
                Removal::ClosePr { .. } => format!("{}  Close pull request", theme::icon::CLOSE),
                Removal::Delete { .. } => format!("{}  Delete", theme::icon::DELETE),
            };
            if theme::primary(ui, true, label).clicked() {
                choice = Some(true);
            }
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                choice = Some(false);
            }
        });
    });
    match choice {
        Some(true) => match app.promote.removal.take() {
            Some(Removal::ClosePr { number, .. }) => close_in_background(app, number, format!("Closed pull request #{number}.")),
            Some(Removal::Delete { id, pr, close_pr }) => delete_recipe(app, &id, pr.filter(|_| close_pr)),
            None => {}
        },
        Some(false) => app.promote.removal = None,
        None => {}
    }
}

fn delete_recipe(app: &mut StudioApp, id: &str, close_pr: Option<u64>) {
    let Some(path) = app.ws.as_ref().map(|w| w.development_recipe_path(id)) else { return };
    if let Err(e) = super::recycle(&path) {
        app.error(format!("{e:#}"));
        return;
    }
    if app.recipe.as_ref().is_some_and(|r| r.id.eq_ignore_ascii_case(id)) {
        app.recipe = None;
    }
    app.promote.selected.remove(id);
    app.refresh_recipes();
    match close_pr {
        Some(n) => close_in_background(app, n, format!("Moved {id} to the Recycle Bin and closed pull request #{n}.")),
        None => app.notify(format!("Moved {id} to the Recycle Bin.")),
    }
}

fn close_in_background(app: &mut StudioApp, number: u64, done: String) {
    let Some(ws) = app.ws.as_ref() else { return };
    let root = ws.root.clone();
    let Some((Ok(repo), Some(gh))) = repo(app) else {
        app.error("Closing a pull request needs GitHub CLI (gh), signed in.");
        return;
    };
    let (tx, rx) = channel();
    let waker = app.waker.clone();
    std::thread::spawn(move || {
        let _ = tx.send(promote::close_pull_request(&root, &repo, &gh, number).map(|()| done).map_err(|e| format!("{e:#}")));
        waker();
    });
    app.promote.close_rx = Some(rx);
}

fn poll_close(app: &mut StudioApp) {
    let Some(result) = app.promote.close_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
    app.promote.close_rx = None;
    match result {
        Ok(text) => {
            app.notify(text);
            app.promote.pull_requests_loaded = false;
            refresh_pull_requests(app);
        }
        Err(e) => app.error(e),
    }
}

fn browser_prompt(app: &mut StudioApp, ctx: &egui::Context) {
    let Some((id, outcome)) = app.promote.prompts.first().cloned() else { return };
    let (mut open, mut close) = (false, false);
    egui::Modal::new(egui::Id::unique("promote-browser")).show(ctx, |ui| {
        ui.set_max_width(520.0);
        let (title, text, button) = match &outcome {
            Outcome::PullRequest { existing: false, .. } => ("Pull request opened", format!("The pull request for {id} is open on GitHub."), "Open it in the browser"),
            Outcome::PullRequest { existing: true, .. } => ("Pull request updated", format!("{id} already had an open pull request; it now has the new commit."), "Open it in the browser"),
            Outcome::Compare { .. } => (
                "Branch pushed",
                format!("The branch for {id} is on GitHub. Open GitHub's page to create the pull request?"),
                "Open GitHub's page",
            ),
            Outcome::Pushed { branch, .. } => (
                "Branch pushed",
                format!("{branch} with {id} is pushed. Open its pull or merge request on your git host."),
                "Open the repository page",
            ),
        };
        ui.label(RichText::new(format!("\u{E898}  {title}")).heading());
        ui.label(text);
        if !outcome.url().is_empty() {
            ui.label(RichText::new(outcome.url()).monospace().small());
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if outcome.url().is_empty() {
                if let Outcome::Pushed { branch, .. } = &outcome
                    && ui.button("Copy branch name").clicked()
                {
                    ui.ctx().copy_text(branch.clone());
                }
                close = theme::primary(ui, true, "OK").clicked();
                return;
            }
            open = theme::primary(ui, true, button).clicked();
            if ui.button("Copy link").clicked() {
                ui.ctx().copy_text(outcome.url().to_string());
            }
            close = ui.button("Not now").clicked();
        });
    });
    if open {
        ctx.open_url(egui::OpenUrl::new_tab(outcome.url()));
    }
    if open || close {
        app.promote.prompts.remove(0);
    }
}

fn confirm_modal(app: &mut StudioApp, ctx: &egui::Context) {
    if !app.promote.modal {
        return;
    }
    let all: Vec<String> = app.promote.selected.iter().cloned().collect();
    let incomplete = all.iter().any(|id| !app.completion(id).is_complete());
    // Recipes from someone else's pull request go back to it, not into a new one.
    let theirs: Vec<(String, ystudio_core::review::PrWork)> =
        all.iter().filter_map(|id| super::others::work_for(app, id).map(|w| (id.clone(), w))).collect();
    let ids: Vec<String> = all.iter().filter(|id| !theirs.iter().any(|(t, _)| t == *id)).cloned().collect();
    let base = app.promote.repo.as_ref().and_then(|(_, r, _)| r.as_ref().ok()).map(|r| r.base.clone()).unwrap_or_else(|| "main".into());
    let tenant_lines = super::tenant::publish_lines(app, &all);
    let mut go = false;
    let mut cancel = false;
    let mut save_settings = false;
    egui::Modal::new(egui::Id::unique("publish-modal")).show(ctx, |ui| {
        ui.set_max_width(560.0);
        ui.label(RichText::new("\u{E898}  Open pull requests").heading());
        ui.label(format!(
            "The Studio cuts branches from {base}, commits each recipe to its shipped path with its evidence, pushes them and, on GitHub, opens pull requests. Your checkout is not changed."
        ));
        ui.horizontal(|ui| {
            ui.label("New recipes per pull request, up to");
            if ui.add(egui::DragValue::new(&mut app.settings.publish_per_pr).range(1..=50)).changed() {
                save_settings = true;
            }
        });
        // What will happen, pull request by pull request.
        egui::ScrollArea::vertical().id_salt("publish-groups").max_height(180.0).show(ui, |ui| {
            for (id, w) in &theirs {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("Push to @{}'s PR #{} ({})", w.author, w.number, w.head_branch)).strong());
                    ui.label(RichText::new(id).monospace());
                });
            }
            for g in groups(app, &ids) {
                let what = if g.existing {
                    let pr = app.promote.pull_requests.iter().find(|p| p.branch == g.branch).map(|p| format!("#{}", p.number)).unwrap_or_default();
                    format!("Update open pull request {pr}")
                } else if g.ids.len() == 1 {
                    "New pull request".to_string()
                } else {
                    format!("New pull request of {}", g.ids.len())
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(what).strong());
                    ui.label(RichText::new(g.ids.join(", ")).monospace());
                });
            }
        });
        if !app.promote.pull_requests_loaded {
            ui.label(RichText::new("Open pull requests are still loading; a recipe whose open pull request is not known yet gets a new one.").small().color(theme::amber()));
        }
        if incomplete {
            ui.add_space(8.0);
            ui.label(RichText::new("Validation is incomplete").strong().color(theme::amber()));
            ui.label("Some recipes have no passing live test of their current contents. The pull request will say so.");
            egui::ScrollArea::vertical().id_salt("publish-checks").max_height(320.0).show(ui, |ui| {
                for id in all.iter().filter(|id| !app.completion(id).is_complete()) {
                    ui.add_space(8.0);
                    ui.label(RichText::new(id).strong().monospace());
                    ui.label(RichText::new(evidence(app, id, false).summary()).small());
                    let latest = app.runs.iter().find_map(|run| {
                        run.summary.as_ref()?.results.iter().find(|r| r.id == *id).map(|result| (run, result))
                    });
                    if let Some((run, result)) = latest {
                        ui.label(format!("Latest install test: {} ({})", run.timestamp, result.verdict().label()));
                    }
                    for line in validation_checks(latest.map(|(_, result)| result)) {
                        ui.label(line);
                    }
                    let session: Vec<_> = Step::ALL
                        .iter()
                        .filter_map(|step| {
                            let status = match app.step_state(id, *step)? {
                                StepState::Running => "Running",
                                StepState::Pass => "Passed",
                                StepState::Warn => "Warnings",
                                StepState::Fail => "Failed",
                            };
                            Some(format!("{}: {status}", step.title()))
                        })
                        .collect();
                    if !session.is_empty() {
                        ui.label(RichText::new("Test Bench checks in this session").small().strong());
                        for line in session {
                            ui.label(line);
                        }
                    }
                }
            });
        }
        if !tenant_lines.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Tenant validation (optional)").strong());
            ui.label(RichText::new("For your information only: publishing does not need it, and the pull request does not mention it.").small().weak());
            for (id, text) in &tenant_lines {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(id).monospace());
                    ui.label(text);
                });
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = if incomplete { "Open anyway" } else { "Open pull requests" };
            go = theme::primary(ui, true, label).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    if save_settings {
        app.save_settings();
    }
    if cancel {
        app.promote.modal = false;
    }
    if go {
        app.promote.modal = false;
        start(app, &all);
    }
}

fn validation_checks(result: Option<&RecipeResult>) -> Vec<String> {
    VALIDATION_PHASES
        .iter()
        .map(|name| {
            let label = match *name {
                "PostDetect" => "Post-install detection",
                "PostUninstall" => "Post-uninstall detection",
                _ => name,
            };
            match result.and_then(|r| r.phase(name)) {
                Some(phase) => {
                    let detail = phase.detail.as_deref().filter(|s| !s.is_empty()).map(|s| format!(" - {s}")).unwrap_or_default();
                    format!("{label}: {}{detail}", phase.status)
                }
                None => format!("{label}: Not recorded"),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ystudio_core::results::Phase;

    #[test]
    fn missing_tests_are_explicit() {
        let checks = validation_checks(None);
        assert_eq!(checks.len(), VALIDATION_PHASES.len());
        assert!(checks.iter().all(|s| s.ends_with(": Not recorded")));
    }

    #[test]
    fn dialog_reports_skipped_failed_and_completed_checks_with_details() {
        let result = RecipeResult {
            phases: vec![
                Phase { name: Some("PostInstallDetect".into()), status: "Pass".into(), ..Default::default() },
                Phase { name: Some("Uninstall".into()), status: "Skip".into(), detail: Some("-SkipUninstall was specified".into()), ..Default::default() },
                Phase { name: Some("Residue".into()), status: "Fail".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let checks = validation_checks(Some(&result));
        assert!(checks.contains(&"Post-install detection: Pass".into()));
        assert!(checks.contains(&"Uninstall: Skip - -SkipUninstall was specified".into()));
        assert!(checks.contains(&"Residue: Fail".into()));
        assert!(checks.contains(&"Post-uninstall detection: Not recorded".into()));
    }
}
