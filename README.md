# patok

Autonomous build loop driving agent CLIs.

## Interactive mode

Run a provider's own CLI in an embedded terminal, in the project directory.
Press `I` (Shift+i) or choose **Interactive** in the `m` menu (its first row, so `m` then
Enter opens the picker); the status bar has no interactive button. The picker lists the providers: ↑↓ and Enter
open one, Esc closes the picker.

| Provider  | Harness     | CLI slug |
| --------- | ----------- | -------- |
| Anthropic | Claude Code | `claude` |
| OpenAI    | Codex       | `codex`  |
| Mistral   | Vibe        | `vibe`   |

The slug is both the provider's config spelling (e.g. `builder_provider = "vibe"`) and the
program looked up on `PATH`. `mistral` is still accepted in config as an alias for `vibe`.

A provider whose program is not on `PATH` is shown disabled ("not found on
PATH"). If a build is running, the picker warns that the session shares its
files, but does not block.

Inside the session every key goes to the CLI, Esc included, except two
chords: `Ctrl+]` closes the modal and ends the session (the whole process
group is killed), and `Ctrl+\` minimizes the window into the line below
without ending the session (`Ctrl+4` sends the same byte, which helps layouts
where `\` needs AltGr). The child never receives `Ctrl+\` — in a cooked tty
that byte is SIGQUIT — but agent CLIs rarely bind it. Quitting or detaching
patok ends the session too. When the CLI exits by itself, its final
screen stays up with a `[process exited (code N)] — Ctrl+] to close` line.

The window's title row carries a `[ ↓ ]` minimize button beside the `[ x ]`
close button; `Ctrl+\` does the same from the keyboard. Clicking it hides the window into a one-line
`Interactive | <provider>` bar directly above the status bar — named with the
provider's short name, so `Interactive | Claude`, not `Claude Code` — and the
CLI keeps running: its output keeps being processed while minimized. A click
anywhere on the line, the `[ ↑ ]` button included, brings the same session
back with its screen contents, resized to the current terminal; pressing `I`
or choosing the menu's Interactive entry while a session is minimized
restores it too, instead of starting a second one. While minimized the window is not modal: keys, paste
and mouse events go to patok's main view as if no interactive window were
open, nothing is forwarded to the child, and Tab switches between the Tasks,
agent output and -- while one shows -- Message frames. Neither `Ctrl+]` nor
`[ x ]` works while minimized; once the session is restored they end it as
usual.
Restarting the engine after a version mismatch (`r`) is not a close path: the
session moves into the fresh app, still minimized, or keeps its final screen
if the CLI has already exited. While the restart runs, the message frame says
only that the engine is restarting, and the button bar carries a clickable
`[ d ] detach` button for as long as the restart's soft-stop phase lasts;
`d` and Ctrl+C keep working and leave the shell right away.

patok does not answer or pre-seed a provider's trust or first-run prompts and
never edits its config (for example `~/.claude.json`): answer them yourself in
the terminal. Session resume is not supported.

## Where settings are saved

The settings page saves every change to `config.local.toml`, in
`$XDG_CONFIG_HOME/patok`, else `~/.config/patok`. Comments and layout in that file are kept.

`config.toml` (same directory) and the per-project `patok.config.toml` are read but never
written by patok; edit them by hand. Precedence is global < local < project < environment
(daemon settings only). Only the project file and the environment show as overrides in the
settings page (named as the source, read-only); `config.local.toml` is the normal save
target and is never reported as a source. Values already saved in `config.toml` still
load, and the settings page now overrides them from `config.local.toml`.
`tui.truecolor` accepts `true`, `false` or `"auto"`, and the settings page writes
`"auto"` when needed to override `config.toml`.

## Models

Each role (`research`, `planner`, `builder`, `reviewer`, `discovery`) has
a `<role>_provider` and a `<role>_model`. An empty model, which is the default, means the
provider's own default model.

### Extra agents per role

In addition to the main agent 1 for each role (configured by `<role>_provider` and
`<role>_model`), you can configure extra agents for the research, planner, reviewer and
discovery roles via `<role>_extra_agents`. The builder role has no extra agents.

The value is an array of tables:

```toml
[daemon]
research_extra_agents = [
  { provider = "codex" },
  { provider = "claude", model = "opus" },
]
```

The inline form is equivalent to the array-of-tables form `[[daemon.research_extra_agents]]`.

Each extra agent entry needs a `provider` field; the `model` field is optional and
defaults to the provider's default when absent or empty. Agent 1 (the main `<role>_provider`
/ `<role>_model` pair) always runs first; the extra agents follow in the order they
appear in the list.

**Uniqueness:** Duplicate (provider, effective-model) pairs are detected after all config
layers are merged, with agent 1 always winning. A duplicate extra agent is warned about
and ignored (not an error, so changing agent 1 in an overlay does not block runs). The
provider is compared after parsing (so `mistral` equals `vibe`), and the model is
trimmed, with empty/absent meaning the provider default.

**Layering:** A higher layer replaces the entire list; an empty array `[]` clears it.

Note: Review, discovery and queue-creation extra agents run today (through `discovery_extra_agents` and `research_extra_agents`). With 2+ agents configured for the research (per-task, groupwise and queue creation), plan or discovery steps, all run in parallel as read-only proposers returning proposals as their final message, then agent 1 runs again as orchestrator with every proposal and is the only one that appends. For discovery and queue creation, it alone appends. Failed agents are skipped. If all fail or the orchestrator fails, research continues without a report and planning fails the task. Research and plan member files get `-N`, and only unsuffixed reports are reused. The add-tasks planner still runs a single agent.
The settings overlay's sections are, in order: **General** (run mode and the Profile
row), **Research**, **Planner**, **Builder**, **Reviewer**, **Discovery**, **Timeouts and
pauses**, **Git**, **History** and **Display and theme**. The **History** section's output
line limit row (`output_line_limit`, default 10000) caps the lines every output pane
keeps -- the main stream, the agent tabs and the history's `output.log` and
`orchestrator.log`; older lines are dropped. Each role section starts with an
`agents` row -- one summary row per role (`provider/model` for each agent, joined with
` · `); the section header and the dialog's title carry the role's name. Enter, Space or a
click on the `agents` row opens the role's dialog, which lists
the role's agents: Left/Right (or h/l) cycle the focused agent's provider, resetting its
model to the provider default, and Enter opens the model picker for that agent. "+ Add agent"
(Enter or a click on the entry) appends an agent with the first installed provider whose
default model is not yet used in the role, and focuses it; if none is left, it says to set a
model on an existing agent first. `x` removes the focused agent -- removing agent 1 promotes
agent 2 into its place with its model kept -- except the last agent and the builder's single
agent, which cannot be removed. The same provider-model pair can never be drafted twice
(aliases such as `mistral` and `vibe` are one provider): provider cycling steps past a pair
another agent uses, and a duplicate picker or custom model choice is refused with a message,
leaving the value unchanged. Saving goes to `config.local.toml`; a row whose value is
overridden by the project file is read-only and names its source.

The role sections' rows carry short labels that rely on the section header, with their
config keys: **Research** -- `agents`, skip for simple tasks (`skip_research_for_simple`),
groupwise (`groupwise_research`); **Planner** -- `agents`, enabled (`plan_enabled`),
groupwise (`groupwise_plan`); **Builder** -- `agents`; **Reviewer** -- `agents`, enabled
(`review_in_loop`), skip for simple tasks (`skip_review_for_simple`), skip after N passes
(`review_confidence_threshold`), groupwise (`groupwise_review`), multipass threshold
(`review_multipass_threshold`), finding confidence (`confidence_threshold`), task severity
(`review_task_severity`), fix rounds (`review_fix_rounds`); **Discovery** -- `agents`,
cooldown (`discovery_cooldown_secs`), cooldown cap (`discovery_cooldown_cap_secs`). A message
shown away from its row still names the role: the status line reads "Editing Reviewer fix
rounds -- ..." or "Editing Discovery cooldown -- ..." when one of these rows is edited,
while a row outside the role sections keeps its bare label ("Editing agent timeout -- ...").

The General section's **Profile** row shows the selected profile as `‹ name ›`
(`‹ default ›` when unset). Left/Right (or h/l) cycle `default` followed by every defined
profile, wrapping, and switch at once through the engine's profile command -- not as a
draft, so with unsaved changes the switch is refused with "Save or discard the drafted
changes first", and an overridden `profile` key makes the row read-only. `n` opens a name
entry to add a profile, `r` renames the selected one (the entry is pre-filled and confirmed
with Enter) and `d` deletes it after a confirmation dialog; all three act at once through
the same engine command and are refused the same way, with engine rejections shown on the
status line. `default` is fixed: it cannot be renamed or deleted. A new profile copies the
current effective settings and becomes selected, and deleting the selected profile returns
to `default`. A profile defined in a file patok does not write cannot be renamed or
deleted; the refusal names the file.

A profile holds every role setting: the per-role provider, model and extra agents, and the
non-agent role settings (`skip_research_for_simple`, `groupwise_research`, `plan_enabled`,
`groupwise_plan`, `review_in_loop`, `skip_review_for_simple`, `review_confidence_threshold`,
`groupwise_review`, `review_multipass_threshold`, `confidence_threshold`,
`review_task_severity`, `review_fix_rounds`, `discovery_cooldown_secs`,
`discovery_cooldown_cap_secs`). An unset key falls back to the top-level value, so existing
profiles behave as before; adding a profile copies these settings from the current
effective values. After a switch the role rows show the newly effective
values, and edits made while a non-default profile is selected are saved into that profile.
A profile switch takes effect at the next task start; when a groupwise option (groupwise
research, plan or review) is on in either the running or the new settings, it waits for the
next group instead. The discovery cooldown and its cap follow the new profile at the same
boundary. `run_mode` and the other non-profile settings stay outside profiles: a profile
switch never changes them mid-session.

| Harness     | Model selection | Discovery                |
| ----------- | --------------- | ------------------------ |
| Claude Code | yes (`--model`) | the `initialize` request |
| Codex       | yes (`-m`)      | `codex debug models`     |
| Vibe        | yes (`--model`) | the `Available:` list from an unknown-model error |

A model configured for a Vibe role, previously ignored, is now passed to Vibe as
`--model <name>`. Vibe has no list command, so discovery provokes its unknown-model
error and reads the model names from the `Available:` list the error prints on stderr.

### Choosing a model in the role dialog

Enter on an agent row in a role's dialog opens a model picker for that agent's provider. If
the provider was changed in the dialog and not yet saved, the picker uses the new, unsaved
value.

The entries are "Provider default" (the empty value), the models the harness reported for
the provider, the agent's current value when it is not among them, and "Custom...", which
opens the dialog's own text buffer on that agent. Up/Down, j/k, PageUp/PageDown, the mouse
and the wheel all move through the list. Enter selects and Esc cancels. Choosing an entry
only changes the overlay's unsaved edit. It is saved through the overlay's close dialog
like any other setting.

Any value stays possible. The list is a convenience, not a limit: a model the harness does
not report can still be typed through "Custom..." or kept as the current value. Like the
startup check, patok only warns about it and passes it to the harness unchanged.

Until a provider's models are known, a note above the list says so ("Discovering
models...", "Model discovery failed: ...", "Models not discovered yet"). The list then
offers only "Provider default", the current value and "Custom...". If the provider is being
discovered again, the note shows and the last discovered models stay listed. The list
updates while it is open when discovery finishes.

Opening an agent row's picker starts discovery for the role's provider, including a
provider that is only changed in the unsaved overlay draft, when its models are not known
yet or the last discovery failed. The picker stays open and fills in when discovery
finishes. A saved settings change or an edited config file that assigns a provider
still discovers it in the background. The same cache, timeout and failure rules apply.

### Model check at startup

When the daemon starts, it checks the configured models in the background and does not
wait for the check. Only providers that some role uses are asked. They are asked in
parallel, with 10 s each.

A model the harness does not report gets a warning ("... is not among the models ...
reports; it is passed ... unchanged"), and patok still passes it to the harness. The check
only warns: the harness is the authority on which models it accepts. A harness that cannot
be asked gets "<harness> models not checked: <reason>".

A trailing `[...]` suffix such as `sonnet[1m]` is ignored when comparing. Codex's hidden
models count as known. Warnings go to the daemon log: stderr, or `engine.log` next to
`engine.sock` when the daemon is detached. They can appear shortly after start. The check
uses the settings as they were at startup, so later edits do not re-run it (they can still
trigger discovery, see above). Shutdown cancels it and kills any harness it started.

### Model cache

Discovered models are cached in `$XDG_CACHE_HOME/patok/models/<slug>.json`, else
`~/.cache/patok/models/<slug>.json`. An entry is fresh for 24 h and only while the
harness `--version` matches (the first output line with a version number, so a notice printed
ahead of it does not change the key). Deleting the file forces a new discovery at the next start.
`RUST_LOG=debug patok daemon` logs each model-cache hit and miss with its reason.

Only model ids, display names and visibility are stored. The rest of Claude's response
contains account data and is never stored or logged. There is no refresh command and no
setting for this.

## Install

Supported platforms: macOS (arm64, x86_64) and Linux (x86_64).

```sh
curl -fsSL https://patok.dev/install.sh | sh
```

The script downloads the latest release archive, verifies its SHA-256 against
the release `checksums`, and installs the `patok` binary to `~/.local/bin`.
Make sure that directory is on your `PATH`.

## Task list

The interactive task list shows one line per task. A row too long for the
frame ends in `…`; the task reader shows the full text. While the list
overflows the frame, a scroll bar appears on the frame's right border;
clicking it jumps to that position without moving the focus, and it is hidden
when the frame is collapsed to a single line. A left click on a row
selects it, focusing the list first if another frame has the focus, and a
click on the already selected row opens the task reader. `Space` with the
task list focused opens the task reader on the selected task -- done, running
or pending -- a fixed-size popup showing the task's full text, word-wrapped.
The title shows the task's ID, its state and its position (`3/7`).

Inside the reader: `↑`/`↓` (or `j`/`k`) and the mouse wheel scroll one line,
`PageUp`/`PageDown` scroll a page, and while the text overflows a scrollbar
shows the position and a line-range readout (`1-12/48`) shows on the popup's
bottom border. `←`/`→` (or `h`/`l`) show the previous or next task, starting
at the top of its text and stopping at the ends of the list. `e` opens the
edit dialog for a pending task; for a done or running task it does nothing
and is not advertised. `Esc` or `Space` closes the reader, leaving the list
cursor on the task last shown. The footer buttons are clickable, and keys
and clicks do not reach what is underneath. While the task list changes
underneath, the reader stays on the same task and closes if that task is
removed.

## Manage tasks

`patok tasks` changes the project's `TASKS.md` from the command line. `-d/--dir`
picks the project (default: the current directory).

```sh
patok tasks add "Write the release notes"
patok tasks remove T3.1
patok tasks edit T3.1 "New description"
patok tasks move T3.1 up      # or down
patok tasks indent T3.1
patok tasks outdent T3.1
patok tasks list
```

`add` appends a task at the end with a generated id (`T<N>.1`, where `<N>` is one past the highest group number among `T`, `R` and `D` tasks) and prints it.
`list` prints every task, id first.

IDs may carry an `R` prefix, used for tasks that fix review findings. Every command accepts such an ID, and renumbering keeps the prefix. `add` keeps a `T` or `R` ID that already starts the text, and otherwise generates `T<N>.1`.

`remove` and `edit` work on pending tasks only; `edit` keeps the id.

`move`, `indent` and `outdent` reorganise pending tasks. `move` swaps the task
with its pending neighbour and joins that neighbour's group when it crosses a
group boundary. `indent` moves the task to the end of the previous group.
`outdent` splits the task, and the tasks after it in its group, off into a new
group. All three renumber the pending ids and print the resulting pending tasks:

```
Moved task T3.1 up.
T1.1 one
T2.1 three
T2.2 two
```

Completed tasks and the in-progress task are never changed; a command that
would touch them fails with an error. When an engine runs for the project,
changes go through it, so they are applied under its lock and are refused while
a planner run is active. Otherwise the file is edited directly.

## List running daemons

`patok ps` lists every patok engine daemon running on this machine for the
current user. It covers all projects, so `-d/--dir` has no effect.

```sh
patok ps
```

```
PROJECT               STATE    TASKS  UPTIME      PID   VERSION
/home/me/src/api      running  3/5    1 h 05 min  42    0.1.0
/home/me/src/website  idle     0/12   12 sec      1234  0.1.0
```

STATE is one of `idle`, `planning`, `running` or `discovering`. TASKS is
done/total. A `-` means the value is unknown. With no daemons it prints
`no running daemons`.

```sh
patok ps --json
```

prints a JSON array with the same fields. `uptime_secs` and `pid` are numbers,
or `null` when unknown. With no daemons it prints `[]`.

```json
[
  {
    "project": "/home/me/src/api",
    "state": "running",
    "tasks": { "done": 3, "total": 5 },
    "uptime_secs": 3900,
    "pid": 42,
    "version": "0.1.0"
  }
]
```

```sh
patok ps --watch
```

keeps running and follows daemons as they start, change and stop. On a
terminal it redraws the table in place; press Ctrl-C to quit. When stdout is
piped it prints one line per change:

```
added /home/me/src/api state=running tasks=3/5 pid=42 version=0.1.0
changed /home/me/src/api state=idle tasks=5/5 pid=42 version=0.1.0
removed /home/me/src/api
```

```sh
patok ps --watch --json
```

prints one compact JSON object per line: the same fields plus `"event"`
(`added`, `changed` or `removed`). A `removed` object carries only `event` and
`project`. It never redraws, even on a terminal.

### How daemons are found

Each daemon listens on `<runtime root>/patok/<project dir>/engine.sock`, where
the runtime root is `$XDG_RUNTIME_DIR`, else `$TMPDIR`, else `/tmp`. `ps`
scans for these sockets and lists the ones that answer. Stale sockets are
skipped and nothing is deleted.

Once listening, the daemon writes `meta.json` next to the socket (project
dir, pid, start time, engine version) and removes it on clean shutdown. `ps`
reads the pid and uptime from it, so those show as `-` if it is missing.
`--watch` notices daemons that start or stop while it runs; a crashed daemon
drops out when its connection ends.

`ps` attaches as an observer, so watching a daemon does not keep an idle
daemon alive. It still shuts down on its idle timeout as if nothing were
attached.

## Headless mode

`patok headless` runs the build without the terminal UI: it attaches to the
project's engine (spawning it when none runs), starts the build in sprint
mode for that session only, streams the agent output to stdout line by line,
and exits 0 once every task is done, 1 when the build fails. `--color`
colors the streamed lines with the shell's theme colors.

```sh
patok headless --profile cheap
```

`--profile NAME` runs that one build session with the named profile selected
in place of the configured one. It applies to this session only, for every
task and role of it, and writes nothing: no config file changes, the central
settings stay as they are, and attached shells keep showing the central
profile. The named profile wins even over a `profile` set by a config file;
`default` means no profile (the top-level values apply). A name that is not
a defined profile exits 1 with an error naming the profile and listing the
available ones, before any task starts. If a build is already running on the
engine when headless attaches, the run exits 1 saying the profile cannot be
applied, and that build and the engine are left running. Without the option
the behaviour is unchanged.

## Groupwise research and planning

With `groupwise_research` enabled, patok runs one research session for each group
(tasks with the same leading number) before its first task, and reuses that
report for the group's other tasks. This avoids redundant research across tasks
that belong together. The default is off. The group research prompt asks for at
least one investigation question per task (at least 3 in total) and requires
every question, answer and additional finding to start with the task ID(s) it
applies to, or `shared:` when it applies to the whole group.

The saved report lives in `<data_dir>/group-research-<number>.json`, holding
the report text and the covered (task ID, description hash) pairs. It is reused
when the task's ID and description hash match; otherwise a new session runs for
the changed group. A group of only Simple-classified tasks with
`skip_research_for_simple` on is skipped entirely.

With `groupwise_plan` enabled (requires `plan_enabled` to be on), patok runs one
plan session for each group before its first task, and reuses that plan for
the group's other tasks. Each builder implements only its own task from the
group plan. This avoids redundant planning across tasks that belong together.
The default is off.

The saved plan lives in `<data_dir>/group-plan-<number>.json`, holding the plan
text and the covered (task ID, description hash) pairs. It is reused when the
task's ID and description hash match; otherwise a new session runs for the
changed group. The plan gate also requires every task ID of the group to start
at least one entry in the File Operations section and one in the Verification
section (leading list markers are allowed); a plan that leaves an ID out is
rejected with the missing IDs named in the retry prompt. A plan rejected twice
fails the current task and saves nothing.

Enable either option in the settings overlay: add `groupwise_research = true` or
`groupwise_plan = true` under `[daemon]` in your config, or toggle them in the
overlay's Research and Planner sections.

## Agent tabs

When a role runs two or more agents, the output frame shows one tab per agent
plus `orchestrator`, which comes first and is selected by default. A tab's
title is the agent's name without a number (`claude-sonnet`, `vibe`) plus a
static status symbol: `●` while the agent runs, `✓` once it is done, `✘` when
it failed, was cancelled or returned a blank result; `orchestrator` carries no
symbol. Identical agents keep identical names. With multipass review an agent
shows `✓` only after its last pass -- the symbol never flips between passes.
With the frame focused, Left and Right switch tabs; clicking a tab does too.
The view never moves by itself: a tab you picked stays picked. One agent means
no tabs.

The `orchestrator` tab is the main output stream itself: the earlier history
continues there, followed by the orchestrator's output without an
`[orchestrator]` prefix. An agent's own output -- prompt, text, tool lines --
shows only on that agent's tab, not as `[n]` lines in the main stream; the
agent started and finished lines stay in the main stream. Once the members
are announced, the engine emits one status line to the main stream,
`Waiting for N sub-agents to finish…`; it is not repeated on the agent tabs,
and headless output and `orchestrator.log` show it too. Every fan-out gets
fresh tabs, also for the same role with the same providers and also after a
fan-out in which all agents failed.

In headless mode, each agent output line of such a run starts with `[1]`, `[2]`
or `[orchestrator]`, and is printed once the line is complete.

## Agent output

While the output overflows its frame, a scroll bar appears on the frame's
right border; clicking it jumps to that position without moving the focus,
and it is hidden when the frame is collapsed to a single line.

Text in the output frame is selectable with the mouse: press the left button
on the output text and drag to highlight a range, and releasing the button
copies it. The copy holds the output content only -- no frame borders, scroll
bar or task list cells -- with rows wrapped from one output line joined back
into that line and trailing padding trimmed; thinking text copies as
rendered, with its markdown markers stripped. The selection is anchored to
the content, so output streaming in or the view auto-following during the
drag does not change what is selected, and the highlight follows the text.
The next click, a tab switch or a terminal resize clears the highlight; a
click without a drag, the wheel, the scroll bars, the tabs and open modals
behave as before. Releasing shows a short "Copied N lines" message.

The copy goes two ways: an OSC 52 sequence written to the terminal, and the
text piped to the first available of `wl-copy`, `xclip`, `xsel` or `pbcopy`.
A terminal without OSC 52 support needs one of those helper tools on the
PATH; tmux needs `set-clipboard on` for the OSC 52 route to reach the outer
terminal. Either way the copy never blocks the UI and never fails when no
route is available.

Each agent's started line (`Builder started (mock)`, ...) is followed by the
full prompt the session was sent, printed in the theme's notice colour (yellow
by default), one output line per prompt line with blank lines kept. In a
multi-agent run the prompt shows on the agent's own tab (the orchestrator's on
the main stream); it also appears in `patok headless`, in replayed events on
reattach, and in the history `output.log` and `events.jsonl`, but not
`orchestrator.log`. The TUI shows no prefix; headless output and `output.log`
keep the `[n]` prefix of the owning agent. The system prompt is not shown;
Codex and Vibe prepend it inside the provider. The output line limit
(`output_line_limit`, default 10000) still applies, so a long prompt pushes
older lines out sooner; `events.jsonl` keeps everything.

## Messages

Transient status messages (busy refusals, quit progress, run-mode changes)
show in their own **Message** frame instead of replacing the bottom button
bar. The frame looks like the task list and agent output frames and sits
below the task list, above the button bar and above the minimized interactive
session line; the output and task frames give up its rows. It exists only
while a message is set -- once the message clears, the frames take the rows
back. Opening or closing a window -- the m menu, the settings overlay, the
theme picker, the stop dialog, the interactive picker, the add and edit
dialogs, the delete confirmation or the task reader -- keeps the message: it
stays until it is hidden, replaced, or what it describes ends.

The text wraps to the frame width. Unfocused, the frame shows at most 3 text
lines and ends the last one in `…` when there is more. The button bar below
always keeps its buttons, with or without a message.

While a soft stop is pending or an engine restart is in flight, the message
says only what is happening -- the key instructions move out of the text into
the button bar, which shows the state's own buttons for as long as the state
lasts: a pending soft stop shows clickable `[ Esc ] resume` and
`[ q ] interrupt` buttons, an engine restart shows `[ d ] detach`. The keys
keep working exactly as the buttons do, and the buttons disappear when the
state ends -- the stop is cancelled or completes, or the restart moves past
its soft-stop phase. A pending soft stop also keeps the main view navigable:
scrolling the agent output, moving the task list cursor, editing a task with
`e`, deleting the selected task with `d` (with the task list focused; detach
lives in the `m` menu), moving or indenting tasks with Shift+H/J/K/L and
opening settings with `?` all behave as during a normal run, the done and
running refusals included; `a` opens the add-task dialog exactly as during a
running build (the dialog's agent checkbox stays disabled while the stop is
pending), and only Enter and `r` do nothing. A shell that
reattaches during a pending soft stop, or a
second shell attached alongside the one that requested it, shows the same
message and buttons, with the same keys, until the stop is cancelled or
completes. The top-left status on the pipeline rail reads `Stopping` while a
stop or restart is winding down, in the same colour as `Running`, since the
engine is still busy.

The frame's top-right corner carries a clickable `[x]` button -- a mouse
button, not a key binding. It only hides the message and changes no other
state; the next message shows the frame again, even when its text is
identical to the hidden one.

The frame joins the focus cycle: Tab cycles the agent output, task list and
message frames while a message is visible -- output and tasks only while none
is -- and a click inside the frame focuses it, like the other frames. The
focused message frame takes the room for the whole text, ending the last
visible line in `…` when it still does not fit; it does not scroll. A new
message never takes focus. When a focused message frame disappears -- `[x]`,
Enter, or the run it describes ending -- the focus returns to the frame that
held it before.

In the compact view -- when the terminal is short enough that the frames
collapse to single lines -- the unfocused message frame collapses too: one
rule line with the start of the text (newlines and repeated whitespace
flattened, the tail cut with `…`) and the `[x]` button at its right end.
Clicking the line or tabbing to it opens the frame, which then takes all the
free space while the output and task frames collapse to one line each. The
compact decision is made from the frames' height before the message is carved
out and never depends on the focus, so opening and closing the frame does not
flip the view between compact and roomy.

## Review

Reviewers are read-only: they can read, list and search files, but they change
nothing and run no commands, so they do not run the build or tests themselves.

Every review also checks completeness against the task, not only the correctness
of what was built: required work that is missing or partly done is a `high`
finding (SPEC section 10).

With groupwise review on, the group's last task's review covers the whole group:
its prompt lists the ID and description of every covered task, each task's build
claims (or that they are missing) and every plan the tasks were built from (the
group plan, a redone group plan or per-task plans), and requires each task and
each plan entry to be checked, so nothing is lost between build sessions. This
applies to the combined, integration, multi-agent member and orchestrator
reviews; per-file reviewers stay limited to their one file. A review of a single
task that has a group plan checks that task's entries completely; entries of
tasks not yet built are not missing. Such a review covering deferred tasks is
never skipped as simple or by learned confidence, because it is the only check
of those tasks' work; `review_in_loop = false` and a disabled review stage still
skip it (SPEC section 10).

### Multi-agent review

With `reviewer_extra_agents` configured, all reviewers run in parallel, read-only.
Agent 1 then runs again as orchestrator, and only its report counts (SPEC section 6).
Failed reviewers are skipped with a warning, while the review fails if all of them
or the orchestrator fail. With multipass, each reviewer does its own passes first.
Member files are suffixed with `-N` where N is the agent index.

A finding qualifies if its severity is at least `review_task_severity` (`high`,
`medium` or `low`; default `medium`) and its confidence is at least
`confidence_threshold` (default 0.5). Other findings are only recorded in the
review report.

For each qualifying finding, patok adds a task `R<group>.<next number>` after the
last task of the reviewed task's group. The reviewed task is committed, and the
group stays open (it is not pushed) until a review finds nothing qualifying. R
tasks run like any other task, and the group's last one is always reviewed.

`review_fix_rounds` (default 2) caps the rounds of R tasks per group; 0 adds
none. Qualifying findings left after the last round fail the review. The count is
kept in `<data_dir>/group-fix-<number>.json` and survives restarts. A failed
reviewer session or a report without a findings block adds no task.

## Uninstall

Remove the binary and the per-user data directory:

```sh
curl -fsSL https://patok.dev/install.sh | sh -s -- --clean
```
