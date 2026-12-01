//! Publish > From others: open recipe pull requests other people made in the
//! working repository. One is brought into `Recipes\Development`, tested and
//! repaired like any recipe, then pushed back to the contributor's branch
//! (see `ystudio_core::review`).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, RichText, Ui};
use ystudio_core::chat::{Detail, Role};
use ystudio_core::process::{ProcessSpec, RunningProcess, Stream};
use ystudio_core::review::{self, Imported, OthersPr, PrLedger, PrWork};

use crate::app::{JobKind, StudioApp};
use crate::theme::{self, FluentText as _};
use crate::workflow::{Request, Target};

type ImportResult = Result<Vec<Imported>, String>;

#[derive(Default)]
pub struct OthersState {
    pub(crate) prs: Vec<OthersPr>,
    rx: Option<Receiver<Result<Vec<OthersPr>, String>>>,
    pub(crate) loaded: bool,
    error: Option<String>,
    /// The working repository is not on GitHub, where `gh` lists pull requests.
    not_github: bool,
    /// Where each Development recipe from a pull request came from, read once per workspace.
    ledger: Option<(PathBuf, PrLedger)>,
    /// "Move your copies aside?" before bringing a pull request in.
    confirm: Option<(OthersPr, Vec<String>)>,
    /// A pull request being brought in, and what it produced.
    import_rx: Option<(OthersPr, Receiver<ImportResult>)>,
}

impl OthersState {
    pub fn busy(&self) -> bool {
        self.import_rx.is_some()
    }
}

/// The pull-request record for each Development recipe that came from one.
pub(crate) fn ledger(app: &mut StudioApp) -> &PrLedger {
    let root = app.ws.as_ref().map(|w| w.root.clone()).unwrap_or_default();
    if app.promote.others.ledger.as_ref().is_none_or(|(r, _)| *r != root) {
        let mut ledger = app.ws.as_ref().map(PrLedger::load).unwrap_or_default();
        if let Some(ws) = app.ws.as_ref()
            && ledger.prune(ws)
        {
            let _ = ledger.save(ws);
        }
        app.promote.others.ledger = Some((root, ledger));
    }
    &app.promote.others.ledger.as_ref().expect("just set").1
}

/// Re-reads the ledger next time (after a bring-in or a push).
pub(crate) fn forget_ledger(app: &mut StudioApp) {
    app.promote.others.ledger = None;
}

/// The pull request recipe `id` came from, if any.
pub(crate) fn work_for(app: &mut StudioApp, id: &str) -> Option<PrWork> {
    ledger(app).recipes.get(id).cloned()
}

pub(crate) fn refresh(app: &mut StudioApp) {
    if app.promote.others.rx.is_some() {
        return;
    }
    let Some(root) = app.ws.as_ref().map(|w| w.root.clone()) else { return };
    let Some((Ok(repo), gh)) = super::promote::repo(app) else { return };
    app.promote.others.not_github = !repo.is_github();
    if app.promote.others.not_github {
        app.promote.others.loaded = true;
        app.promote.others.prs.clear();
        return;
    }
    let Some(gh) = gh else {
        app.promote.others.loaded = true;
        app.promote.others.error = Some("Install and sign in to GitHub CLI to list pull requests from others.".into());
        return;
    };
    app.promote.others.error = None;
    let (tx, rx) = channel();
    let waker = app.waker.clone();
    std::thread::spawn(move || {
        let _ = tx.send(review::pull_requests(&root, &repo, &gh).map_err(|e| format!("{e:#}")));
        waker();
    });
    app.promote.others.rx = Some(rx);
}

/// Collects the list and finished bring-ins. Runs every frame.
pub(crate) fn poll(app: &mut StudioApp) {
    if let Some(result) = app.promote.others.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
        app.promote.others.rx = None;
        app.promote.others.loaded = true;
        match result {
            Ok(prs) => {
                app.promote.others.prs = prs;
                app.promote.others.error = None;
            }
            Err(e) => app.promote.others.error = Some(e),
        }
    }
    let Some(result) = app.promote.others.import_rx.as_ref().and_then(|(_, rx)| rx.try_recv().ok()) else { return };
    let Some((pr, _)) = app.promote.others.import_rx.take() else { return };
    forget_ledger(app);
    match result {
        Ok(imported) => brought_in(app, &pr, &imported),
        Err(e) => app.error(format!("Could not bring in PR #{}: {e}", pr.number)),
    }
}

