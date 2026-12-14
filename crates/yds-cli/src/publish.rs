//! `yds-cli publish`: the Studio's Publish for one recipe. It opens (or adds to)
//! the recipe's pull request with `Tests/RecipeEvidence/<id>.json`, and only
//! for a development recipe that passed its live install test and has not
//! changed since. Merging still needs a person's approving review.

use anyhow::{Context, Result};
use serde_json::json;
use ystudio_core::promote::{self, Evidence, Outcome, Repo};
use ystudio_core::results::{self, InstallRun};
use ystudio_core::settings::{Settings, same_repo};
use ystudio_core::validation::{Completion, Ledger};
use ystudio_core::workspace::Workspace;

use crate::{FAILED, OK, Out};

/// The evidence committed with `id`: from the install test that validated it.
fn evidence(id: &str, completion: &Completion, runs: &[InstallRun]) -> Evidence {
    let has = |run: &&InstallRun| run.summary.as_ref().is_some_and(|s| s.results.iter().any(|r| r.id.eq_ignore_ascii_case(id)));
    let validating = match completion {
        Completion::Complete(r) | Completion::Changed(r) => r.summary_dir.as_ref(),
        Completion::NotValidated => None,
    };
    let run = validating
        .and_then(|dir| runs.iter().find(|run| ystudio_core::same_path(&run.dir, dir)))
        .filter(has)
        .or_else(|| runs.iter().find(has));
    let result = run.and_then(|run| run.summary.as_ref()?.results.iter().find(|r| r.id.eq_ignore_ascii_case(id)));
    // The harness names run folders in local time; the folder's creation time is exact.
    let at = run.and_then(|run| std::fs::metadata(&run.dir).and_then(|m| m.created()).ok());
    Evidence::new(id, completion, result, at)
}

/// The repository pull requests go to: the Studio's working repository.
fn repository(ws: &Workspace, settings: &Settings) -> Result<Repo> {
    match promote::repo(ws) {
        Ok(origin) if same_repo(&origin.remote_url, &settings.repo_url) => Ok(origin),
        _ => Repo::from_url(&settings.repo_url, &ws.root),
    }
}

pub fn run(out: &Out, ws: &Workspace, settings: &Settings, id: &str) -> Result<u8> {
    let path = ws.development_recipe_path(id);
    if !path.is_file() {
        let why = format!("Only a recipe in Recipes\\Development is published, and {id} is not there. Use yds-cli develop {id}, edit it, and test it with --live first.");
        out.line(&why);
        out.result(json!({ "id": id, "published": false, "reason": why }));
        return Ok(FAILED);
    }
    let completion = Ledger::load(&ws.layout.harness_artifacts).completion(id, &path);
    if !completion.is_complete() {
        let why = format!("{id} cannot be published: it is {}. Run yds-cli test {id} --live.", crate::completion_text(&completion));
        out.line(&why);
        out.result(json!({ "id": id, "published": false, "reason": why, "validation": crate::completion_json(&completion) }));
        return Ok(FAILED);
    }
    let runs = results::list_install_runs(&ws.layout.harness_artifacts);
    let evidence = evidence(id, &completion, &runs);
    let repo = repository(ws, settings)?;
    let gh = ystudio_core::process::find_program("gh", &[]);
    // A recipe that already has an open pull request gets a new commit on it.
    let open = match (&gh, repo.is_github()) {
        (Some(gh), true) => promote::pull_requests(&ws.root, &repo, gh).unwrap_or_else(|e| {
            out.line(&format!("warning: could not list open pull requests ({e:#}); opening a new one."));
            Vec::new()
        }),
        _ => Vec::new(),
    };
    let stamp: String = ystudio_core::intake::timestamp().chars().filter(char::is_ascii_digit).collect();
    let group = promote::group(&[id.to_string()], &open, 1, &stamp).into_iter().next().context("no pull request to open")?;
    let plan = promote::plan(ws, id)?;
    out.line(&format!("> Publishing {id} to {} on branch {}", repo.display(), group.branch));
    let outcome = promote::open_group_pull_request(ws, &[(plan, evidence)], &group.branch, &repo, gh.as_deref(), &mut |line| out.line(&format!("    {line}")))?;
    let (kind, existing) = match &outcome {
        Outcome::PullRequest { existing, .. } => ("pull-request", *existing),
        Outcome::Compare { .. } => ("compare", false),
        Outcome::Pushed { .. } => ("pushed", false),
    };
    match &outcome {
        Outcome::PullRequest { url, existing: true } => out.line(&format!("Updated the open pull request: {url}")),
        Outcome::PullRequest { url, .. } => out.line(&format!("Opened a pull request: {url}")),
        Outcome::Compare { url } => out.line(&format!("Pushed the branch; open the pull request here: {url}")),
        Outcome::Pushed { branch, url } => out.line(&format!("Pushed {branch}; open its pull request on the repository's host {url}")),
    }
    out.result(json!({ "id": id, "published": true, "outcome": kind, "existing": existing, "url": outcome.url(), "branch": group.branch }));
    Ok(OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use ystudio_core::results::Verdict;

    /// A development clone with one shipped and one development recipe.
    fn clone() -> (tempfile::TempDir, Workspace) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join("Yardstick.ps1"), "").unwrap();
        std::fs::write(root.join("Yardstick.Project.psd1"), "@{\n}\n").unwrap();
        std::fs::create_dir_all(root.join("Local")).unwrap();
        std::fs::write(root.join(r"Local\preferences.yaml"), "developmentOnly: true\n").unwrap();
        std::fs::create_dir_all(root.join(r"Recipes\Development")).unwrap();
        std::fs::write(root.join(r"Recipes\shipped.yaml"), "id: shipped\n").unwrap();
        std::fs::write(root.join(r"Recipes\Development\app.yaml"), "id: app\n").unwrap();
        let ws = Workspace::open(root, &[], &[]).unwrap();
        (d, ws)
    }

    /// Nothing reaches git unless the recipe is in development and validated as it is now.
    #[test]
    fn publishes_only_a_validated_unchanged_development_recipe() {
        let (_d, ws) = clone();
        let out = Out { json: true };
        let settings = Settings::default();
        assert_eq!(run(&out, &ws, &settings, "shipped").unwrap(), FAILED, "a shipped recipe is not published as is");
        assert_eq!(run(&out, &ws, &settings, "app").unwrap(), FAILED, "not validated");
        let path = ws.development_recipe_path("app");
        let mut ledger = Ledger::load(&ws.layout.harness_artifacts);
        let started = SystemTime::now() + std::time::Duration::from_secs(1);
        assert!(ledger.record("app", &path, started, Verdict::Validated, "t", None).unwrap());
        ledger.save().unwrap();
        std::fs::write(&path, "id: app\nversion: 2\n").unwrap();
        assert_eq!(run(&out, &ws, &settings, "app").unwrap(), FAILED, "changed since it was validated");
    }
}
