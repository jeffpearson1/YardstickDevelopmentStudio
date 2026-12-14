//! `yds-cli`: Yardstick Development Studio from the command line, so a person or
//! an agent can lint a recipe, run the Studio's checks and its live install
//! test, and record the validation that Publish needs, without the window.
//!
//! It shares `ystudio-core` with the Studio: the same harness commands, the
//! same evidence rules and the same validation ledger. A live test asks for
//! its own UAC prompt, which is the user's consent for that one test.

mod publish;
mod tenant;
mod test;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use serde_json::json;
use ystudio_core::settings::Settings;
use ystudio_core::validation::{Completion, Ledger};
use ystudio_core::workspace::{Workspace, is_yardstick_root};
use ystudio_core::{pipeline, results};

/// Passed, or nothing to report.
pub const OK: u8 = 0;
/// A check failed: the recipe needs work.
pub const FAILED: u8 = 1;
/// The command could not run: bad usage, no workspace, the UAC prompt declined,
/// or the test machine is not ready. Not a verdict on the recipe.
pub const BLOCKED: u8 = 2;

const USAGE: &str = "\
yds-cli - Yardstick Development Studio from the command line

Usage:
  yds-cli status [<id>]           The workspace, or one recipe's lint and validation
  yds-cli develop <id>            Copy a shipped recipe to Recipes\\Development to edit it
  yds-cli lint <id>               The Studio's lint of the recipe (the development
                                  copy when there is one)
  yds-cli test <id> [options]     Lint, schema, lab download and package, dry run;
                                  with --live, then the live install test
  yds-cli publish <id>            Open or update the recipe's pull request with its
                                  test evidence (only once validated, unchanged)
  yds-cli tenant <id> [--force-reupload]
                                  Upload the validated recipe to the Intune tenant
                                  as a test app (tenant validation must be on)

