//! Working on recipe pull requests other people opened in the working
//! repository: list them, bring a pull request's recipes into
//! `Recipes\Development` to test and repair, then push the result back to the
//! contributor's branch with fresh evidence.
//!
//! Nothing here touches the user's checkout or adds remotes: pull requests
//! are fetched by URL into `refs/ystudio/…`, and pushes go from a temporary
//! detached worktree. A push never forces, and is refused when the
//! contributor's branch moved since it was brought in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::process::run_output;
use crate::promote::{
    BRANCH_PREFIX, Evidence, PullCheck, Repo, Worktree, array_field, fetch_branch, gh_output, git, is_server_error, last_line, nested_text,
    parse_checks, repo_slug, run, stage_with_evidence, text_field, web_url,
};
use crate::workspace::Workspace;

/// A recipe file a pull request changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeFile {
    /// Repository path with `/`, e.g. `Recipes/Jetbrains/clion.yaml`.
    pub path: String,
    pub id: String,
}

/// An open pull request that is not the Studio's own and changes recipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OthersPr {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub head_branch: String,
    pub head_sha: String,
    /// `https://host/owner/repo` of the branch: a fork's, or the repository's own.
    pub head_repo_url: String,
    pub cross_repo: bool,
    pub maintainer_can_modify: bool,
    pub draft: bool,
    pub review_decision: String,
    pub updated_at: String,
    pub checks: Vec<PullCheck>,
    pub recipes: Vec<RecipeFile>,
}

impl OthersPr {
    /// Whether the Studio may push to the branch: it lives in the repository
    /// itself, or the contributor allowed edits from maintainers.
    pub fn can_push(&self) -> bool {
        !self.cross_repo || self.maintainer_can_modify
    }
}

const FIELDS: &str = "number,title,url,author,headRefName,headRefOid,headRepository,headRepositoryOwner,isCrossRepository,maintainerCanModify,isDraft,reviewDecision,statusCheckRollup,files,updatedAt";

/// Open pull requests in `repo` that change recipes and are not on a Studio
/// branch. The caller should run this off the UI thread.
pub fn pull_requests(root: &Path, repo: &Repo, gh_exe: &Path) -> Result<Vec<OthersPr>> {
    let args = ["pr", "list", "--repo", repo_slug(repo), "--state", "open", "--limit", "100", "--json", FIELDS];
    let mut out = gh_output(root, gh_exe, &args)?;
    if !out.success && is_server_error(&last_line(&out)) {
        std::thread::sleep(std::time::Duration::from_secs(2));
        out = gh_output(root, gh_exe, &args)?;
    }
    if !out.success {
        bail!("Pull requests from others could not be listed: {}", last_line(&out));
    }
    parse(&out.stdout, repo)
}

/// A recipe the harness would load: `Recipes/…/<id>.yaml`, outside `Recipes/Development`.
fn recipe_file(path: &str) -> Option<RecipeFile> {
    let rest = path.strip_prefix("Recipes/")?;
    if rest.starts_with("Development/") {
        return None;
    }
    let name = rest.rsplit('/').next()?;
    let id = name.strip_suffix(".yaml").or_else(|| name.strip_suffix(".yml"))?;
    crate::recipe::is_valid_id(id).then(|| RecipeFile { path: path.to_string(), id: id.to_string() })
}