fn brought_in(app: &mut StudioApp, pr: &OthersPr, imported: &[Imported]) {
    app.refresh_recipes();
    let ids: Vec<String> = imported.iter().filter(|i| i.imported).map(|i| i.id.clone()).collect();
    for i in imported.iter().filter(|i| i.imported) {
        let mut text = format!("Brought in from PR #{} by {}: {}.", pr.number, author(pr), pr.title);
        text += &if pr.can_push() {
            format!(" Push to PR sends your changes to their branch {}.", pr.head_branch)
        } else {
            " Their fork does not allow edits by maintainers, so changes can be tested here but not pushed.".to_string()
        };
        if let Some(b) = &i.backup {
            text += &format!(" Your earlier Development copy was moved to {}.", b.display());
        }
        super::chat::say(app, &i.id, Role::Studio, text, Detail::Evidence { label: format!("PR #{}", pr.number) });
    }
    match ids.first() {
        Some(first) => {
            app.open_recipe_by_id(first);
            app.notify(format!("Brought in {} from PR #{}. Test it, then push the result back.", ids.join(", "), pr.number));
        }
        None => app.notify(format!("PR #{} only deletes recipes; there is nothing to bring in.", pr.number)),
    }
}

fn author(pr: &OthersPr) -> String {
    if pr.author.is_empty() { "someone".into() } else { format!("@{}", pr.author) }
}

/// Asks first when the pull request's recipes would move Development copies aside.
fn bring_in(app: &mut StudioApp, pr: OthersPr) {
    let ledger = ledger(app).clone();
    let Some(ws) = app.ws.as_ref() else { return };
    // Copies that already came from this pull request are simply refreshed.
    let mine: Vec<String> = review::existing_copies(ws, &pr)
        .into_iter()
        .filter(|id| ledger.recipes.get(id).is_none_or(|w| w.number != pr.number))
        .collect();
    if mine.is_empty() {
        start_bring_in(app, pr);
    } else {
        app.promote.others.confirm = Some((pr, mine));
    }
}

fn start_bring_in(app: &mut StudioApp, pr: OthersPr) {
    if app.promote.others.busy() {
        return;
    }
    let Some(ws) = app.ws.clone() else { return };
    let Some((Ok(repo), _)) = super::promote::repo(app) else { return };
    let spec = ProcessSpec::new(format!("PR #{} · bring in", pr.number), "git", &ws.root);
    let (proc, feed) = RunningProcess::remote(spec, "fetch the pull request into Recipes\\Development", Some(app.waker.clone()), Box::new(|| {}));
    let (tx, rx) = channel();
    let job_pr = pr.clone();
    std::thread::spawn(move || {
        let result = review::checkout(&ws, &repo, &job_pr, &mut |l| feed.line(Stream::Stdout, l.to_string())).map_err(|e| format!("{e:#}"));
        if let Err(e) = &result {
            feed.line(Stream::Stderr, e.clone());
        }
        let ok = result.is_ok();
        let _ = tx.send(result);
        feed.exited(Some(if ok { 0 } else { 1 }));
    });
    app.promote.others.import_rx = Some((pr, rx));
    app.add_job(proc, JobKind::PullRequests);
}

/// "Your copies will be moved aside" before bringing a pull request in.
pub(crate) fn modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some((pr, ids)) = app.promote.others.confirm.as_ref() else { return };
    let (number, list) = (pr.number, ids.join(", "));
    let mut choice = None;
    egui::Modal::new(egui::Id::unique("others-bring-in")).show(ctx, |ui| {
        ui.set_max_width(460.0);
        ui.heading(format!("Bring in PR #{number}?"));
        ui.label(format!(
            "You already have a Development copy of {list}. It moves to Artifacts\\PrWork so you can get it back, and the pull request's version takes its place."
        ));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if theme::primary(ui, true, "\u{E896}  Bring in").clicked() {
                choice = Some(true);
            }
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                choice = Some(false);
            }
        });
    });
    match choice {
        Some(true) => {
            if let Some((pr, _)) = app.promote.others.confirm.take() {
                start_bring_in(app, pr);
            }
        }
        Some(false) => app.promote.others.confirm = None,
        None => {}
    }
}

fn check_summary(pr: &OthersPr) -> String {
    let failed = pr.checks.iter().filter(|c| super::promote::is_failed(&c.state)).count();
    let running = pr.checks.iter().filter(|c| super::promote::is_running(&c.state)).count();
    match (pr.checks.len(), failed, running) {
        (0, ..) => "checks pending".into(),
        (_, f, _) if f > 0 => format!("{f} failed"),
        (_, _, r) if r > 0 => format!("{r} running"),
        (n, ..) => format!("{n} passed"),
    }
}