Test options:
  --live              Also run the live install test (asks for UAC approval)
  --vm                Run the live test in the test VM (the default when the
                      Studio's settings prefer it and the VM is ready)
  --this-computer     Run the live test on this computer
  --from <step>       Start at lint, schema, download, package, dry-run or live

Options:
  --workspace <dir>   The Yardstick development clone (default: the current
                      folder if it is one, else the Studio's open workspace)
  --json              Print one JSON object on stdout; progress goes to stderr
  -h, --help          This help
  -V, --version       The version

Exit codes: 0 passed, 1 a check failed, 2 could not run (usage, workspace,
UAC declined, test machine not ready).
";

/// Where progress goes: stdout for people, stderr when stdout carries JSON.
pub struct Out {
    pub json: bool,
}

impl Out {
    pub fn line(&self, text: &str) {
        if self.json {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }

    pub fn result(&self, value: serde_json::Value) {
        if self.json {
            println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Args {
    command: String,
    id: Option<String>,
    workspace: Option<PathBuf>,
    json: bool,
    live: bool,
    vm: Option<bool>,
    from: Option<pipeline::Step>,
    force_reupload: bool,
    help: bool,
    version: bool,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut parsed = Args::default();
    let mut positional = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" if positional.is_empty() || arg != "help" => parsed.help = true,
            "-V" | "--version" => parsed.version = true,
            "--json" => parsed.json = true,
            "--live" => parsed.live = true,
            "--vm" => parsed.vm = Some(true),
            "--this-computer" => parsed.vm = Some(false),
            "--force-reupload" => parsed.force_reupload = true,
            "--workspace" => parsed.workspace = Some(PathBuf::from(it.next().context("--workspace needs a folder")?)),
            "--from" => {
                let name = it.next().context("--from needs a step")?;
                let step = pipeline::Step::ALL.into_iter().find(|s| s.key().eq_ignore_ascii_case(name));
                parsed.from = Some(step.with_context(|| format!("Unknown step '{name}'. Use lint, schema, download, package, dry-run or live."))?);
            }
            flag if flag.starts_with('-') => bail!("Unknown option '{flag}'. See yds-cli --help."),
            _ => positional.push(arg.clone()),
        }
    }
    let mut positional = positional.into_iter();
    parsed.command = positional.next().unwrap_or_default();
    parsed.id = positional.next();
    if let Some(extra) = positional.next() {
        bail!("Unexpected argument '{extra}'. See yds-cli --help.");
    }
    if parsed.from == Some(pipeline::Step::Live) {
        parsed.live = true;
    }
    Ok(parsed)
}

/// The workspace: `--workspace`, else the current folder if it is a Yardstick
/// clone, else the one the Studio opens at start.
fn workspace(explicit: Option<&Path>, settings: &Settings) -> Result<Workspace> {
    let cwd = std::env::current_dir().ok().filter(|d| is_yardstick_root(d));
    let root = explicit
        .map(Path::to_path_buf)
        .or(cwd)
        .or_else(|| settings.workspace.clone())
        // As the Studio does at start: the development clone beside production.
        .or_else(|| settings.primary_production().and_then(|p| ystudio_core::workspace::discover_default(p)))
        .context("No workspace: run yds-cli inside a Yardstick development clone, or pass --workspace <dir>.")?;
    let ws = Workspace::open(&root, &settings.production_paths, &settings.trusted_dev_paths)?;
    ws.ensure_writable("test recipes")?;
    Ok(ws)
}

/// The recipe a command works on, with its id checked.
fn recipe(ws: &Workspace, id: Option<&str>) -> Result<(String, PathBuf)> {
    let id = id.context("Name a recipe id, for example: yds-cli test 7zip")?.trim().to_ascii_lowercase();
    if !ystudio_core::recipe::is_valid_id(&id) {
        bail!("'{id}' is not a recipe id (lower-case letters, digits, '.', '_' and '-').");
    }
    let path = pipeline::recipe_path(ws, &id).with_context(|| format!("No recipe '{id}' in {}.", ws.root.display()))?;
    Ok((id, path))
}

pub fn completion_json(completion: &Completion) -> serde_json::Value {
    match completion {
        Completion::NotValidated => json!({ "state": "not-validated" }),
        Completion::Complete(r) => json!({ "state": "validated", "tested": r.tested, "warnings": r.warnings, "run": r.summary_dir }),
        Completion::Changed(r) => json!({ "state": "changed-since-validation", "tested": r.tested, "run": r.summary_dir }),
    }
}

pub fn completion_text(completion: &Completion) -> String {
    match completion {
        Completion::NotValidated => "not validated: no live install test has passed".into(),
        Completion::Complete(r) => format!("validated by the live install test of {}{}", r.tested, if r.warnings { " (with warnings)" } else { "" }),
        Completion::Changed(r) => format!("changed since its live install test of {} passed; test it again", r.tested),
    }
}

fn status(out: &Out, ws: &Workspace, id: Option<&str>) -> Result<u8> {
    let ledger = Ledger::load(&ws.layout.harness_artifacts);
    let Some(_) = id else {
        let ids: Vec<String> = std::fs::read_dir(&ws.layout.development_recipes)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("yaml")))
            .map(|p| ystudio_core::harness::recipe_id(&p))
            .collect();
        let rows: Vec<(String, Completion)> = ids.iter().map(|id| (id.clone(), ledger.completion(id, &ws.development_recipe_path(id)))).collect();
        out.line(&format!("Workspace: {} ({:?})", ws.root.display(), ws.kind));
        out.line(&format!("Live tests: {}", test::default_target_text()));
        out.line(&format!("Development recipes: {}", rows.len()));
        for (id, completion) in &rows {
            out.line(&format!("  {id}: {}", completion_text(completion)));
        }
        out.result(json!({
            "workspace": ws.root,
            "liveTests": test::default_target_text(),
            "recipes": rows.iter().map(|(id, c)| json!({ "id": id, "validation": completion_json(c) })).collect::<Vec<_>>(),
        }));
        return Ok(OK);
    };
    let (id, path) = recipe(ws, id)?;
    let text = ystudio_core::read_text(&path)?;
    let diagnostics = pipeline::lint(ws, &text, &id);
    let count = |s| ystudio_core::lint::count(&diagnostics, s);
    let (errors, warnings) = (count(ystudio_core::lint::Severity::Error), count(ystudio_core::lint::Severity::Warning));
    let completion = ledger.completion(&id, &path);
    let latest = results::list_install_runs(&ws.layout.harness_artifacts)
        .into_iter()
        .find_map(|run| run.summary.as_ref()?.results.iter().find(|r| r.id.eq_ignore_ascii_case(&id)).map(|r| (run.timestamp.clone(), run.dir.clone(), r.verdict(), r.problems())));
    out.line(&format!("{id}: {}", path.display()));
    out.line(&format!("  Lint: {errors} error(s), {warnings} warning(s)"));
    out.line(&format!("  Validation: {}", completion_text(&completion)));
    if let Some((when, _, verdict, problems)) = &latest {
        out.line(&format!("  Latest install test: {when}: {} ({problems})", verdict.label()));
    }
    out.result(json!({
        "id": id,
        "path": path,
        "development": ystudio_core::same_path(&path, &ws.development_recipe_path(&id)),
        "lint": { "errors": errors, "warnings": warnings },
        "validation": completion_json(&completion),
        "latestInstallTest": latest.map(|(when, dir, verdict, problems)| json!({ "timestamp": when, "run": dir, "verdict": verdict.label(), "problems": problems })),
    }));
    Ok(OK)
}

fn lint(out: &Out, ws: &Workspace, id: Option<&str>) -> Result<u8> {
    let (id, path) = recipe(ws, id)?;
    let text = ystudio_core::read_text(&path)?;
    let diagnostics = pipeline::lint(ws, &text, &id);
    for d in &diagnostics {
        out.line(&test::diagnostic_line(d));
    }
    let passed = pipeline::lint_passes(&diagnostics);
    out.line(&format!("{id}: lint {}", if passed { "passed" } else { "failed" }));
    out.result(json!({ "id": id, "passed": passed, "diagnostics": test::diagnostics_json(&diagnostics) }));
    Ok(if passed { OK } else { FAILED })
}

/// Copies a shipped recipe into `Recipes\Development` under the same id, where
/// it overrides the shipped one while it is worked on, tested and published.
fn develop(out: &Out, ws: &Workspace, id: Option<&str>) -> Result<u8> {
    let (id, path) = recipe(ws, id)?;
    let development = ws.development_recipe_path(&id);
    if ystudio_core::same_path(&path, &development) {
        out.line(&format!("{id} is already in development: {}", development.display()));
    } else {
        ws.copy_to_development(&path, &id, &id)?;
        out.line(&format!("Copied {} to {}. Edit that copy; the shipped recipe is unchanged.", path.display(), development.display()));
    }
    out.result(json!({ "id": id, "path": development }));
    Ok(OK)
}

fn run(args: &[String]) -> Result<u8> {
    let args = parse(args)?;
    if args.version {
        println!("yds-cli {}", env!("CARGO_PKG_VERSION"));
        return Ok(OK);
    }
    if args.help || args.command.is_empty() {
        print!("{USAGE}");
        return Ok(if args.help { OK } else { BLOCKED });
    }
    let out = Out { json: args.json };
    let settings = Settings::load();
    let ws = workspace(args.workspace.as_deref(), &settings)?;
    match args.command.as_str() {
        "status" => status(&out, &ws, args.id.as_deref()),
        "lint" => lint(&out, &ws, args.id.as_deref()),
        "develop" => develop(&out, &ws, args.id.as_deref()),
        "publish" => {
            let (id, _) = recipe(&ws, args.id.as_deref())?;
            publish::run(&out, &ws, &settings, &id)
        }
        "tenant" => {
            let (id, _) = recipe(&ws, args.id.as_deref())?;
            tenant::run(&out, &ws, &settings, &id, args.force_reupload)
        }
        "test" => {
            let (id, path) = recipe(&ws, args.id.as_deref())?;
            let options = test::Options { live: args.live, vm: args.vm, from: args.from.unwrap_or(pipeline::Step::Lint) };
            test::run(&out, &ws, &settings, &id, &path, &options)
        }
        other => bail!("Unknown command '{other}'. See yds-cli --help."),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The hidden elevated worker for live tests; see ystudio_core::elevation.
    if args.first().map(String::as_str) == Some(ystudio_core::elevation::WORKER_ARG) {
        return match ystudio_core::elevation::serve_from_args(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(BLOCKED),
        };
    }
    let code = match run(&args) {
        Ok(code) => code,
        Err(e) => {
            let _ = std::io::stdout().flush();
            eprintln!("yds-cli: {e:#}");
            if args.iter().any(|a| a == "--json") {
                println!("{}", json!({ "error": format!("{e:#}") }));
            }
            BLOCKED
        }
    };
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args> {
        parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_commands_options_and_steps() {
        let a = args(&["test", "discord", "--live", "--vm", "--json", "--workspace", r"C:\ws"]).unwrap();
        assert_eq!((a.command.as_str(), a.id.as_deref(), a.live, a.vm, a.json), ("test", Some("discord"), true, Some(true), true));
        assert_eq!(a.workspace, Some(PathBuf::from(r"C:\ws")));
        assert!(args(&["test", "x", "--from", "live"]).unwrap().live, "starting at the live test asks for it");
        assert_eq!(args(&["test", "x", "--from", "dry-run"]).unwrap().from, Some(pipeline::Step::DryRun));
        assert!(args(&["test", "x", "--from", "nope"]).is_err());
        assert!(args(&["test", "x", "--frobnicate"]).is_err());
        assert!(args(&["test", "x", "y"]).is_err());
        assert!(args(&["--help"]).unwrap().help);
        assert!(!args(&["status", "help"]).unwrap().help, "a recipe may be called help");
    }
}
