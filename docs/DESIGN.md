# Yardstick Development Studio: design

## Goals

1. Make recipe authoring approachable. A guided path takes you from an idea to a validated
   recipe without memorising `fields.md` or the harness scripts.
2. Treat the agent as a first-class author. The repo's `yardstick-recipes` skill can create,
   fix, review and update recipes, and its output feeds straight back into the editor and
   test bench.
3. Make it impossible to damage production by accident. Yardstick deploys to a real Intune
   tenant, so the Studio is structurally unable to write to, test in, or run agents in a
   production folder. The one way the Studio ever reaches a tenant is the optional, off-by-default
   *tenant validation* (see *Safety model*), which runs only from a development clone the user has
   connected and trusted.
4. Be a single self-contained native executable, written in Rust.

## Architecture

```
yardstick-studio.exe, yds-cli.exe
├─ crates/yds-cli        the command line (docs/CLI.md): status, develop, lint, test, publish, tenant
├─ crates/ystudio        GUI (eframe/egui 0.37; wgpu, or a CPU renderer without a GPU)
│   ├─ main.rs           renderer selection, window icon
│   ├─ soft/             winit + softbuffer runner and parallel damage-tracking rasterizer
│   ├─ app.rs            StudioApp: state, job registry, caches, navigation shell, minimum layout size
│   ├─ plugins.rs        the session's plugins: registry, sidebar tab order, page state, work-item locks
│   ├─ highlight.rs      YAML/PowerShell syntax highlighting (egui LayoutJob)
│   ├─ theme.rs          Fluent tokens (light/dark), brand art, fonts, nav items, badges, cards, info bars, accent buttons
│   └─ views/            home (launcher), recipes (+ recipe header and tabs in mod.rs), designer, editor,
│                        testbench, agent (drafts, starting runs), chat (the agent panel), batch (Recipe Builder), icons, runs (History), docs (Help), promote (Publish), settings,
│                        setup (first-run wizard), update, plugins (Settings card, trust prompt), plugin_page (a plugin's tab)
└─ crates/ystudio-core   headless engine; no GUI types; unit tested
    ├─ workspace.rs      open + classify a Yardstick folder, layout from Yardstick.Project.psd1, recipe metadata
    ├─ recipe.rs         ordered YAML document model (key order kept, scripts as literal blocks) + templates
    ├─ fields.rs         field catalogue mirroring Test-RecipeSchema's known fields/enums + skill guidance
    ├─ lint.rs           instant Rust-side checks mirroring the skill's rules
    ├─ harness.rs        builds pwsh invocations of Tests/RecipeHarness/*.ps1 and the shared-content sync
    ├─ promote.rs        publishing by pull request: branch in a temporary worktree, push, gh pr create or compare URL
    ├─ validation.rs     ledger of recipe hashes that passed a live install test ("complete")
    ├─ setup.rs          Install-Yardstick -Status / -DevelopmentOnly -NonInteractive commands and their JSON results
    ├─ tenant.rs         optional tenant validation: the gate every tenant action passes (`ensure_ready`), the
    │                    read-only connection preflight (embedded PowerShell, GET-only, run with `-File` and a JSON
    │                    input), and the command that connects a clone to Intune
    ├─ tenant/run.rs     the run (one Yardstick command, temporary override staged and restored), removal of the
    │                    one test app a run recorded, and the informational `tenant-validated.json` ledger
    ├─ vm.rs             the Hyper-V test VM: its settings, the record of the built VM (`VmState`), which machine a
    │                    live test uses (`default_target`), and a read-only, unelevated check of this computer
    ├─ git.rs            git clone/fetch/pull (ff-only) and ahead/behind status; finds git after a PATH refresh
    ├─ update.rs         self-update: latest GitHub release, SHA-256-verified MSI download, install-and-relaunch helper
    ├─ plugin.rs         plugins: plugin.yaml manifest + validation, zip install/update/uninstall with integrity
    │                    records, work items, hash-bound approvals, step runs (pwsh -File with input/result JSON)
    ├─ results.rs        parses _install-tests/<ts>/summary.json into verdicts and phases
    ├─ pipeline.rs       the checks in order (lint, schema, lab, dry run, live), their harness commands, and
    │                    how a finished step is judged from its exit code and the harness's evidence
    ├─ agent.rs          prompt (guardrails + task), CLI command and model list for Copilot CLI / Claude Code / Codex
    ├─ chat.rs           conversations: one per recipe, turns in the CLI's own saved session, status, saved threads
    ├─ ylog.rs           reading a Yardstick log (YLog.log) with Yardstick's own parser; failures, their kind, evidence
    ├─ intake.rs         request-list readers, quick-scan extraction, recipe matching, Batch persistence
    ├─ icons.rs          multi-source icon search, scoring, dedupe, image clean-up
    ├─ process.rs        child processes with streamed stdout/stderr, cancel (taskkill /T), PATH reload from the registry
    └─ settings.rs       %APPDATA%\YardstickStudio\settings.json
```

Core command builders enforce writable-workspace and explicit-consent requirements.
The GUI owns consent scope, sequential workflows and retry limits, with tests for those
boundaries as well as the core rules.

### Jobs

Every external action runs as a `RunningProcess`: harness steps, agent runs, git clone,
fetch and pull, the shared icon/override sync, and publishing. Reader threads pump stdout and stderr into a channel and wake the egui context.
Git writes progress to stderr, so its specs set `stderr_is_progress` and the console shows
those lines dimmed instead of red.
The UI calls `poll()` each frame. `poll()` returns *whether anything changed*; use
`is_running()` to find out whether the process is still alive. Cancelling kills the whole
process tree with `taskkill /T /F`. A live test running in the elevated worker is a remote
`RunningProcess`: its lines and exit arrive over the worker's pipe, and cancelling it asks
the worker to kill the tree (see *One UAC prompt per run* below). When a job finishes, `StudioApp::on_job_finished`
dispatches on `JobKind`:

- harness jobs reload results and verdicts;
- agent jobs reload the recipe library and open the recipes named in the agent's
  `STUDIO-RECIPES:` line;
- live harness runs that validate a recipe record its hash in the validation ledger;
- publishing runs on a background thread that streams git's output into a remote
  `RunningProcess`; its outcomes become "open in the browser?" prompts;
- batch extraction jobs load the agent's `agent-items.json` into the batch;
- agent jobs started from a batch item record changed recipes, then run that item's test-and-repair
  pipeline before starting the next queued item;
- workflow harness jobs verify fresh matching evidence, advance the stage, or send a recipe failure
  to a repair agent; repair jobs restart the checks from lint;
- plugin step jobs read their `result.json` into the work item's record (or into the catalog
  page); plugin agent jobs record what the agent changed, what stopped it and whether it wrote
  the files the task expects. Both release the work item's lock;
- tenant jobs (`TenantCheck`, `TenantRun`, `TenantRemove`) block every other run through `workflow::busy`. A
  finished run puts the staged overrides back, records the result in the tenant ledger, and, when the user chose
  *Remove it after the run*, opens the removal dialog or starts the removal; a finished removal marks the ledger;
- git fetch/pull jobs refresh the ahead/behind status (a pull also rescans recipes and reloads an
  unedited open recipe); shared-sync jobs rescan icons and re-lint.
