# yds-cli

`yds-cli` runs the Studio's recipe checks from a terminal, so a person or an agent (Claude Code,
Copilot CLI, Codex) can take a recipe from a draft to a pull request without the window:

```powershell
yds-cli develop discord          # only for a shipped recipe: copy it to Recipes\Development
# ... edit Recipes\Development\discord.yaml ...
yds-cli test discord             # lint, schema, lab download and package, dry run
yds-cli test discord --live      # the same, then the live install test (UAC prompt)
yds-cli publish discord          # pull request with the test evidence
yds-cli tenant discord           # optional: upload it to the Intune tenant as a test app
```

The installer puts `yds-cli.exe` beside the Studio and adds its folder to the system `PATH`, so it
works in any new terminal. It shares `ystudio-core` with the Studio: the same harness commands, the
same rules for what counts as a pass, the same validation record and the same Publish. The Studio
can stay open: it picks up runs and validations made from the command line when its window is
next focused.

## Commands

| Command | What it does |
| --- | --- |
| `status [<id>]` | Without an id: the workspace, where live tests run, and each development recipe's validation. With one: the recipe's file, lint counts, validation and latest install test. |
| `develop <id>` | Copies a shipped recipe to `Recipes\Development\<id>.yaml`, which overrides the shipped one while it is worked on. Only development recipes are published. |
| `lint <id>` | The Studio's lint (the same rules as the Design and YAML tabs). |
| `test <id>` | The safe checks in order, stopping at the first failure: Studio lint, `Test-RecipeSchema.ps1`, `Invoke-RecipeLab.ps1` download and package, and the dry run (`-WhatIf -NoElevate -DiscardInstaller`). Nothing is installed. |
| `test <id> --live` | The safe checks, then the live install test. A pass is recorded as the recipe's validation. |
| `publish <id>` | Opens the recipe's pull request (or adds a commit to its open one) with `Tests/RecipeEvidence/<id>.json`, to the Studio's working repository. |
| `tenant <id>` | The Studio's optional *Run on tenant*: the read-only connection check, then a real Yardstick run that uploads the recipe as `YDS TEST - <name>`. |

The recipe is the development copy when there is one, otherwise the shipped recipe.

### Options

| Option | Commands | Meaning |
| --- | --- | --- |
| `--live` | `test` | Also run the live install test. |
| `--vm` | `test` | Run the live test in the test VM (it must be built and ready). |
| `--this-computer` | `test` | Run the live test on this computer. |
| `--from <step>` | `test` | Start at `lint`, `schema`, `download`, `package`, `dry-run` or `live` (`--from live` implies `--live`). |
| `--force-reupload` | `tenant` | Upload even if Intune already has this version of the test app. |
| `--workspace <dir>` | all | The Yardstick development clone. Default: the current folder if it is one, else the workspace the Studio opens. |
| `--json` | all | Print one JSON object on stdout when done; progress goes to stderr. |

Without `--vm` or `--this-computer`, a live test goes where the Studio's settings send it: the test
VM when *Settings → Test machine* prefers it and it is ready, otherwise this computer.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Passed (or the command had nothing to judge). |
| 1 | A check failed, or the recipe is not validated for `publish` or `tenant`. The recipe needs work. |
| 2 | Could not run, or a check failed because of this computer rather than the recipe: bad usage, no workspace, the UAC prompt was declined, the test VM is not ready, the tenant is not set up, another installation was in progress (MSI 1618), or a build tool the recipe declares that Yardstick could not get (the summary starts `Build machine:`). Not a verdict on the recipe. |

## What needs a person

The command line keeps the Studio's consent rules:

- **A live install test asks for UAC approval every time.** `yds-cli` starts its own elevated
  worker (the same one the Studio uses), and Windows shows the prompt for *Yardstick Development
  Studio command line*. Approving it is the consent for that one test; declining exits with code 2.
  A recipe installed for the signed-in user (`installExperience: user`) on this computer needs no
  elevation, so instead it asks you to type `yes`, and refuses when no one is at the terminal:
  test such recipes in the VM.
- **`publish` and `tenant` need a validated recipe.** They run only for a development recipe that
  passed its live install test and is unchanged since. Merging the pull request still needs a
  person's approving review, and Yardstick's *Recipe evidence* check verifies the evidence.
- **`tenant` needs tenant validation turned on** in the Studio (*Settings → Tenant validation*) with
  the clone connected. It follows the settings' *after the run* choice; a removal the settings want
  asked about is left for the Studio's Test tab.

## For agents

Use `--json` and read the exit code. A typical loop:

1. `yds-cli test <id> --json`; on exit 1, read `steps[].summary` (and `lint`) to see what failed,
   fix the recipe, and run it again. Exit 2 is the environment, not the recipe: report it.
2. When the safe checks pass, `yds-cli test <id> --live --from live --json`. The person approves
   the UAC prompt. On exit 1, the summary names the failing phases; the full evidence is in the run
   folder under `Artifacts\RecipeHarness\_install-tests`.
3. `yds-cli publish <id> --json` returns the pull request's `url`.

The `test` result looks like:

```json
{
  "id": "discord",
  "passed": false,
  "blocked": false,
  "steps": [
    { "step": "lint", "passed": true, "warning": false, "blocked": false, "summary": "Studio lint: passed" },
    { "step": "live", "passed": false, "warning": false, "blocked": false,
      "summary": "Install test (LIVE): overall Fail: PostInstallDetect Fail (...)" }
  ],
  "lint": [],
  "validation": { "state": "not-validated" }
}
```

`validation.state` is `validated`, `changed-since-validation` or `not-validated`.