fn parse(json: &str, repo: &Repo) -> Result<Vec<OthersPr>> {
    let rows: Value = serde_json::from_str(json).context("reading GitHub's pull request list")?;
    let host = repo.web_url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    let mut prs = Vec::new();
    for row in rows.as_array().ok_or_else(|| anyhow!("GitHub returned an unexpected pull request list"))? {
        let cross_repo = row.get("isCrossRepository").and_then(Value::as_bool).unwrap_or(false);
        let head_branch = text_field(row, "headRefName");
        if !cross_repo && head_branch.starts_with(BRANCH_PREFIX) {
            continue;
        }
        let mut recipes: Vec<RecipeFile> = array_field(row, "files").iter().filter_map(|f| recipe_file(&text_field(f, "path"))).collect();
        recipes.dedup_by(|a, b| a.id == b.id);
        if recipes.is_empty() {
            continue;
        }
        let head_repo_url = if cross_repo {
            format!("{host}/{}/{}", nested_text(row, "headRepositoryOwner", "login"), nested_text(row, "headRepository", "name"))
        } else {
            repo.web_url.clone()
        };
        prs.push(OthersPr {
            number: row.get("number").and_then(Value::as_u64).unwrap_or_default(),
            title: text_field(row, "title"),
            url: text_field(row, "url"),
            author: nested_text(row, "author", "login"),
            head_branch,
            head_sha: text_field(row, "headRefOid"),
            head_repo_url,
            cross_repo,
            maintainer_can_modify: row.get("maintainerCanModify").and_then(Value::as_bool).unwrap_or(false),
            draft: row.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
            review_decision: text_field(row, "reviewDecision"),
            updated_at: text_field(row, "updatedAt"),
            checks: parse_checks(row),
            recipes,
        });
    }
    Ok(prs)
}

/// A Development recipe that came from someone else's pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PrWork {
    /// The repository the pull request is in (its URL as fetched).
    pub repo_url: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub author: String,
    /// Where the branch lives and what it is called; pushes go here.
    pub head_repo_url: String,
    pub head_branch: String,
    /// The branch's commit when the recipe was brought in or last pushed.
    pub head_sha: String,
    /// The recipe's path in the pull request.
    pub path: String,
    pub can_push: bool,
}

/// Which Development recipes came from pull requests, by recipe id. Kept in
/// `<harness artifacts>\_studio\pr-work.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PrLedger {
    pub recipes: BTreeMap<String, PrWork>,
}

impl PrLedger {
    pub fn path(ws: &Workspace) -> PathBuf {
        ws.layout.harness_artifacts.join(r"_studio\pr-work.json")
    }

    pub fn load(ws: &Workspace) -> Self {
        crate::read_text(&Self::path(ws)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, ws: &Workspace) -> Result<()> {
        let path = Self::path(ws);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, serde_json::to_string_pretty(self)? + "\n").with_context(|| format!("writing {}", path.display()))
    }

    /// Entries whose Development copy is gone (published, deleted or retired).
    pub fn prune(&mut self, ws: &Workspace) -> bool {
        let before = self.recipes.len();
        self.recipes.retain(|id, _| ws.development_recipe_path(id).is_file());
        before != self.recipes.len()
    }
}

/// What bringing one recipe in did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub id: String,
    /// False when the pull request deletes the recipe: nothing to work on.
    pub imported: bool,
    /// Where an existing, different Development copy was moved first.
    pub backup: Option<PathBuf>,
}

/// Recipes of `pr` that already have a Development copy, which bringing the
/// pull request in would move aside.
pub fn existing_copies(ws: &Workspace, pr: &OthersPr) -> Vec<String> {
    pr.recipes.iter().filter(|r| ws.development_recipe_path(&r.id).is_file()).map(|r| r.id.clone()).collect()
}