/// The From others section on the Publish page.
pub(crate) fn section(app: &mut StudioApp, ui: &mut Ui) {
    if !app.promote.others.loaded && app.promote.others.rx.is_none() {
        refresh(app);
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new("From others").semibold());
        if app.promote.others.rx.is_some() {
            ui.spinner();
        }
        if app.promote.others.busy() {
            ui.spinner();
            ui.label(RichText::new("Bringing a pull request in…").small().weak());
        }
    });
    ui.label(
        RichText::new("Open pull requests that change recipes. Bring one in to test and repair it, then push the result to the contributor's branch.")
            .small()
            .weak(),
    );
    if app.promote.others.not_github {
        ui.weak("Pull requests from others are listed for GitHub repositories only.");
        return;
    }
    if let Some(error) = app.promote.others.error.clone() {
        theme::banner(ui, theme::red(), |ui| {
            ui.label(error);
        });
        return;
    }
    if app.promote.others.loaded && app.promote.others.prs.is_empty() {
        ui.weak("No recipe pull requests from others.");
        return;
    }
    let ledger = ledger(app).clone();
    let prs = app.promote.others.prs.clone();
    for pr in prs {
        let header = format!("PR #{}  ·  {}  ·  {}  ·  {}", pr.number, pr.title, author(&pr), check_summary(&pr));
        let here: Vec<&String> = pr.recipes.iter().map(|r| &r.id).filter(|id| ledger.recipes.get(*id).is_some_and(|w| w.number == pr.number)).collect();
        egui::CollapsingHeader::new(RichText::new(header).strong()).id_salt(("others-pr", pr.number)).default_open(!here.is_empty()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if pr.draft {
                    theme::badge(ui, "draft", theme::grey());
                }
                if pr.cross_repo {
                    theme::badge(ui, "fork", theme::grey());
                }
                if !pr.can_push() {
                    theme::badge(ui, "can't push", theme::amber())
                        .on_hover_text("Their fork does not allow edits by maintainers. You can bring it in and test it, but not push to it.");
                }
                if !pr.review_decision.is_empty() {
                    theme::badge(ui, super::promote::readable_state(&pr.review_decision), super::promote::state_color(&pr.review_decision));
                }
                ui.hyperlink_to("Open on GitHub", &pr.url);
            });
            for r in &pr.recipes {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&r.id).monospace());
                    ui.label(RichText::new(&r.path).small().weak());
                    if let Some(w) = ledger.recipes.get(&r.id).filter(|w| w.number == pr.number) {
                        let complete = app.completion(&r.id).is_complete();
                        theme::badge(ui, if complete { "tested" } else { "in Development" }, if complete { theme::green() } else { theme::grey() });
                        let push = ui
                            .add_enabled(w.can_push && !app.promote.running(), egui::Button::new(format!("{}  Push to PR #{}", theme::icon::UPLOAD, pr.number)).small())
                            .on_hover_text(format!("Commit {} and its evidence to {} and push", r.path, w.head_branch))
                            .on_disabled_hover_text("Their fork does not allow edits by maintainers, or a push is running.");
                        if push.clicked() {
                            super::promote::start(app, std::slice::from_ref(&r.id));
                        }
                    }
                });
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let again = !here.is_empty();
                let label = if again { "\u{E72C}  Bring in again" } else { "\u{E896}  Bring in" };
                if ui
                    .add_enabled(!app.promote.others.busy(), egui::Button::new(label))
                    .on_hover_text("Copy this pull request's recipes into Recipes\\Development")
                    .clicked()
                {
                    bring_in(app, pr.clone());
                }
                let targets: Vec<Target> = here.iter().map(|id| Target { id: (*id).clone(), items: Vec::new() }).collect();
                if !targets.is_empty() {
                    if ui.button("Test…").on_hover_text("Run the checks and install test").clicked() {
                        crate::workflow::request(app, Request::BatchTests(targets.clone()));
                    }
                    if ui.button("Test and repair…").on_hover_text("Test, and let the agent fix what fails").clicked() {
                        crate::workflow::request(app, Request::BatchRepair(targets));
                    }
                }
            });
        });
        ui.separator();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tests::{fake_app, render};
    use ystudio_core::review::RecipeFile;

    /// A contributor's pull request is brought in from Publish, shows up with
    /// its PR tag, and publishing it pushes to their branch instead of
    /// opening a Studio pull request.
    #[test]
    fn brings_in_a_pull_request_and_publishes_back_to_it() {
        let Ok(git_exe) = ystudio_core::git::git_exe() else { return };
        let (dir, mut app) = fake_app();
        let root = dir.path().to_path_buf();
        let origin = tempfile::tempdir().unwrap();
        let contributor = tempfile::tempdir().unwrap();
        let g = |cwd: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new(&git_exe).args(args).current_dir(cwd).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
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

        let origin_s = origin.path().to_string_lossy().into_owned();
        g(contributor.path(), &["clone", &origin_s, "."]);
        std::fs::create_dir_all(contributor.path().join("Recipes")).unwrap();
        std::fs::write(contributor.path().join("Recipes").join("zoom.yaml"), "id: zoom\nversion: 1\n").unwrap();
        g(contributor.path(), &["-c", "user.name=c", "-c", "user.email=c@example.com", "add", "-A"]);
        g(contributor.path(), &["-c", "user.name=c", "-c", "user.email=c@example.com", "commit", "-m", "Add zoom"]);
        g(contributor.path(), &["push", &origin_s, "HEAD:refs/heads/add-zoom", "HEAD:refs/pull/5/head"]);
        let sha = g(contributor.path(), &["rev-parse", "HEAD"]).trim().to_string();

        app.promote.repo = Some((
            (root.clone(), app.settings.repo_url.clone()),
            Ok(ystudio_core::promote::Repo { remote_url: origin_s.clone(), web_url: "https://github.com/o/r".into(), base: "main".into() }),
            None,
        ));
        app.promote.pull_requests_loaded = true;
        let pr = OthersPr {
            number: 5,
            title: "Add Zoom".into(),
            url: "https://github.com/o/r/pull/5".into(),
            author: "pat".into(),
            head_branch: "add-zoom".into(),
            head_sha: sha,
            head_repo_url: origin_s.clone(),
            cross_repo: false,
            maintainer_can_modify: false,
            draft: false,
            review_decision: "REVIEW_REQUIRED".into(),
            updated_at: String::new(),
            checks: Vec::new(),
            recipes: vec![RecipeFile { path: "Recipes/zoom.yaml".into(), id: "zoom".into() }],
        };
        let locked = OthersPr { number: 6, title: "Locked fork".into(), cross_repo: true, recipes: vec![RecipeFile { path: "Recipes/vlc.yaml".into(), id: "vlc".into() }], ..pr.clone() };
        app.promote.others.prs = vec![pr.clone(), locked];
        app.promote.others.loaded = true;
        app.view = crate::app::View::Promote;
        render(&mut app, "publish-others", 1400, 1000);

        bring_in(&mut app, pr);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.promote.others.busy() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.poll_for_tests();
            poll(&mut app);
        }
        assert!(!app.promote.others.busy(), "{:?}", app.jobs.last().map(|j| j.proc.text()));
        assert_eq!(work_for(&mut app, "zoom").map(|w| w.number), Some(5));
        assert!(app.ws.as_ref().unwrap().development_recipe_path("zoom").is_file());
        app.view = crate::app::View::Promote;
        render(&mut app, "publish-others-brought-in", 1400, 1000);
        app.view = crate::app::View::Home;
        render(&mut app, "home-others", 1400, 900);

        // Publishing it goes back to their branch.
        let dev = app.ws.as_ref().unwrap().development_recipe_path("zoom");
        std::fs::write(&dev, "id: zoom\nversion: 2\n").unwrap();
        crate::views::promote::start(&mut app, &["zoom".to_string()]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.promote.running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.poll_for_tests();
            crate::views::promote::poll(&mut app);
        }
        assert_eq!(app.promote.prompts.len(), 1, "{:?}", app.jobs.last().map(|j| j.proc.text()));
        assert_eq!(app.promote.prompts[0].1.url(), "https://github.com/o/r/pull/5");
        assert!(g(origin.path(), &["show", "add-zoom:Recipes/zoom.yaml"]).contains("version: 2"));
        assert!(g(origin.path(), &["show", "add-zoom:Tests/RecipeEvidence/zoom.json"]).contains("Recipes/zoom.yaml"));
        // No Studio branch was made.
        assert!(!g(origin.path(), &["branch", "--list", "studio/*"]).contains("studio/"));
    }
}