- git switch jobs (from the footer's branch menu) do the same as a pull; git push jobs refresh
  the status.

**Branches.** The status bar shows the development workspace's branch and ahead/behind (`⑂ main
↓2 ↑1`, or *not published*). Clicking it opens a menu, like VS Code's, that searches local
branches and remote-only ones, switches (`git switch`, or `switch --track` for a remote branch),
creates (`switch -c` from the current commit), and fetches, pulls (`--ff-only`) and pushes
(`push -u origin <branch>` for an unpublished branch). Switching is refused while any job runs or
the open recipe has unsaved edits, never forces, and warns about uncommitted tracked files;
`Recipes\Development` is git-ignored, so work there stays put. Branch names are validated before
they reach git, so a name can never be read as an option.

**Status bar.** Besides the branch, the status bar carries what no page needs to repeat: the
workspace's kind and path (its menu opens another folder or a recent one, reloads, shows the
folder in Explorer, runs the shared-content sync, and trusts a full install as development),
and, away from the recipe tabs, the open recipe (amber with `●` when it has unsaved edits),
which returns to it. Home therefore shows only what blocks work (production, not set up, no
agent skill) above its three actions and a recipe search.

Plugin work-item stages are written as `Running` before their external process starts. If that
state cannot be saved, nothing runs. When a plugin work root is first opened in a new Studio
session, a persisted `Running` stage without a matching live job is reconciled to `Interrupted`;
completed stages and output files remain intact, and the interrupted stage becomes retryable.
Clearing a stale work-item lock performs the same recovery. Completion-state write failures are
reported instead of being silently discarded.

When a writable workspace opens, and on the library's *Refresh*, the Studio runs `git fetch`
and Yardstick's `Sync-RecipeHarnessSharedContent` (only when `syncSharedContent: true`), each
switchable in Settings. Production folders are never fetched or synced.

Self-update runs outside the job system. Background threads check for and download the
release, and the result is verified before anything is installed. To install, the Studio starts a hidden
Windows PowerShell helper (`update::installer_helper`) and exits. The helper waits for
the Studio's PID to exit, runs `msiexec /i … /passive` elevated (`-Verb RunAs`), and starts
the Studio again with `--updated <exit code> <log>`, which the new process reports in the
status bar.

Several agents run at once, up to Settings' *Agents at once* (`workflow::parallel_agents`, default 3,
at most 8, on every backend). Chat turns, Recipe Builder's authoring agents, repairs and request-list
extraction share these slots (`workflow::agents_running`): a chat message, a Builder app or a repair
waits for a free one, and each conversation has at most one turn running. Work that must run alone
(`workflow::exclusive_busy`: tenant runs, the Test tab's own checks and live tests, a plugin's local
install, an open consent dialog) holds every new agent. Harness runs are always one at a time; every
request joins the one test coordinator rather than replacing it (see *Test and repair* below).

Claude Code runs with `--output-format stream-json --verbose`. `agent_stream::claude_lines`
renders each event as the pump reads it: assistant text as output, thinking as `Stream::Thinking`
(set in from an accent rule), tool calls as one-line `Stream::Tool` summaries, failed tool results,
and a closing line with turns, time and cost. Narration can be hidden per log (*Thinking & tool
calls*) and is left out of `RunningProcess::report_text`, which is what `STUDIO-RECIPES:`,
approval and failure summaries are read from.

The agent chat (`views/chat.rs`) is a panel docked on the right of every page (floating over
the page below 1400 px) where every agent edit to a recipe happens: one conversation per recipe
(see *Conversations* below). Its header is a row of status dots, one per conversation that has
anything to show, ordered by how much it needs the user, with the selected one underlined; under
it the recipe's name links back to the recipe. The transcript shows the user's messages in a
tinted block, the agent's replies as Markdown, edits as file links, checks as a row of chips, and
an open question or live-test consent as an amber card. Fix, Review and Update sit beside *Send*;
evidence from the Test tab or History arrives as a chip and turns *Send* into a Fix. Each recipe
keeps its own draft (`AgentState::focus`), and the last 50 sent prompts are in
`Settings::agent_prompt_history` (the `⋯` menu's *Recent prompts*).

Turns run hands-off. A Fix or Update is tested and repaired automatically, behind the usual
consent dialog when live tests are on. A plain message runs safe checks only if the turn changed
the recipe; if the user wants live tests, the conversation then asks for consent with a card that
opens the consent dialog. Recipe Builder's authoring agents and repair agents are turns of the
same conversations (a repair resumes the session that wrote the recipe), so their dots appear
too. While another agent works, a message waits (*queued*) and starts when it is free.

### Conversations (`chat.rs`)

Every agent edit to a recipe is a turn in that recipe's conversation (`chat::Thread`, keyed by
the recipe id in lower case). A turn is one ordinary agent run; what makes it a conversation is
the CLI's own saved session:

| Backend | First turn | Later turns |
|---------|------------|-------------|
| Claude Code | `--session-id <uuid>` (the Studio picks it) | `--resume <uuid>` |
| Copilot CLI | `--session-id <uuid>` | `--session-id <uuid>` (resumes it) |
| Codex | `exec` without `--ephemeral`; the id is read from its `session id:` header | `exec resume <id>`, sandbox set through `-c sandbox_mode=…` |

The first turn sends the full prompt (guardrails, approvals, task). Later turns send only the next
message with a reminder that the rules still apply, because the session already holds them. Tool
permissions and denials are passed again on every run, so a resumed session never gains a tool.
When there is nothing to resume (another backend was chosen, or the CLI reports no such session,
`chat::session_missing`), a new session starts with the full prompt and a recap of the last twelve
messages.

The guardrails let an agent ask: when it cannot go on without a decision only the user can make,
it ends its report with `STUDIO-QUESTION: <question>`, and the user's reply is the next turn.
`chat::outcome` reads a finished turn into a status, the agent's reply (its standard output
without the `STUDIO-` control lines) and the question.

Status, by how much it needs the user (the order dots are listed in): *needs input* (a question,
an approval, or live-test consent), *failed* (the agent errored, was blocked, or repairs gave up),
*working*, *queued*, *complete*, and *idle*. Threads are saved to
`%APPDATA%\YardstickStudio\chats\<workspace>-<hash>\<key>.json` through a temporary file; a
thread loaded while *working* or *queued* was interrupted by a restart and becomes *idle* with a
note. All of this is in `ystudio-core`, so a command-line front end can share the same
conversations.

Job logs are virtualised (`show_rows`), so egui's label selection cannot span rows that have
scrolled away. `app::job_log` therefore selects whole lines by index: click, drag (scrolling past
the edges) or Shift+click, then Ctrl+C, *Copy N lines* or the context menu. Logs only grow, so
the indices stay valid while output arrives. Read-only text boxes use a `&str` buffer rather
than `interactive(false)`, so their text can still be selected and copied.

Live validation requires all eight validation phases to pass (warnings are allowed).
The result reader recognizes the harness's `PostInstallDetect` and
`PostUninstallDetect` names as well as the older `PostDetect` and `PostUninstall`
names. A run with `-SkipUninstall` remains incomplete even if its overall status
is `Pass`; it has not tested uninstall, post-uninstall detection or residue.

### Batch mode (`intake.rs`)

1. **Read.** The file is converted into `Record`s (title, description, ticket id, requester, and the remaining fields). The format is detected from the extension and the content: ServiceNow exports (`records`/`result` arrays, `number`/`short_description` keys), generic JSON/JSONL/YAML arrays, CSV/TSV with delimiter sniffing, spreadsheets via `calamine`, `docx` paragraphs, HTML with tags stripped, and plain text or email split into blocks. Header guessing handles columns such as "Short description", "Software" and "Product".
2. **Quick scan.** Each record is split into software items: one per product line, bullet, or "X and Y" list. The scan strips request boilerplate ("Intune - Package", "please install", version numbers, licence noise), picks up versions and vendor URLs, and flags records that aren't software (meetings, group or device administration).
3. **Agent extraction (optional).** The batch folder receives `digest.md` (the condensed records), `recipes.md` (the existing recipe ids and names), and `plugins.md` (installed work-item plugins and their declared purpose). The agent writes `agent-items.json`, which replaces the quick-scan items. Each item names Recipe Builder or an installed plugin as its handler; unknown handler ids are rejected back to Recipe Builder. The extract prompt allows writes only inside the batch folder.
4. **Match.** Item names are normalised and compared with recipe ids and display names (`RecipeMeta`), to tell an *Update* or *Already packaged* item from a *New* one. The match also records whether the recipe's `iconFile` exists.
5. **Run.** Selected items are queued. Each one becomes an `AgentTask::Create` or `AgentTask::Update` with the ticket context; if an icon was already saved, the agent is told to use it. Status, changed recipes and the log tail are stored on the item. The batch (`batch.json`) is saved after every change, and Running items are reset to Pending when a batch is loaded again.
   Items routed to a work-item plugin are excluded from recipe authoring and test counts. Sending one creates the plugin item with its ticket and extracted context and marks the source **Delegated**, not done. Plugin automation rolls running, attention, approval and complete states back into that source item. Both surfaces retain exact contextual navigation instead of creating a second request or returning to an unselected list.
6. **Test and repair (`workflow.rs`).** Studio runs Lint, Schema, Download, Package,
   DryRun and optionally Live for each authored Development recipe. A recipe failure is
   returned to an `AgentTask::Fix`, then all checks restart. The default limit is five
   test attempts (the first check plus at most four repairs); environmental blockers,
   cancellation, missing recipes and missing/skipped evidence stop automatic repair.
   The agent itself is still forbidden from running live installs. The environmental
   phrases live in `pipeline::environmental`, shared with `yds-cli`, which reports such a
   failure as blocked (exit 2). They include Yardstick's `Build machine:` error: a build tool
   the recipe declares in `buildTools` that Yardstick could not get. The Test Bench and
   Recipe Builder then show a banner with **Get build tools**, which runs
   `Get-YardstickBuildTool` for that recipe's tools (`harness::get_build_tools`).

   The run is a **test coordinator**: test requests queue in arrival order and the harness
   takes one app at a time, because Windows runs one installation at a time. A recipe that
   fails leaves the harness for a repair agent. Normally the harness waits and retests it
   next. With more than one of *Agents at once* (the default is 3) Recipe Builder researches
   up to that many apps at once, beside any chat turns: `batch::start_next` fills every free agent slot, each finished authoring
   agent hands its recipe to the coordinator (`workflow::enqueue`) and its slot takes the next
   app, and repairs share the slots (a repair waits for a free one). The harness moves on to
   the next queued app while a recipe is repaired, and the repaired recipe rejoins the back of
   the queue. These agents run without the per-agent coordinator prompt, so they do not each
   start subagents. With several agents writing at once, a finished item takes recipes from
   the workspace diff only when they are its own; the others come from its `STUDIO-RECIPES:`
   line. The progress line lists what is testing, waiting, being repaired and researching.

   Live testing is decided per recipe (`TestJob::live`), not per run: a recipe that joins a
   running coordinator (a chat turn, a list run started meanwhile) gets a live test only with the
   consent given for it, never with the consent another request gave for its own recipes. Whether
   a failure goes to a repair agent is per recipe too (`TestJob::repair`).

   In the working list each item shows a status dot instead of a word (the wording is its
   tooltip, and the overview table keeps it as a badge). A conversation about the item's recipe
   that is working, queued or waiting for the user outranks what the list recorded. With the chat
   closed, the status bar shows the dots of conversations that are not idle, up to six (`+N` for the
   rest); a dot opens its conversation.
7. **Retest a batch.** `Test selected batch` gathers every included software item's
   recipe ids, deduplicates them while preserving all ticket associations, and runs
   checks sequentially without editing recipes. Failure stops that recipe, not the
   remaining batch. Each item's `checks` records the outcome, timestamp and harness
   evidence directory and is included in the copied report. Starting a retest invalidates
   earlier outcomes so interrupted checks cannot appear successful.
8. **Repair with agent.** Picks the included items whose recipe exists but has no check
   confirming it for that item. With live checks on, only a passed live test confirms
   (`BatchCheck::live`, or a "Validated" note in batches saved before the flag); with
   them off, passed safe checks do. Items without a recipe are left to *Run agent*.
   Recipes that exist only as shipped recipes are first copied into
   `Recipes\Development` under the same id (`Workspace::copy_to_development`); the
   shipped file is never edited. The selection then runs the same test-and-repair
   pipeline as authoring: each recipe is tested first, so one that now passes is not
   touched, and failures go to `AgentTask::Fix` within the attempt limit.

An item's Done/Failed status comes from the checks of the recipes it currently names; checks
of a recipe a repair replaced are dropped. A live install test that validates a recipe from any
view (`StudioApp::record_validation`) records a passing check on the open working list's
finished items that use it, and an item in another list that still reads Failed shows as
complete once all its recipes are.

Status messages and batch notes carry a one-line summary of a failure
(`RecipeResult::problems`, the lint errors, or the last error line of the output),
capped at 400 characters. The full output and harness evidence still go to the repair
agent.

Live automation requires an explicit dialog listing the applications/recipe ids before
starting. Consent is held only for that run or authoring queue, including bounded repair
retries; selecting the live option is not consent. Automation never uses `-Force` or
`-SkipUninstall` and never promotes or deploys recipes. Existing software can therefore
block full validation without authorizing its removal. Workspace switching and concurrent
agent/test runs are blocked while a pipeline is active.

**One UAC prompt per run (`elevation.rs`).** The consent dialog counts the listed recipes
by context: system-context (the default), user-scope (`installExperience: user`), and not
yet authored (assumed system-context). If any of them may need elevation, *Start* asks for
it once, right away, while the user is at the machine. `Session::launch` runs this same
executable through `ShellExecuteEx` "runas" as `yardstick-studio --elevated-worker <pipe>
<studio pid>`, hidden, so the UAC prompt names Yardstick Development Studio. Safe checks
continue while the prompt is open; a live step that reaches it first waits for the answer.
Each live test is then routed by `harness::runs_elevated`:

- system-context recipes run in the worker, which calls the harness with `-ElevatedChild`.
  The harness is already elevated there, so it does not relaunch itself, and it skips the
  shared-content sync that the unelevated steps already ran;
- user-scope recipes run unelevated as before, with `-NoElevate`, so the harness can never
  raise its own prompt.

The worker's output streams into the normal job console through a remote `RunningProcess`
(`RunningProcess::remote`, fed by a `Feed`). Cancelling a remote job sends the worker a
cancel request, because an unelevated Studio cannot kill an elevated process tree. The
session ends when nothing that could need it is running (no workflow run, request, or
queued batch item), when the user chooses *End elevated session*, or when the Studio exits.
If UAC is declined, or the worker dies, system-context recipes finish as *Blocked* with no
repair attempt, user-scope recipes continue, and *Retry elevation* asks again. A status-bar
badge and a line above the run's progress show the session state; batch items show which
step is running and, once done, whether the live test ran elevated.

The worker accepts six requests over its pipe: run an install test for one recipe
file, build (or rebuild) the test VM, install its Windows updates, move it to another folder, run a live test in it (all under
*Test machine*), or cancel one. For an install test it reopens the workspace with the Studio's production and trusted
folder lists, accepts only `pwsh.exe`/`powershell.exe`, refuses `-Force`, and rebuilds the
command itself through `harness::build`, so the core's production and path refusals still
apply. For a VM build, update or test it checks the request again (`vm::test_input` for a test,
`vm::check_replace_id` for a rebuild's VM id) and
runs the script embedded in its own executable. It never runs a command line it is sent. Two one-way pipes are used because
synchronous reads and writes on a single handle serialise. Both pipes allow one instance
(`FILE_FLAG_FIRST_PIPE_INSTANCE`) and local clients only. The Studio checks the client's
PID against the process it launched. The worker checks the server's PID against its
`<studio pid>` argument, checks that this process is the same executable, and connects with
identification-level QoS so the Studio cannot impersonate the elevated token. Closing the
Studio's end stops the worker and kills any test it is running. Known trade-off: for the
length of the run, recipes the repair agent edits are installed elevated without another
UAC review. The consent dialog says so.

Both extraction and authoring prompts prefer authoritative vendor internet downloads.
Shared-media links are preserved as fallback context, not used as the vendor start page.
`manualDownload: true` is appropriate only when legitimate unattended vendor downloads are
unavailable, with the reason and attempted sources documented by the agent.

### Test machine (`vm.rs`)

Live install tests can run in a Hyper-V Windows 11 virtual machine instead of on the Studio's own
computer, so nothing a recipe installs stays behind. The VM is built once from volume-license media
the user provides (an ISO; the Studio never downloads Windows), kept up to date, and saved as the
`YDS-Clean` checkpoint. Every live test restores that checkpoint first.

- **Settings (`VmSettings`).** The ISO and the edition in it (by image name; default
  `Windows 11 Enterprise`), the VM's name and folder (default
  `%ProgramData%\YardstickStudio\VMs`), processors, memory and disk (Windows 11's minimums are
  enforced: 2, 4 GB, 64 GB), the NAT network (a private `/16`–`/29`; default `192.168.250.0/24`),
  whether to keep a checkpoint after a failed test, and the update reminder (default 7 days). The
  name, folder, disk, network and edition are fixed once the VM is built, so a change cannot
  orphan it.
- **Editions in the ISO (`vm::iso`).** Mounting an ISO needs administrator rights on Windows
  Server, so the card reads the editions straight from the file: UDF from the anchor at sector 256
  to `sources\install.wim` (or `install.esd`; Windows media's ISO 9660 side holds only a readme),
  then the WIM header's XML resource, mapped across the file's extents. The ISO is treated as
  untrusted: every offset is bounds-checked, the folder and XML sizes are capped, and only
  recorded short/long/inline extents are followed. The 64-bit editions fill a dropdown when there
  are several; choosing an ISO that lacks the current edition switches to Enterprise, else its
  first edition. A note says that some Intune policies need Enterprise or Education.
- **The VM record (`VmState`).** `%APPDATA%\YardstickStudio\vm\state.json`, written by the
  Studio from the result an elevated build or maintenance reports: the VM's name and Hyper-V id, its checkpoint and
  when it was taken, and the guest's edition and build. The unelevated Studio cannot ask Hyper-V
  itself (every Hyper-V cmdlet needs administrator rights), so this record is what it shows.
  A record that names another VM than the settings, or has no clean checkpoint, is not ready.
- **Default target.** `default_target` picks the VM when it is ready and *Run live tests in the VM
  once it is ready* is on (the default). With it off, tests run on this computer and the VM is a
  per-run choice.
- **Check this computer.** An embedded script (`vm/check.ps1`, run with `-File` and a JSON input,
  like the tenant preflight) reads, unelevated, whether Hyper-V's service and module are present,
  whether the user is an administrator, processors, free memory, free space on the VM folder's drive,
  the ISO, and whether the NAT network overlaps an address this computer already uses. It never
  calls a Hyper-V cmdlet and changes nothing.

**Building the VM.** *Build the VM…* (offered while no VM is recorded; *Rebuild…* replaces it, below) opens a confirmation that
lists the VM, the edition, the folder and the switch and NAT network it adds, and asks the user
to acknowledge the change to this computer. Confirming starts the elevated session (one UAC
prompt); `views::vm::poll` then sends the worker a `VmBuild` request. A pending or running build
counts as using the session, so it stays open until the build ends; the status-bar badge says
the worker is building the VM.

The worker locks `%ProgramData%\YardstickStudio\Worker` to SYSTEM and Administrators
(`vm::secure_dir`: owner Administrators, inheritance removed, applied to what is already there),
writes the embedded `vm/build.ps1` and its input into a per-job folder there, runs it with
Windows PowerShell 5.1 (the DISM cmdlets are unreliable in PowerShell 7), and deletes the folder
when it ends. An unelevated process therefore cannot swap the script between writing and running.
The script:

1. creates the internal switch (gateway: the network's first address on the host adapter) and
   the `NetNat` for the configured prefix, if missing; any other switch or NAT is left alone, and
   a non-internal switch of the same name is refused;
2. mounts the ISO read-only, picks the image named in the settings (one it does not have is
   refused with the editions it found; a non-x64 one is refused too), creates the dynamic VHDX (GPT: EFI, MSR, Windows), applies the
   image, runs `bcdboot /f UEFI`, and writes `Windows\Panther\unattend.xml`: computer name (the VM
   name cut to 15 characters), the image's language, this computer's time zone, OOBE skipped, a
   local administrator `ydsadmin` with a random password, and automatic sign-in;
3. saves that credential with `Export-Clixml` (DPAPI, this user only) in the locked folder;
4. creates a Generation 2 VM with static memory, Secure Boot (`MicrosoftWindows`), a vTPM with a
   local key protector, Standard checkpoints, automatic checkpoints off and the guest service
   interface on, and starts it;
5. waits (up to 45 minutes) until PowerShell Direct reaches the desktop, then over PowerShell
   Direct sets the guest's static address (the network's second address) and this computer's DNS
   servers, turns off automatic updates by policy (the Studio installs them), stops sleep, sets
   the execution policy to RemoteSigned, removes the unattend file, checks internet access, copies
   `powershell-yaml` from this computer, and tries KMS activation (reported, never required);
6. lets Windows settle for a minute and takes the `YDS-Clean` checkpoint with the VM running.

It ends with `YDS-RESULT {json}` on stdout. The Studio reads that line from the job's output (it
cannot read the locked folder) and writes `VmState`. A failure after the VM exists leaves it
turned off for inspection; the next build removes a VM that carries the Studio's note and has no
`YDS-Clean` checkpoint, and a VM folder only when it holds the Studio's `yds-build.txt` marker.
Restoring a Standard checkpoint taken while running leaves the VM *Saved* (verified on Server
2025), so tests restore and then start it, resuming in seconds.

Known trade-offs: the guest signs in automatically and its autologon password sits in its own
registry, which is acceptable for an isolated, disposable test machine; a build cancelled mid-way
may leave the ISO mounted.

**Rebuilding.** Once a VM is recorded, *Rebuild…* opens the same confirmation, which says it
first removes the VM with all its checkpoints (failed-test ones included). The `VmBuild`
request then carries the recorded Hyper-V id (`replaceId`; the Studio and the worker both refuse
anything but a GUID). The script removes a VM that has `YDS-Clean` only when it carries the
Studio's note *and* has that id; another VM of the same name is still refused. A rebuild that
fails after removing the VM says `"replaced": true`, and the Studio forgets its record. The build
takes the same per-VM mutex as tests and updates, so it never removes a VM in use.

**Running a live test in the VM.** The automatic checks' live step goes to the VM when
`views::vm::live_target` says so: the run's own choice (`workflow::Options::vm`, set by the
consent dialog's *Run live tests in the test VM* box, which appears once the VM is ready and is
ticked when *Use it for live tests* is on), else the default target. A run that chose the VM is
blocked, never moved to this computer, if the VM is no longer ready: its consent covered the VM.
The dialog's warning names the VM instead of this machine. Every Hyper-V step needs the worker,
so a VM run asks for elevation whatever the recipes' contexts; the worker gets a `VmTest`
request (workspace, recipe, options, VM settings), rebuilds the input with `vm::test_input`
(refusing a production workspace, a recipe outside the workspace, dry runs and `-Force`), and
runs the embedded `vm/test.ps1` from a per-job folder in its locked folder, as for the build.
The script:

1. takes a per-VM global mutex, so two Studio windows never share the VM;
2. checks the VM carries the Studio's note and has `YDS-Clean`, restores it (turning the VM off
   only when it is running: a *Saved* VM restores as it is), starts it, opens a PowerShell
   Direct session with the saved credential, and sets the guest's clock from this computer's;
3. once per clean checkpoint, when the guest lacks them: installs PowerShell 7 (the latest x64
   zip from GitHub, refused unless its SHA-256 matches the release's `hashes.sha256` and the
   unpacked `pwsh.exe` is Authenticode-valid and signed by Microsoft (7.7 ships no MSI); `Yardstick.psd1`
   needs PowerShell 7) and copies `powershell-yaml` 0.4.12+ from this computer (looking in
   PowerShell 7's module folders too), and adds the standard local user `ydsuser` (Users only,
   random password) as the automatic sign-in, with the first-sign-in animation and privacy screens
   off, restarts and waits for its desktop. Then it saves `YDS-Clean` again (the new checkpoint
   before the old one is removed) and prints `YDS-CHECKPOINT <unix>`, which updates `VmState`.
   An existing VM converts on its next test, without a rebuild;
4. copies the workspace without `.git`, `Artifacts`, `Temp`, `PackagerLogs` and logs (robocopy,
   then one zip over PowerShell Direct) to `C:\YDS\Yardstick`. For a `manualDownload` recipe
   (`manualDownloadFolder`, else its id, inherited from a `base` recipe too) it copies that
   folder of the software dropbox (resolved as Yardstick does) to `C:\YDS\Dropbox` and points
   the copy's `SoftwareDropbox` there, since the guest cannot reach this computer's share;
5. runs `Invoke-RecipeInstallTest.ps1 -RecipePath … -RunRoot C:\YDS\Run` with `pwsh` in the
   guest the way the Intune Management Extension would: from a scheduled task as SYSTEM
   (`-ElevatedChild`) for a system-context recipe, or for `installExperience: user` (the Studio
   sends `userScope`, from `harness::runs_elevated`) in `ydsuser`'s desktop session, unelevated
   (`-NoElevate`), once that user is signed in. `C:\YDS` grants Users modify so it can write
   there. The task's script appends each output line to `C:\YDS\harness.log` and writes the exit
   code last; the host polls both every 3 seconds and streams the log into the job (PowerShell
   Direct runs as `ydsadmin`, which is neither context);
6. copies `C:\YDS\Run` to `Artifacts\RecipeHarness\_install-tests\<timestamp>` in the
   workspace, so `results::newest_run_since` and the rest of the checks read it as they read a
   test on this computer;
7. if the harness failed and *Keep a checkpoint of the VM as the test left it* is on, saves
   `YDS-Failed-<timestamp>` (deleting those is left to the user, in Hyper-V Manager);
8. always turns the VM off and restores `YDS-Clean`, so it waits *Saved* and clean, and ends with
   `YDS-RESULT {json}`. A script failure's `YDS-RESULT {"ok":false…}` counts as environmental,
   so it never goes to a repair agent.

The Test tab's *Live* button (and chat's `/live`, which opens it) does the same: its dialog has
*Run the live test in the test VM* (its choice lasts for that test), words its warning and consent
for the VM, and greys out `-Force`, which the worker refuses there. A VM test it starts while the
UAC prompt is up waits in `BenchState::vm_pending` and starts when the session is ready, or
fails the step if elevation is declined; a pending or running Test tab live test keeps the
session open.

**Moving the VM.** Once the VM is built, the VM folder setting cannot be edited directly;
after that its button is *Move…*. The chosen folder is checked (`vm::check_move_target`: a full
local path, not a share, not the current folder), a confirmation shows from and to, and the
worker gets a `VmMove` request (the VM settings and the new folder), which it checks again and
runs the embedded `vm/move.ps1`. The script takes the per-VM mutex, checks the Studio's note,
refuses a non-empty `<to>\<name>`, adds up the VM's configuration, disk, checkpoint and smart
paging folders and refuses a drive without that much plus 5 GB free, then runs
`Move-VMStorage -DestinationStoragePath <to>\<name>` (which moves a running, saved or off VM),
moves `yds-build.txt` along and removes the old folder once it holds no files. Its
`YDS-RESULT {ok, folder}` sets the VM folder setting.

**Updating the VM.** Builds turn the guest's automatic updates off by policy (`NoAutoUpdate`),
so the clean checkpoint stays fixed between updates the user starts. Once the checkpoint is older
than the reminder setting, the Test machine card says updates are due and both live-test consent
dialogs add a note under the VM box. *Install updates now* (offered while the VM is ready) starts
the elevated session and sends a `VmUpdate` request (the VM settings; only the name is used).
The worker runs the embedded `vm/update.ps1` from a per-job folder in its locked folder, which:

1. takes the per-VM mutex (tests wait for an update and the reverse), checks the Studio's note,
   restores `YDS-Clean`, starts the VM and sets its clock;
2. in rounds (at most 8, each up to 3 hours): writes a round script to `C:\YDS\Update` in the
   guest and runs it as SYSTEM from a scheduled task, because Windows Update's COM API refuses to
   download or install for a remote session such as PowerShell Direct. The round searches
   `IsInstalled=0 and IsHidden=0 and Type='Software'` (quality, security, .NET and Defender
   definition updates; not drivers), skips updates that ask for input, accepts EULAs, downloads,
   installs and writes its log and a `result.json`. The host streams the log into the job every
   10 seconds. A round that needs a restart restarts the guest and waits (up to 45 minutes) for a
   new boot time over PowerShell Direct. It stops when a search finds nothing, and fails when a
   round installs nothing and needs no restart;
3. removes the task and folder, reads the guest's build, lets Windows settle for a minute and
   saves `YDS-Clean` again (the new checkpoint first), printing `YDS-CHECKPOINT <unix>` and
   `YDS-RESULT {ok, vmId, checkpointUnix, osBuild, installed, failed[]}`;
4. always restores `YDS-Clean` at the end. A failure leaves the old checkpoint untouched.

`views::vm::update_finished` applies the result to `VmState` only when its `vmId` is the recorded
one. Both scripts finish a checkpoint save that was interrupted between removing the old
`YDS-Clean` and renaming `YDS-Clean-new`.

### Importing a Yardstick log (`ylog.rs`)

Recipe Builder's add menu has *Import Yardstick log…* (the file dialog starts in the production
folder when it has a `YLog.log`, since that is where Yardstick runs for real; the log is only read).
The Studio never parses the log itself: an embedded script (`ylog/parse.ps1`, run with `-File` and its
paths in a JSON input) loads the workspace's own `Modules\YardstickLog.psm1`, the module that also
writes the log, and returns every run's start, and for the chosen run (the latest by default) each
recipe's outcome, failure stage and message, and its own log lines (the last 150, each cut to 1000
characters). A Yardstick without that module is refused with a message.

The dialog lists the run's failures with their stage and what they look like (`ylog::classify`):
*Recipe problem* (ticked), *Likely transient* (server errors, rate limits, timeouts) or *Environment*
(Intune, credentials, the network, this machine), both unticked. A recipe that is not in the workspace
cannot be ticked. *Add N and check all* adds the ticked recipes as Fix items (source `YLog <date>`,
their stage, error and log lines as evidence), notes the failure in each recipe's conversation, and
asks for a *Repair with agent* run: each recipe is tested first (shipped ones copied to
`Recipes\Development`), a recipe that passes is left alone, and failures go to repair agents, whose
evidence also carries the production failure (`batch::log_evidence`). *Add to list* only adds them; a
Fix sent from the chat then carries the same lines.

**The command line.** `yds-cli` (`crates/yds-cli`, [CLI.md](CLI.md)) tests, validates and publishes
one recipe at a time, for a person in a terminal or an agent driving it: the agent is the repair loop,
so the Studio's coordinator and agent slots (`workflow.rs`) stay in the GUI. Both front ends take the
steps, their harness commands and the evidence rules from `pipeline.rs`, so a run is judged the same
way in both. The two can run at once. The validation and tenant ledgers are saved by merging: a save
re-reads the file and writes only the records this process changed, through a temporary file
(`validation::save_merged`), and the Studio re-reads runs and the ledger when its window regains
focus after either changed. A live test from the command line starts its own elevated worker (a
`yds-cli.exe` launched with the worker argument; the worker still accepts only a peer that is its
own executable), so its UAC prompt is the consent for that test; a user-scope recipe on this
computer, which needs no elevation, needs a typed `yes` instead and is refused without a terminal.
`publish` and `tenant` stand in for the Studio's confirmation dialogs with a gate: the development
recipe must have passed its live install test and be unchanged since. `ylog` and `chat` are headless
in `ystudio-core` too, but have no commands yet.

### Icon engine (`icons.rs`)

The sidebar's **Icons** page is the library-wide finder (an open recipe's Icon tab and Recipe
Builder items use the same view in place). Beside the recipes with missing icons it compares
`Icons\` with the shared icon folder (`SharedIcons`, which production Yardstick syncs from) on a
worker thread, since that folder is usually a network share: *Push* copies an icon the share lacks,
*Replace* overwrites a different one only on request, and *Push N to the server* copies every
missing one. After a save the preview says whether the server has the icon, with the same Push
button. Pushes run on a worker thread and write a temporary file beside the target first, so
Yardstick never syncs a half-written icon.

It replaces `Get-YardstickIcon.ps1`, fixing these problems:

| Old tool | Studio |
|----------|--------|
| A single Bing image query with an "app icon" suffix, and no relevance check, so it often returned unrelated photos | Six sources searched in parallel: installer EXE/MSI resources, local image files, Wikidata/Commons logos, the Chocolatey package icon, the vendor site (web manifest, `apple-touch-icon`, `<link rel=icon>`, favicon) and image search. Each candidate is scored on name/publisher match, source trust, size, squareness and transparency. Identical images (by average hash) are merged, and agreement between sources raises the score. |
| EXE icons taken from index 0 only and stretched to 256 px; no MSI or SVG support | The largest frame of each icon group is taken from the PE resources, the MSI `Icon` table is read, and SVGs are rasterised with `resvg`. |
| Global colour-key removal punched holes in logos, and resizing left halos | Background removal flood-fills only from the edges, with soft edges unmixed. Resizing uses premultiplied Lanczos3, then trim, pad to square and margin. Output is at most 512 px and 750 KB. |
| A blocking WinForms dialog that needed an STA thread | A streaming, cancellable search on worker threads; candidates appear as they arrive, with per-source errors shown, and an offline (installers only) mode. |

### Recipes

The YAML text is the source of truth. The Designer parses it into an ordered `RecipeDoc`
and writes it back keeping the original key order. New keys are appended in catalogue
order, and scripts are written as literal blocks. YAML comments can't survive that round
trip, so the Designer warns first; the YAML Editor edits the raw text, comments included.
*Copy to Development* is a plain file copy. *Rename* (beside the id in the recipe header, and on the Design tab's `id` field) changes a development recipe's file name and `id` together (`Workspace::rename_development_recipe`), carrying unsaved edits and, optionally, an `iconFile` named after the old id. The open working list, the Agent tab's draft and the Icon tab follow the new id; a rename is refused while agents or checks run, onto an existing or shipped id, and for ids that a plugin-linked item fixes. The linter (`lint.rs`) gives instant
feedback, while the harness's `Test-RecipeSchema.ps1` remains the authoritative validator.

## Safety model

Classification (`workspace::classify`), in priority order:

| Rule | Kind |
|------|------|
| Folder is listed in *Production folders* (default `C:\Intune\Yardstick`) | **Production** |
| `Local\preferences.yaml` has `developmentOnly: true` | Development |
| Folder is listed in *Trusted development folders* | Development |
| `Local\preferences.yaml` exists without `developmentOnly` (a full Intune install) | **Production** |
| No preferences yet (fresh clone) | Unconfigured (writable; harness needs `Install-Yardstick -DevelopmentOnly`) |

Enforcement:

- **Refusals.** `Workspace::ensure_writable` is enforced inside the core builders
  (`harness::build`, `harness::install_development_only`, `agent::build_command`,
  `promote::plan` and `promote::open_pull_request`), so no external process can start in
  production even if a UI
  path forgets a check. Tests cover these refusals. Saving, creating and copying recipes
  call it in the app before touching disk.
- **Consent.** Live install tests and `-Force` need `Consent::Confirmed`, which is only
  produced by a modal with an acknowledgement checkbox. Dry runs need no consent.
- **Elevation.** Automatic runs elevate once, through a Studio-owned worker that runs only
  install tests it rebuilds itself and talks only to the Studio that launched it. It never
  outlives the run or the Studio.
- **Publishing by pull request.** The Studio never copies into a production folder. It
  uses a `studio/<id>` branch in a temporary worktree so the user's checkout is untouched,
  and opens a pull request; production pulls merged work. When the branch already has an
  open pull request, the Studio builds on that remote branch and appends a commit instead
  of replacing its history or opening a duplicate. Recipes published together share pull
  requests (`promote::group`): a recipe already in an open Studio pull request keeps building
  on it, and the rest go into new pull requests of up to *N* recipes (`publish_per_pr`, default
  10, set in the Publish dialog) on a `studio/batch-<stamp>-<n>` branch; a pull request of one
  recipe keeps the `studio/<id>` branch. A combined pull request commits each recipe with its
  evidence file and lists its recipes in a `<!-- studio-recipes: a, b -->` line, which the
  status refresh reads back so checks, reviews and merged-recipe cleanup still work per recipe. Publish monitors open Studio pull
  requests in place: check runs, review decisions, comments, and reviews from people or
  GitHub Copilot refresh in the background with loading and recovery states. Refreshing
  Publish also reconciles merged Studio pull requests: a matching
  `Recipes\Development` file is moved to `Artifacts\PublishedRecipes` only when its hash
  still matches the recipe on the fetched remote default branch; newer local edits are
  kept. Icons go to the shared icon folder, not git. Recipes that are not *complete*
  (no passing live test of their current contents) show their recorded checks first, and
  the pull request says they are not validated. Nothing opens in the browser without asking.
- **Merge gate.** Each pull request commits `Tests/RecipeEvidence/<id>.json`: the verdict,
  the harness phases, when the test ran, and the SHA-256 of the recipe as git commits it
  (BOM dropped, CRLF as LF; hashed from the staged blob, because Yardstick's `cleanSecrets`
  clean filter can rewrite a recipe as it is committed). Yardstick's required `Recipe
  evidence` check rejects a recipe whose evidence is missing, unvalidated or for other
  contents, unless a maintainer labels the pull request `evidence-waived`.
- **Tenant validation (optional, off by default).** *Run on tenant* on a recipe's Test tab runs the real
  `Yardstick.ps1` for one recipe against the user's own tenant. Every layer is enforced in core
  (`tenant::ensure_ready`, `tenant::run`), not in the UI:
  1. The clone must be a **trusted** development folder that is a full instance (`developmentOnly: false`;
     `Workspace::tenant_connected`). Production, development-only and unconfigured clones are refused, and the
     development-only setup is refused on a connected clone so it cannot switch the connection off.
  2. The user names the tenant (a GUID); the clone's stored credential and the connected organization must both
     match it (and the name, if given). A preflight also fails on `syncSharedContent: true` (the temporary override
     would sync to the share) and on a scheduled task that runs Yardstick from the clone (it would deploy every
     recipe there, Development included).
  3. A per-run consent dialog, never persisted and never part of batch or workflow automation. It names the
     tenant, the test app, the groups and what happens afterwards.
  4. One fixed command, `Yardstick.ps1 -ApplicationId <id> -NoEmail -NoDelete` (`-Force` only on request). Never
     `-All`, `-Group` or `-Repair`; asserted by a test on the script.
  5. **Isolation.** A temporary entry for the recipe in `Local\recipeOverrides.yaml` renames the app
     `YDS TEST - <name>` (Yardstick matches versions by exact display name, so it cannot reach a real app's
     versions, assignments or supersedence; the prefix has no brackets because `-like` reads them as a character
     class), forces `defaultDeploymentGroups` to the test groups' ids (or none: Yardstick hands the list to Graph as
     group ids, so *Run on tenant* first runs the read-only connection check, which resolves each configured name to
     exactly one group, and stages only those ids; `run::resolved_group_ids` refuses anything unresolved), and turns supersedence and
     auto-update off. The original file is backed up byte for byte, restored when the run ends, and restored at the
     next start if the Studio died mid-run; an edit made since is never overwritten. The script refuses to run
     Yardstick unless that override is in place.
  6. **Removal** is a separate script that deletes exactly one app: the id a Studio run recorded. It re-reads the
     app and refuses unless it is a Win32 app, its name still starts with `YDS TEST - `, and it was created when the
     run recorded. It never searches or deletes by name.
  7. Results go in their own ledger (`_studio\tenant-validated.json`) and the Test tab, Publish dialog and recipe
     badge. They never change `Tests/RecipeEvidence/<id>.json` or Yardstick's CI gate: validating on a tenant stays
     optional.
  Agents remain forbidden from `Yardstick.ps1`, Graph and `git push`; none of this is reachable from an agent run.
- **Agent guardrails.** Agents run in the development workspace only, and their file
  tools are confined to it (`--add-dir`, no `--allow-all-paths`). The shell tool may not
  run `Yardstick.ps1`, `Invoke-Yardstick`, `Publish-Yardstick.ps1` or `git push`. Review
  tasks also deny writes. The prompt opens with explicit rules: work only in
  `Recipes\Development`, never touch production, run only harness dry runs, and report
  the recipes changed on a `STUDIO-RECIPES:` line.
- **Codex** (`codex exec`) is confined differently: by its own sandbox rather than tool
  flags. `workspace-write` lets commands write only in the work folder and temp (`read-only`
  for review tasks), with `approval_policy="never"` so nothing waits on a prompt nobody can
  answer, and Codex's live web search for research. The Windows sandbox cannot make HTTPS
  requests from commands (Schannel has no credentials there), so downloading an installer
  works only with the sandbox off: the user's explicit *Allow the agent to download and
  inspect installers* approval switches a writing task to `danger-full-access`, and the
  checkbox says so. Codex has no per-run list of refused commands, so the rules that are
  enforced for Copilot and Claude (no `Yardstick.ps1`, Graph, `git push`, a plugin's own
  step scripts) are in the prompt only; the Studio shows a warning when Codex is selected.
  Codex has no subagents here, so Multi-agent is off, and its runs are not counted in the
  credit totals.
- **Recipe paths** are checked to lie inside the workspace. Recipe ids are validated
  before they are passed to PowerShell, and every argument is single-quote escaped
  (`ps_quote`).

## User journeys

1. **Design.** Home or Recipe Library → *New recipe* (from a `Templates\` file) or *Copy to
   Development* → the recipe's Design tab steps (Identity, Source & version, Download scripts, Install & uninstall,
   Detection, Lifecycle & assignments, Advanced) with live lint → Ctrl+S.
2. **Test.** The recipe's Test tab → *Run safe checks* (Lint → Schema → install-test dry run). Then,
   optionally: Lab download/package, and a live install test after consent. History shows
   the history and per-phase results.
3. **Agentic.** *New recipe* opens Recipe Builder's inline composer; *Write with agent* adds it
   to the working list and runs the same author, test and repair pipeline as any other item;
   or the agent chat beside any page: a message, or Fix (with the latest failing run attached),
   Review or Update, then hands-off checks and repairs in the same conversation.
4. **Publish.** Publish → select complete Development recipes → *Open pull requests…* →
   confirm → open the pull request (or GitHub's compare page) in the browser.
5. **Recipe Builder.** Its persistent left-hand working list holds existing recipes, new recipe
   drafts and every software item from imported batches. Add existing recipes through the
   Library, compose one inline, or import/paste a request list; opening another list offers
   append or save/replace. The list is the page's only navigation: its first row is the list's
   overview (name and how many are left), and selecting an existing recipe keeps the list visible
   and opens its Design, YAML, Test and Icon tabs in the right pane without losing
   progress. Saving, opening, reporting and clearing the list live in its `⋯` menu, and the
   agent and test options for a run open from a one-line summary under the actions (the agent
   defaults are the ones Settings keeps). Complete all remaining recipes, a checked subset, or one recipe, and pause a
   running batch after its active recipe to inspect or repair work manually. Removing the open
   recipe closes its editor; dirty edits require Save, Discard, Keep in editor, or Cancel. Save and Load preserve the complete session. Review extracted items
   (optionally *Extract with agent*) → find missing icons → *Run agent on N selected* →
   publish the recipes it produced.

## Platform notes

- **Renderer.** With a real GPU the renderer is `wgpu`. `glow` needs OpenGL 2+, which
  VMs and RDP sessions often lack. On GPU-less machines wgpu falls back to WARP, which
  takes about 550 ms per frame. `main.rs` therefore enumerates adapters, and if every
  adapter is a CPU device it runs `soft/` instead. That path uses winit, egui-winit and
  softbuffer, plus a multithreaded strip rasterizer (`soft/raster.rs`, rayon). The
  rasterizer hashes the triangles touching each 16-row strip and redraws and presents only
  the strips that changed, which gives about 100 fps on the same VM.
  `YSTUDIO_RENDERER=software|wgpu` overrides the choice.
- **Per-frame cost.** Views never touch the disk while drawing. Icons, groups, docs and
  skill presence live in `WsCache`, refreshed with the recipe list. The parsed recipe is
  cached per edit revision, and highlighted YAML galleys are memoised in egui's
  `FrameCache`. Ctrl+Shift+P shows UI-build and paint times. `YSTUDIO_PERF_LOG=<file>`
  logs them per frame, and `YSTUDIO_PERF_CONTINUOUS=1` repaints continuously for
  benchmarking.
- **Look and feel.** The UI follows the Windows 11 (Fluent) design guidelines: a Mica-toned
  navigation pane with an accent selection pill, pages on a layer surface, 4 px corners on
  controls and 8 px on dialogs and menus, the Fluent type ramp (Caption 12, Body 14,
  Subtitle 20, Title 28), one accent button per surface (`theme::primary`), and the
  WinUI signal colours for success, caution, critical and informational states. Colours
  come from `theme::palette()`; call `theme::green()`/`red()`/`amber()`/`blue()`/`grey()`
  rather than hard-coding values, because they differ between light and dark.
- **Split panes.** Every sibling beside a resizable divider uses `theme::pane_frame()` or
  `theme::pane()`. Their 12 px horizontal inset corrects egui's asymmetric side-panel and
  center-panel defaults, keeping controls, cards and scroll content equally clear of the
  divider. Page-level margins remain 24 px and card gaps remain 16 px.
- **Branding.** The accent is Yardstick orange: `#FE700A` in dark mode and `#C15101`
  (buttons) / `#AD4901` (text) in light mode, the same hue darkened so white button text
  and orange text on light surfaces stay above 4.5:1. The artwork in `assets/branding`
  is derived from the master files (GIMP `.xcf`, kept outside the repo): `mark-*` (drone)
  and `wordmark-*` for the navigation header, `logo-*` for the README, and
  `yardstick.ico`/`icon-256.png` (the light mark on a charcoal tile, simplified to the box
  and ruler arms at 32 px and below). `-dark` files are for dark backgrounds. The
  binary embeds the PNGs (`theme::brand`), sets the window icon at runtime, and
  `crates/ystudio/build.rs` embeds the `.ico` with `winresource` for Explorer and the
  taskbar. `theme::brand::image` resamples the artwork with premultiplied alpha to the
  exact device-pixel size and caches the texture, because neither renderer builds
  mipmaps.
- **Fonts.** `theme::install_fonts` loads Segoe UI Variable twice from `%WINDIR%\Fonts`, at
  `wght` 400 for body text and 600 for the `semibold` family (`FluentText::semibold`; Fluent
  uses weight, not colour, for emphasis), falling back to static Segoe UI on Windows 10.
  Icons are Segoe Fluent Icons (or Segoe MDL2 Assets) code points written inline, such as
  `"\u{E74E}  Save"`; the icon font sits right after Segoe UI in every family. Code uses
  Cascadia Mono or Consolas. Segoe UI Symbol and Emoji remain last-resort fallbacks.
- **Theme.** In egui 0.37, `set_visuals` only changes the active theme. `theme::apply`
  installs both styles with `set_style_of` and switches with `set_theme`.
- **Toolchain.** With the `x86_64-pc-windows-gnu` host, rustc needs MinGW-w64 `dlltool`
  and `as` for raw-dylib imports. `build.ps1` locates WinLibs and passes
  `-C dlltool=...`.
- **Fresh clones.** A fresh clone lacks the git-ignored `Recipes\Development`, which the
  harness creates on demand, and the icons, which the Clone flow copies from production.
- **Text.** Windows PowerShell 5.1 writes UTF-8 with a BOM, so all reads go through
  `read_text`, which strips it.

## Plugins

A plugin adds a tab after Icons in the sidebar (Home, Recipe Library, Recipe Builder,
Publish, Icons, *plugins*, History, Settings, Help). It is a zip with a `plugin.yaml` manifest,
PowerShell step scripts and agent instructions, installed to
`%APPDATA%\YardstickStudio\plugins\<id>\`. There is no native code: a page is drawn by one of
the Studio's built-in page types, so a plugin can change without a Studio release, and a
new page type needs one (`studio.hostApi` in the manifest says which kit it expects).

- **`workitems` pages** list folders under the plugin's work root. Each has a pipeline of
  steps and agent tasks in order (`after`), with state, risk and gate, and read-only panels
  (a JSON table, markdown, a file list) bound to files in the folder.
- **`catalog` pages** probe a connection, search an outside system (a step whose `rows`
  fill a table) and offer per-row actions: run a step, start a work item in another plugin
  (`host.plugin-workitem`, which copies files into its `intake` folder), or pre-fill the New
  Recipe Builder form (`host.recipe-builder`). The old `handoff.*` names remain parse aliases.
- **Host actions** keep Studio-owned controls out of plugin implementations. `page.hostActions`
  may declare `new-work`, `import`, `refresh`, `work-folder` and `settings`; the host validates
  that the page can support each one and renders them in the standard chrome. `settings`
  always opens the plugin's card under global Settings rather than embedding a second settings
  form. Host API 1-2 manifests with no list retain their inferred legacy actions.
- **Steps** run as `pwsh -File <script> -StudioInput <input.json> -StudioResult <result.json>`.
  Only those paths are on the command line; settings, parameters, the Studio's version and
  workspace, and any approval go in `input.json`, and the script reports `status`, `summary`,
  `outputs`, `artifacts` and `rows` in `result.json`. A non-zero exit, or a missing or invalid
  result, is a failure.
- **Agent tasks** use the same Copilot CLI / Claude Code / Codex runners as recipes
  (`agent::build_plugin_command`). The prompt carries the Studio's rules, the plugin's
  `INSTRUCTIONS.md`, the task prompt and the results of the steps it takes evidence from; the
  plugin's reference files are copied to `<work item>\.studio\agent`.
- **Safe pipeline runs** are explicitly opt-in: a task or step declares `automatic: true`.
  The host walks opted-in stages in manifest order, honors `after`, and starts at most one
  external process at a time. It never crosses a confirmation/hash gate, local install, or
  tenant write without returning control to the user. Failure, interruption and an unmet
  manual prerequisite pause the run. The work item's automation state and note are saved
  beside its stage records, so a successful approved stage can continue the run and a
  restarted Studio can recover it without replaying completed work.
- **Per-row Recipe Builder routing** is a table-panel capability. A panel declares
  `recipeBuilder.routedRows` and `reviewBefore`; the host pauses an automatic run at
  that boundary when the active array contains several rows. Moving a row atomically
  removes it from the plugin's active JSON array, retains the exact row in the declared
  routed array, and creates a separate Recipe Builder item with its product fields and
  original ticket context. Rows can be returned until the downstream plugin stage starts.
  The confirmed review is stored on the work item. An empty active array completes the
  plugin run without invoking steps that no longer have products to process.
- **Already-done rows** (host API 4). A panel may also declare `recipeBuilder.completedRows`,
  a third array its own steps fill with rows that need no work (One-Off Packager: an existing
  Yardstick recipe or Intune app). The host lists them under *Already available* and always
  pauses for review when any exist, even for one product. *Package anyway* moves a row back
  and marks it `completedOverride: true`, which the plugin's checks respect. Any row may carry
  `flags: [{label, tone, detail}]`, shown as coloured badges (tone green, amber, red, blue
  or grey) with the detail beneath.
- **Linked Recipe Builder authoring** reuses the same panel declaration with `authorBefore`,
  `recipeFolder` and `iconFolder`. At that boundary the host creates or reuses one Recipe
  Builder item per active row and records the origin in both the batch item and plugin work
  item. The plugin pipeline waits while authoring or checks run and stops with a direct link
  when they need attention. A matching passed safe check atomically copies the exact
  development recipe and referenced icon into the confined plugin work item, marks that
  product ready, and resumes safe automation. Destination and recipe id are fixed in the
  linked item so an edit cannot silently redirect synchronization.
- **Cross-workflow lifecycle** keeps ownership explicit. A Recipe Builder handoff is
  `Delegated` until its plugin automation reaches `Complete`; stage progress and recovery
  notes are persisted back into the originating batch even when that list is not open.
  Plugin work created by Recipe Builder carries its batch id and item index, with a path
  fallback if rows move. The plugin header returns to that exact item, Recipe Builder opens
  the exact plugin folder, and each routed product opens its own Recipe Builder row. Generic
  “continue” and list-level navigation are omitted where a durable relationship exists.
- **Cross-plugin activity** makes those durable states discoverable outside each plugin tab.
  A three-second host cache scans resolved work roots, reconciles orphaned `Running` records
  before presenting them, and classifies work as running, waiting for the user, needing
  attention, ready to continue or complete. Home shows the most urgent active work; History's
  Plugin work view filters the complete collection and opens the exact plugin item. Disabled,
  unconfigured and non-work-item plugins do not contribute misleading entries.

Distribution. Plugin sources live in `plugins\<id>\`; `build.ps1 -Task plugins` runs
`plugins\Build-Plugins.ps1`, which packs each into `target\plugins\<id>-<version>.zip` plus a
`.sha256`: files in name order, fixed timestamps, LF line endings in text files, no `tests\`.
A release is tagged `plugin-<id>-v<version>` with the zip attached and created with
`--latest=false` (the Studio's own update check reads the latest release and needs an MSI there).
*Settings → Plugins* lists the newest release of each plugin in this repository's releases
(`plugin::parse_catalog`), flags installed plugins that have a newer one, and downloads with
`update::download_verified`: the zip's SHA-256 must match GitHub's `digest`, and its manifest must
name the plugin and version the release does. A plugin may name another repository in its
`source`; it is checked too. Both checks run at startup (quietly, when *Check for updates at
startup* is on) and on demand. A core test packs the sample plugin with the script and installs the
result, so the packer and the Studio's validator cannot drift apart.

Shipped plugins. **One-Off Packager** is a `workitems` plugin: its agent owns ticket triage,
Recipe Builder owns recipe research/authoring/safe repair, and the plugin pipeline owns the
isolated runtime, lifecycle test, package and Intune change. The ticket folder and stages are
declared in `plugin.yaml`; its scripts share `StudioPlugin.psm1` (the input/result protocol and
approval check) and `OneOffPackager.psm1` (inventory, packaging, change set and the resumable live
change, with every tenant, group and path coming in as a setting or from the work item).
**SCCM App Migration** is a `catalog` plugin: a connection check, a search whose rows fill the table,
and per-row steps (export, copy content) and host integrations (`host.plugin-workitem` to the One-Off Packager,
`host.recipe-builder` into Recipe Builder's new-recipe form). A handoff's `files` may end in `?` for "if present", and
folders are hard-linked where possible. The SCCM scripts only ever `SELECT`: a test fails the build if
one calls a cmdlet that could change the site. Each plugin is a self-contained package, so
`StudioPlugin.psm1` is duplicated, and a test checks the copies are identical.

Plugin safety, in addition to the model above:

- **Trust.** Installing or updating shows the publisher, the package SHA-256 and every
  step with its risk (reads/writes local files, installs software, reads or changes the
  tenant, reads Configuration Manager) and gate. An update marks new or changed steps.
- **Integrity.** Install records the SHA-256 of every file. A plugin whose files were
  changed, added or removed afterwards is shown as modified and its steps and agent tasks
  refuse to run until it is reinstalled. Zips are read in memory with limits (2,000 entries,
  50 MB), no links, no paths outside the folder, and only script, text and image files.
- **Approvals.** A step that installs software or changes the tenant must name a gate file.
  The user approves the SHA-256 of exactly that file, shown with the plugin's summary of it.
  The grant is written to `approvals\`, is single use, and is checked again when the step
  starts: if the file changed, the step refuses. The script checks it a second time.
- **Confinement.** A step or agent runs only in a work item under the plugin's work root,
  never in or around a production folder, and one at a time per work item (a `.studio-lock`
  file, because the work root may be a share). Steps that install software and agent runs
  wait for each other and for recipe agents and install tests (`workflow::busy`).
- **Agents** write only in their work item (`--add-dir`), may not run the Studio's denied
  commands, the plugin's `deniedCommands` or any of the plugin's own step scripts, and are
  told never to use Graph or credentials and to treat the request text as untrusted. This is
  a prompt and a prefix deny list, not a sandbox: a shell can still be asked for anything,
  so tenant-writing steps rely on the user's approval, not on the agent's restraint. The
  agent's changes are listed from a snapshot that ignores the Studio's own files.
- **Private plugin clones.** A plugin folder setting may offer a Studio-managed repository clone. One-Off Packager uses this for `yardstickDevPath`; with a real private clone selected, its file-only agent tasks may run beside Recipe Builder agents and checks because the two workflows cannot edit the same checkout. Local-install and tenant-writing steps keep their existing serialization and approval gates.
- No elevated worker for plugins: a plugin that installs software does it in the user's
  session and asks the user's consent.

## Window size

The layout is designed for at least 1100 × 680 (`app::MIN_LAYOUT`). A smaller window keeps
that size and scrolls over it, with solid scrollbars, instead of squeezing pages into too
little room. The window itself can still be shrunk to 900 × 600 so it never exceeds a small
screen at high display scaling.

## Testing

- `.\build.ps1 -Task test` runs the unit tests: classification, refusals, lossless edits,
  lint rules, command construction, summary parsing and highlighting.
- `crates/ystudio-core/tests/fixtures/plugins/sample` is a small plugin the tests install and
  run; GUI tests render its pages headlessly (set `YSTUDIO_TEST_SCREENSHOT_DIR` to keep
  PNGs), including below the minimum window size.
- `crates/ystudio-core/tests/live_harness.rs` is ignored by default. It runs the real
  Schema check and an install-test dry run against a throwaway clone, and checks that the
  production folder is refused.