/// Fetches pull request `pr` from `repo` and writes each recipe it changes to
/// `Recipes\Development`, as git would check it out (smudge filters applied).
/// A different Development copy already there is moved to
/// `Artifacts\PrWork\<id>-mine-<stamp>.yaml` first. Records each recipe in
/// the [`PrLedger`]. The caller should run this off the UI thread.
pub fn checkout(ws: &Workspace, repo: &Repo, pr: &OthersPr, log: &mut dyn FnMut(&str)) -> Result<Vec<Imported>> {
    ws.ensure_writable("bring a pull request into")?;
    let git_exe = crate::git::git_exe()?;
    let root = &ws.root;
    let pull_ref = format!("refs/ystudio/{}/pull/{}", repo.ref_slug(), pr.number);
    run(&git_exe, root, &["fetch", "--no-tags", &repo.remote_url, &format!("+refs/pull/{}/head:{pull_ref}", pr.number)], log)?;
    let sha = run(&git_exe, root, &["rev-parse", &pull_ref], &mut |_| {})?.trim().to_string();
    if !pr.head_sha.is_empty() && sha != pr.head_sha {
        log(&format!("PR #{} moved on since the list was read; bringing in its latest commit {}.", pr.number, short(&sha)));
    }
    let stamp = crate::promote::iso_utc(std::time::SystemTime::now()).replace([':', '-'], "");
    let mut ledger = PrLedger::load(ws);
    let mut imported = Vec::new();
    for file in &pr.recipes {
        let path_arg = format!("--path={}", file.path);
        let out = run_output(&git(&git_exe, root, &["cat-file", "--filters", &path_arg, &format!("{sha}:{}", file.path)]))?;
        if !out.success {
            log(&format!("{}: PR #{} deletes this recipe; there is nothing to bring in.", file.id, pr.number));
            imported.push(Imported { id: file.id.clone(), imported: false, backup: None });
            continue;
        }
        let dest = ws.development_recipe_path(&file.id);
        let mut backup = None;
        if dest.is_file() && crate::read_text(&dest).ok().as_deref() != Some(out.stdout.as_str()) {
            let dir = ws.layout.artifacts.join("PrWork");
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            let to = dir.join(format!("{}-mine-{stamp}.yaml", file.id));
            std::fs::rename(&dest, &to).with_context(|| format!("moving {} aside", dest.display()))?;
            log(&format!("{}: moved your Development copy to {}.", file.id, to.display()));
            backup = Some(to);
        }
        std::fs::create_dir_all(dest.parent().unwrap_or(root)).ok();
        std::fs::write(&dest, out.stdout.as_bytes()).with_context(|| format!("writing {}", dest.display()))?;
        log(&format!("{}: brought in from PR #{} ({}).", file.id, pr.number, file.path));
        ledger.recipes.insert(
            file.id.clone(),
            PrWork {
                repo_url: repo.remote_url.clone(),
                number: pr.number,
                url: pr.url.clone(),
                title: pr.title.clone(),
                author: pr.author.clone(),
                head_repo_url: pr.head_repo_url.clone(),
                head_branch: pr.head_branch.clone(),
                head_sha: sha.clone(),
                path: file.path.clone(),
                can_push: pr.can_push(),
            },
        );
        imported.push(Imported { id: file.id.clone(), imported: true, backup });
    }
    ledger.save(ws)?;
    Ok(imported)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// Commits Development recipe `id` and its evidence to the contributor's
/// branch recorded in the [`PrLedger`] and pushes it (never forcing). Refuses
/// when the branch moved since the recipe was brought in, so their newer
/// commits are never overwritten. Returns the new head commit. The caller
/// should run this off the UI thread.
pub fn push(ws: &Workspace, id: &str, evidence: &Evidence, log: &mut dyn FnMut(&str)) -> Result<String> {
    ws.ensure_writable("push to a pull request from")?;
    let mut ledger = PrLedger::load(ws);
    let work = ledger.recipes.get(id).cloned().ok_or_else(|| anyhow!("{id} did not come from a pull request."))?;
    if !work.can_push {
        bail!(
            "PR #{} is on {}'s fork and does not allow edits from maintainers. Ask them to tick \"Allow edits by maintainers\", then bring it in again.",
            work.number,
            work.author
        );
    }
    let source = ws.development_recipe_path(id);
    if !source.is_file() {
        bail!("{} is missing.", source.display());
    }
    let git_exe = crate::git::git_exe()?;
    let root = &ws.root;
    let head = Repo {
        remote_url: work.head_repo_url.clone(),
        web_url: web_url(&work.head_repo_url).unwrap_or_else(|| work.head_repo_url.clone()),
        base: work.head_branch.clone(),
    };
    let tracking = fetch_branch(&git_exe, root, &head, &work.head_branch, log)?;
    let current = run(&git_exe, root, &["rev-parse", &tracking], &mut |_| {})?.trim().to_string();
    if current != work.head_sha {
        bail!(
            "PR #{} has new commits ({} → {}) since {id} was brought in. Bring it in again to work on the latest version; your changes were not pushed.",
            work.number,
            short(&work.head_sha),
            short(&current)
        );
    }

    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("ystudio-prwork-{}-{stamp}", work.number));
    let dir_s = dir.to_string_lossy().into_owned();
    run(&git_exe, root, &["worktree", "add", "--force", "--detach", &dir_s, &current], log)?;
    let _cleanup = Worktree { git: &git_exe, repo: root, dir: dir.clone(), branch: String::new() };

    let (evidence_rel, evidence) = stage_with_evidence(&git_exe, &dir, &source, &work.path, id, evidence, log)?;
    if run_output(&git(&git_exe, &dir, &["diff", "--cached", "--quiet"]))?.success {
        bail!("{} and {evidence_rel} are already identical on PR #{}; there is nothing to push.", work.path, work.number);
    }
    let title = format!("Update {id} from Yardstick Development Studio");
    let body = format!("{}\n\nEvidence: {evidence_rel}.", evidence.summary());
    run(&git_exe, &dir, &["commit", "-m", &title, "-m", &body], log)?;
    run(&git_exe, &dir, &["push", &work.head_repo_url, &format!("HEAD:refs/heads/{}", work.head_branch)], log)?;
    let new_head = run(&git_exe, &dir, &["rev-parse", "HEAD"], &mut |_| {})?.trim().to_string();
    // Every recipe from this pull request now builds on the new commit.
    for w in ledger.recipes.values_mut().filter(|w| w.repo_url == work.repo_url && w.number == work.number) {
        w.head_sha = new_head.clone();
    }
    ledger.save(ws)?;
    log(&format!("Pushed {id} to PR #{} ({}).", work.number, short(&new_head)));
    Ok(new_head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::Completion;
    use crate::workspace::fake_workspace;

    fn repo() -> Repo {
        Repo { remote_url: "https://github.com/o/r".into(), web_url: "https://github.com/o/r".into(), base: "main".into() }
    }

    #[test]
    fn lists_recipe_pull_requests_from_others() {
        let json = r#"[
          {"number": 7, "title": "Add Zoom", "url": "https://github.com/o/r/pull/7", "author": {"login": "pat"},
           "headRefName": "zoom", "headRefOid": "abc", "headRepository": {"name": "r"}, "headRepositoryOwner": {"login": "o"},
           "isCrossRepository": false, "maintainerCanModify": false, "isDraft": false, "reviewDecision": "",
           "statusCheckRollup": [{"__typename": "CheckRun", "name": "Recipe evidence", "conclusion": "FAILURE", "status": "COMPLETED"}],
           "files": [{"path": "Recipes/zoom.yaml"}, {"path": "README.md"}]},
          {"number": 8, "title": "Fork", "url": "u8", "author": {"login": "sam"}, "headRefName": "main", "headRefOid": "def",
           "headRepository": {"name": "r-fork"}, "headRepositoryOwner": {"login": "sam"}, "isCrossRepository": true,
           "maintainerCanModify": true, "files": [{"path": "Recipes/Jetbrains/clion.yml"}, {"path": "Recipes/Jetbrains/clion.yml"}]},
          {"number": 9, "title": "Locked fork", "headRefName": "x", "isCrossRepository": true, "maintainerCanModify": false,
           "headRepository": {"name": "r"}, "headRepositoryOwner": {"login": "lee"}, "files": [{"path": "Recipes/vlc.yaml"}]},
          {"number": 10, "title": "Studio's own", "headRefName": "studio/zoom", "files": [{"path": "Recipes/zoom.yaml"}]},
          {"number": 11, "title": "Docs only", "headRefName": "docs", "files": [{"path": "Docs/a.md"}, {"path": "Recipes/Development/x.yaml"}]}
        ]"#;
        let prs = parse(json, &repo()).unwrap();
        assert_eq!(prs.iter().map(|p| p.number).collect::<Vec<_>>(), vec![7, 8, 9]);
        assert_eq!(prs[0].recipes, vec![RecipeFile { path: "Recipes/zoom.yaml".into(), id: "zoom".into() }]);
        assert_eq!((prs[0].author.as_str(), prs[0].head_repo_url.as_str()), ("pat", "https://github.com/o/r"));
        assert_eq!(prs[0].checks[0].state, "FAILURE");
        assert!(prs[0].can_push());
        assert_eq!(prs[1].head_repo_url, "https://github.com/sam/r-fork");
        assert_eq!(prs[1].recipes.len(), 1);
        assert_eq!(prs[1].recipes[0].id, "clion");
        assert!(prs[1].can_push());
        assert!(!prs[2].can_push());
    }

    /// Brings a contributor's pull request in, repairs it, and pushes to their
    /// branch, without touching the user's checkout; then refuses to push over
    /// commits the contributor added meanwhile.
    #[test]
    fn brings_a_pull_request_in_and_pushes_back_to_the_contributor() {
        let Ok(git_exe) = crate::git::git_exe() else { return };
        let dir = fake_workspace(Some("developmentOnly: true\n"));
        let root = dir.path();
        let origin = tempfile::tempdir().unwrap();
        let fork = tempfile::tempdir().unwrap();
        let contributor = tempfile::tempdir().unwrap();
        let g = |cwd: &Path, args: &[&str]| {
            let out = run_output(&git(&git_exe, cwd, args)).unwrap();
            assert!(out.success, "git {args:?}: {}", out.stderr);
            out.stdout
        };
        let ident = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        g(origin.path(), &["init", "--bare", "-b", "main"]);
        g(fork.path(), &["init", "--bare", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "/Recipes/Development/*\n/Icons/*\n/Local/\n/Artifacts/\n").unwrap();
        g(root, &["init", "-b", "main"]);
        g(root, &[&ident[..], &["add", "-A"]].concat());
        g(root, &[&ident[..], &["commit", "-m", "base"]].concat());
        g(root, &["remote", "add", "origin", &origin.path().to_string_lossy()]);
        g(root, &["push", "-u", "origin", "main"]);
        g(root, &["config", "user.name", "Studio Test"]);
        g(root, &["config", "user.email", "studio@example.com"]);

        // The contributor adds a recipe on their fork; GitHub mirrors it as refs/pull/3/head.
        g(contributor.path(), &["clone", &origin.path().to_string_lossy(), "."]);
        std::fs::create_dir_all(contributor.path().join("Recipes/Media")).unwrap();
        std::fs::write(contributor.path().join("Recipes/Media/vlc.yaml"), "id: vlc\nversion: 1\n").unwrap();
        g(contributor.path(), &[&ident[..], &["add", "-A"]].concat());
        g(contributor.path(), &[&ident[..], &["commit", "-m", "Add vlc"]].concat());
        g(contributor.path(), &["push", &fork.path().to_string_lossy(), "HEAD:refs/heads/add-vlc"]);
        g(contributor.path(), &["push", &origin.path().to_string_lossy(), "HEAD:refs/pull/3/head"]);
        let sha = g(contributor.path(), &["rev-parse", "HEAD"]).trim().to_string();

        let ws = Workspace::open(root, &[], &[]).unwrap();
        // The user already has their own vlc draft; it is moved aside, not lost.
        std::fs::write(ws.development_recipe_path("vlc"), "id: vlc\nmine: true\n").unwrap();
        let repo = Repo { remote_url: origin.path().to_string_lossy().into_owned(), web_url: "https://github.com/o/r".into(), base: "main".into() };
        let pr = OthersPr {
            number: 3,
            title: "Add vlc".into(),
            url: "https://github.com/o/r/pull/3".into(),
            author: "sam".into(),
            head_branch: "add-vlc".into(),
            head_sha: sha.clone(),
            head_repo_url: fork.path().to_string_lossy().into_owned(),
            cross_repo: true,
            maintainer_can_modify: true,
            draft: false,
            review_decision: String::new(),
            updated_at: String::new(),
            checks: Vec::new(),
            recipes: vec![RecipeFile { path: "Recipes/Media/vlc.yaml".into(), id: "vlc".into() }],
        };
        assert_eq!(existing_copies(&ws, &pr), vec!["vlc".to_string()]);
        let mut log = Vec::new();
        let imported = checkout(&ws, &repo, &pr, &mut |l| log.push(l.to_string())).unwrap();
        assert!(imported[0].imported);
        let backup = imported[0].backup.clone().expect("the user's draft is kept");
        assert!(std::fs::read_to_string(backup).unwrap().contains("mine: true"));
        // As a checkout writes it (core.autocrlf may add CRs).
        assert_eq!(std::fs::read_to_string(ws.development_recipe_path("vlc")).unwrap().replace("\r\n", "\n"), "id: vlc\nversion: 1\n");
        assert_eq!(PrLedger::load(&ws).recipes["vlc"].head_sha, sha);

        // The repair is pushed to the fork's branch, at the recipe's own path.
        std::fs::write(ws.development_recipe_path("vlc"), "id: vlc\nversion: 2\n").unwrap();
        let evidence = Evidence::new("vlc", &Completion::NotValidated, None, None);
        let head = push(&ws, "vlc", &evidence, &mut |l| log.push(l.to_string())).unwrap();
        assert_eq!(g(fork.path(), &["rev-parse", "add-vlc"]).trim(), head);
        assert_eq!(g(fork.path(), &["show", "add-vlc:Recipes/Media/vlc.yaml"]), "id: vlc\nversion: 2\n");
        let json: serde_json::Value = serde_json::from_str(&g(fork.path(), &["show", "add-vlc:Tests/RecipeEvidence/vlc.json"])).unwrap();
        assert_eq!(json["recipePath"], "Recipes/Media/vlc.yaml");
        assert_eq!(g(fork.path(), &["rev-list", "--count", &format!("{sha}..add-vlc")]).trim(), "1");
        assert_eq!(PrLedger::load(&ws).recipes["vlc"].head_sha, head);
        // Nothing changed: refused.
        assert!(format!("{:#}", push(&ws, "vlc", &evidence, &mut |_| {}).unwrap_err()).contains("nothing to push"));

        // The contributor pushes again: the Studio will not overwrite it.
        g(contributor.path(), &["fetch", &fork.path().to_string_lossy(), "add-vlc"]);
        g(contributor.path(), &["reset", "--hard", "FETCH_HEAD"]);
        std::fs::write(contributor.path().join("Recipes/Media/vlc.yaml"), "id: vlc\nversion: 3\n").unwrap();
        g(contributor.path(), &[&ident[..], &["commit", "-am", "Bump"]].concat());
        g(contributor.path(), &["push", &fork.path().to_string_lossy(), "HEAD:refs/heads/add-vlc"]);
        std::fs::write(ws.development_recipe_path("vlc"), "id: vlc\nversion: 4\n").unwrap();
        let err = format!("{:#}", push(&ws, "vlc", &evidence, &mut |_| {}).unwrap_err());
        assert!(err.contains("new commits"), "{err}");
        assert!(g(fork.path(), &["show", "add-vlc:Recipes/Media/vlc.yaml"]).contains("version: 3"));

        // A fork that does not allow maintainer edits is refused before any git work.
        let mut ledger = PrLedger::load(&ws);
        ledger.recipes.get_mut("vlc").unwrap().can_push = false;
        ledger.save(&ws).unwrap();
        assert!(format!("{:#}", push(&ws, "vlc", &evidence, &mut |_| {}).unwrap_err()).contains("Allow edits by maintainers"));

        // The user's checkout, branches and remotes are as they were.
        assert_eq!(g(root, &["branch", "--format=%(refname:short)"]).trim(), "main");
        assert_eq!(g(root, &["remote"]).trim(), "origin");
        assert!(g(root, &["status", "--porcelain"]).trim().is_empty());
        assert_eq!(g(root, &["worktree", "list"]).lines().count(), 1);

        // Once the Development copy is gone, the ledger forgets it.
        std::fs::remove_file(ws.development_recipe_path("vlc")).unwrap();
        let mut ledger = PrLedger::load(&ws);
        assert!(ledger.prune(&ws) && ledger.recipes.is_empty());
    }
}
