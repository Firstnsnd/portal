# Portal AI Assistant — File Agent + Session Control

The AI drawer's **Agent mode** lets the model read and edit files directly,
see the window's terminal sessions, and — with explicit human approval —
run commands in them and manage tabs/panes. This document describes what it
does, the safety model, and the known risks. The composer input recalls
sent history with ↑/↓ (shell-style, multiline caret motion unaffected).

## One conversation, two capability modes

Every tab has ONE continuous AI conversation. **Chat / Agent** at the top of
the drawer is a capability switch over that single conversation: the
transcript, wire history, tool cards and streaming state are shared and
continuous across switches.

- **Chat** — no tools advertised; the command-assistant prompt (suggests
  commands as ```sh blocks; Run → manual confirm executes them).
- **Agent** — the file tools + session tools below, plus the agent prompt.

The switch is disabled (with a tooltip) while a turn is running: the shared
conversation must not change capabilities mid-turn.

## Tools

| Tool | Arguments | Approval | Effect |
|---|---|---|---|
| `list_dir` | `scope`, `path` | none | Directory listing (name, type, size) |
| `read_file` | `scope`, `path` | none | Read a UTF-8 text file (≤ 2 MB) |
| `write_file` | `scope`, `path`, `content` | diff modal, auto-apply eligible | Create or fully overwrite a file |
| `edit_file` | `scope`, `path`, `old_string`, `new_string` | diff modal, auto-apply eligible | Replace exactly one unique occurrence |
| `list_sessions` | — | none | Fresh roster of this window's tabs/sessions |
| `switch_tab` | `tab_id` | **none** | Pure view change; the user sees it immediately |
| `close_tab` | `tab_id` | action modal | Shut a tab down; the window's last tab is refused |
| `run_command` | `command`, `session_id?` | **command modal — never auto-apply** | Type the command into one session, capture its output |
| `new_tab` | `cwd?` | action modal | Open a local tab; an inaccessible `cwd` is refused without raising permission dialogs |
| `connect_host` | `name` | action modal | Open a tab connected to a **configured host entry matched by exact saved name** |
| `split_pane` | `tab_id?`, `direction?` | action modal | Split a pane (horizontal default) |
| `reconnect_pane` | `session_id?` | action modal — never auto-apply | Ask the user to reconnect a disconnected SSH session with its saved host config |

- **File tools act on the focused pane's host.** The active tab's selected
  pane decides where file operations land: an SSH pane targets its own
  remote host through an SFTP channel opened **on that very connection**
  (no second connection, no re-auth — a 2FA session is untouched; the
  channel opens when the session connects and closes with it), a local pane
  targets the machine Portal runs on. The channel open retries transient
  failures (slow server, momentary channel refusal) every 5 s for the
  session's lifetime; a server that definitively rejects the `sftp`
  subsystem is not retried. The endpoint is resolved **at each call**: if
  the session is still connecting or its channel is still opening, the call
  waits for it (up to 45 s) and proceeds once it is ready — a run started
  just before the connect finished is not stranded. A session that is
  disconnected or errored fails the call immediately with the session's
  reason — as does one whose server definitively rejected the `sftp`
  subsystem (no channel can ever open on it), and a channel that drops
  mid-request fails that call with "the
  remote session's SFTP channel just went away; try again" (the next call
  re-resolves). The `scope` argument is **optional**:
  omitted (the normal case) means the focused pane's host; pass `local` or
  `remote` only to explicitly cross over. A remote-targeted call with no
  remote host fails with an explicit error — it never
  falls back to writing locally, and Portal never connects implicitly. The
  SFTP dual-panel (file browser) is not consulted: browsing a remote there
  does not redirect the agent. Diffs for remote writes ride the same
  channel (the before/after is read over SFTP).
- **When the remote host is not connected yet.** The drawer keeps one
  quiet context line directly above the composer — which host (or "this
  machine") the agent acts on. A status suffix joins it ONLY while the
  remote side is not ready: host still connecting, SFTP channel still
  opening (both: file tools wait for it), server does not support SFTP
  (from the host's own subsystem probe), or disconnected — the last with a
  **Reconnect** button and the session's own reason on hover (the button
  only queues the intent: the same guarded reconnect path as the banner
  runs, so protected hosts verify the owner and local panes are refused).
  When everything is fine the line shows just the host — nothing competes
  for attention. The model sees the session's state in its system prompt
  and can propose `reconnect_pane`, which surfaces the same action-modal
  approval — Portal never re-dials on its own.
- Reads are capped before re-entering model context (40k characters for
  `read_file` results, 500 entries per listing).
- `edit_file` verifies `old_string` matches the file's **current** content
  exactly once, both at plan time and again at apply time (drift guard).

## Safety model — approval matrix

Portal's rule — *the AI never acts without the user* — is enforced
structurally, per tool class:

- **File writes** show the real on-disk diff (absolute path, scope badge,
  byte counts) in a modal; **Apply** writes, **Reject** feeds "the user
  rejected this change" back to the model. The modal renders statistics and
  a preview; **Open full diff** lifts the complete diff into a **full-window
  review surface covering the content display area only** (the real tab bar
  and status bar stay visible; the nav sidebar, terminal, and AI drawer are
  covered while it is open and return when it closes via the surface's ✕;
  the file list takes the sidebar's slot and tone,
  the diff the terminal's; line numbers for both sides, `+N −M` header) that
  carries its own
  Apply/Reject in a footer styled like the tab bar while the same approval is
  still pending, so a large change
  can be reviewed and decided in one place. **Auto-apply** (session-scoped,
  default OFF) skips *file-write* modals only; applied writes still leave a
  card in the transcript.
- **Multi-file turns stay readable.** Consecutive file operations in one
  turn — reads, listings and writes alike — share a single transcript bubble
  listing every file touched (scope, path, per-file status and `+N −M` for
  writes, combined totals in the header; a read-only run carries no stats
  and no diff-viewer entry points, and any non-file tool or text reply
  splits the run). The
  full-diff viewer is a two-column takeover surface: the file list on the left
  (path + stats, current row highlighted, in the sidebar's slot and tone), the
  selected file's complete diff on the terminal-toned body — clicking a row
  switches it (write rows only; reads have no diff to show). Diff text is
  selectable: dragging selects lines and the
  right-click menu offers send-to-AI (into the composer), copy selected, and
  copy whole diff (the complete diff, not just the rendered tail). From a
  pending approval,
  Apply/Reject ride along in the viewer's footer.
- **`run_command` is NEVER bypassed by auto-apply.** Every call parks on a
  modal that shows the target session (`tab N · session M (host)`) and the
  exact command line before anything is typed; only **Apply** arms it. This
  is the hard safety rule, enforced in the approval routing and pinned by a
  dedicated end-to-end test (`run_command_parks_for_approval_even_with_auto_apply`).
- **Structural actions** (`close_tab`, `new_tab`, `connect_host`,
  `split_pane`) each park on an action modal describing exactly what will
  happen; the last tab of a window cannot be closed at all.
- **Skills are two gated surfaces.** *Snippet skills* (`run_skill`) expand a
  saved command template and park on the command modal showing the fully
  expanded line — parameters resolved, nothing hidden. *File skills*
  (`load_skill`) are markdown instruction files the user keeps on disk:
  a roster (name + source + description only) is injected into the system
  prompt, and the model pulls one in by name. Loading parks on a command
  modal showing the source path and a 2000-char body preview; **Apply**
  feeds the body into the conversation as guidance-only text — nothing is
  executed by the load itself, and every command the skill's instructions
  suggest still goes through its own `run_command` approval. Unknown or
  ambiguous names fail before parking (self-correctable error, no modal).
  The deterministic way in is the composer's slash command, Claude
  Code-style: typing `/name args` opens a completion popup above the
  input box (filtered from the local library; ↑/↓ move the highlight,
  Enter or a click inserts `/name `, Esc dismisses until the draft
  changes). Sending an unambiguous `/name` is expanded client-side — the
  runner swaps the wire message for the typed line plus the skill body,
  so no load-skill modal appears (the user picked the skill themselves),
  the transcript still shows exactly what was typed, every command the
  body suggests still goes through its `run_command` approval, and the
  skill-stats entry records the typed line as the trigger. Chat mode
  expands the same way; unknown or ambiguous tokens are sent verbatim
  (the Send button always sends the raw draft). Skills live in two layers — the global library
  (`<config_dir>/skills/`, created at startup; the skill browser's footer
  shows the path and opens the folder in the OS file manager) and a
  project layer (`.portal/skills/` next to
  the focused session's cwd; on an SSH pane the remote layer, scanned over
  SFTP on the runner thread) — with project shadowing global on name
  collisions. The project layer is never created implicitly. The drawer
  keeps the conversation primary and the library out of the drawer
  entirely: a small icon entry floating just outside the composer input
  box's top-right corner (hover wash + pointing-hand cursor; it allocates
  no layout space) opens the **full-window skill browser** — the diff
  viewer's takeover shape covering everything left of the drawer, with
  the library itself as its left column. The browser's listing covers the
  LOCAL layers only (global + local project; an SSH-focused tab scans
  with an empty cwd, so its remote project layer drops out — the roster
  the model sees is unaffected). The header carries the title with the
  library size beside it (`FONT_XS`, dim — the meta tier), the selected
  skill's path, and a Source/Rendered toggle: **Source** (default) is the
  raw markdown as fixed-height mono lines, **Rendered** is the same
  markdown renderer the transcript uses (code blocks appear as plain
  cards — skills never offer Run/Copy). Rows follow the house list
  shape — a 12pt mono name over a 10pt dim description, both
  middle-truncated so nothing can push past the column edge; selection is
  the standard accent wash. Both faces cap the body at the load-skill
  budget (40k chars / 4000 lines with a tail note) and join the
  drawer-wide selection capture, so a drag selects text and the
  right-click menu offers send-to-AI / copy. The footer's **Ask about
  this skill** pre-fills the composer and closes the browser; the folder
  shortcut rides along. ✕ is the only exit — it closes back to the
  conversation, and an empty library keeps the browser open so ✕ stays
  reachable. A skill's
  body leaves the wire history when the 160-item trim reaches it;
  reloading re-prompts for approval, by design.
- **Tool results are scanned for secrets — warn-only.** `read_file` and
  `run_command` results are scanned for secret-shaped content (private
  keys, API tokens, password/credential lines, credentials in URLs, JWT
  and bearer tokens, long secret-looking hex strings, credential-shaped
  environment lines) *after* the size caps are applied — the scan covers
  exactly the text the model receives; anything past a cap is neither
  scanned nor warned about. A hit never blocks, redacts or parks: the
  result reaches the model unchanged, prefixed by a note telling the model
  not to echo it verbatim or store it via `save_memory`, and the tool card
  grows a warning-colored ⚠ badge (hover names the category). False
  positives are expected — the mitigation is the badge and the note, never
  interception.
- **Usage is observable, locally only.** Memory entries count how many
  prompt injections matched them (`use_count`, shown in the settings
  manager alongside a 30-day-unused hint), and every approved `load_skill`
  is recorded to a local versioned stats file (`ai_skill_stats.json`,
  0600 — name, count, last use, last path; keyed by normalized skill name
  so the project layer keeps its history). Each record also carries
  **attribution**: the trigger (the first line of the user query the run
  started from, clipped to 120 characters) and the ids of the memory
  entries injected into that turn's prompt. The Skills view's hover names
  both — trigger and resolved memory texts (a since-deleted entry reads as
  "(deleted)") — and the settings memory manager's rows hover the other
  way, listing which skills' last load an entry influenced. Privacy note:
  the stored trigger is a single prompt line in a 0600 local file. The
  Skills view shows each skill's `N uses · unused Xd` line, warning-colored
  after 30 idle days. Nothing here leaves the machine.
- **Reads and `switch_tab` need no approval** — they touch nothing beyond
  the model context or the window's active-tab pointer.
- **`connect_host` accepts configured names only.** The model cannot make
  Portal connect to an arbitrary host or supply credentials; an unmatched
  name fails with the list of configured names.
- **Window binding.** Every session request carries the originating
  window's viewport id; the GUI-side executor refuses requests whose window
  no longer exists or does not match, so one window's drawer can never
  steer another window.
- **Labels only.** The roster and every tool result carry display labels
  (`tab 12 "Terminal 12"`, `user@prod-01`, state, cwd) — never credentials.
- **Shell history hygiene.** An AI-run command is wrapped in sentinel
  printers; the wrapper itself is kept out of the shell's history and the
  history write-back records the *bare* command, so up-arrow recalls exactly
  what a native keystroke would have.
- **Stop semantics.** Stop is checked *during* a model request too: the
  streaming read loop polls the abort flag between chunks (connection closed
  when set) and the run finalizes as stopped, not failed; the request also
  carries bounded connect (15s) and inter-chunk read (180s) timeouts so a
  stalled connection cannot wedge the run. Abort while an approval modal is
  open counts as Reject. Abort while a command's output is being captured
  detaches the output tap immediately (guarded so a newer run's capture is
  never removed) and reports the partial output as "stopped by the user". A
  command that never prints its completion marker is reported as partial
  after 120s.
- Local writes use an atomic replace that preserves the file's permissions;
  remote writes go through the SFTP task like any other transfer.
- The API key is fetched from the system keychain as before and never logged.

## Session awareness & addressing contract

The system prompt embeds a roster of the hosting window's tabs/sessions —
stable ids, titles, active/focused markers, kinds, hosts, states, working
directories. The contract the model is held to:

- Address sessions and tabs **only** by ids taken from the roster or a fresh
  `list_sessions` result; never guess or invent ids.
- Ids are unique across the whole process (tabs and sessions share one
  counter) and valid for the process lifetime only — they are not persisted;
  session restore assigns new ones.
- A stale id produces a recoverable error listing the ids that DO exist,
  prompting a fresh `list_sessions`.

### Terminal snapshot

Each send embeds a bounded snapshot of the **focused pane's** terminal: the
live viewport (≤ 2 000 characters), the scrollback just above it (last
60 rows / 2 000 characters) and up to three recently finished long jobs
(exit code + duration only — no command text). Settings → AI
"terminal context" gates the whole block (default on); it is captured at
send time (or, for a run-feedback turn, when the command lands) and frozen
into the system prompt. While the pane is on the **alternate screen**
(vim, htop, a pager), the viewport is suppressed — a full-screen TUI is
redraw noise — and the prompt renders a note explaining that instead; the
scrollback and jobs are unaffected (alt-buffer scrolling never reaches
scrollback).

## History management & wire degradation

- The wire history is trimmed to the last 160 items by dropping **whole
  turn groups** from the head — an `AssistantToolUse` is never separated
  from its `ToolResults`. The displayed transcript is never trimmed.
- Chat-mode turns advertise no tools; any tool-carrying history is degraded
  to plain text echoes (tool name + argument summary, capped) on **both**
  backends, because Anthropic rejects tool history without a `tools` block
  and OpenAI-compatible servers vary in their `role:"tool"` support.

## Known risks

- **Prompt injection.** File content *and command output* are model input;
  a malicious file or command can contain instructions the model may follow
  and turn into tool calls. The mitigations are structural, not textual:
  every effective action still passes a human gate — diff modals for file
  writes, the command modal for every `run_command` (auto-apply never
  bypasses it), action modals for tab/pane/host changes. Treat auto-apply
  as "I have reviewed the task scope"; keep it off when browsing untrusted
  content. Model-side hardening is best-effort only and cannot be relied
  upon.
- **Model tool support.** The agent uses native tool calling (OpenAI
  `tools`/`tool_calls`, Anthropic `tools`/`tool_use`). Models without tool
  support fail with the provider's error (typically HTTP 400) surfaced in
  the drawer; there is no text-protocol fallback.
- **Blocking waits.** Stop takes effect at turn/tool boundaries; a model
  request or an SFTP round-trip in progress finishes (or times out) first.
  Waiting on a command's output is interruptible immediately (the tap is
  detached); waiting on an approval ends the turn as Reject.
- **Large diffs / long outputs.** Approval previews and tool cards cap the
  rendered diff with a hidden-lines note; the full diff (up to 4 000 lines,
  with an explicit "N more lines not shown" note beyond that) is reachable
  through **Open full diff** (the full-diff review surface), and the full
  before/after is still what gets written. In a multi-file group the viewer
  shows one file at a time —
  switch via the left-hand list. `run_command` feedback keeps the last 4000 characters of output
  and marks partial output after the 120s completion timeout — verify
  long-running effects directly in the terminal.

## Manual smoke checklist

With a real model configured (Settings → AI) and a throwaway directory:

1. **Local write**: Agent mode → "create /tmp/portal-agent-test/hello.txt
   containing a greeting" → approve the diff → file exists with the content.
2. **Local edit**: "append today's date to hello.txt" → the model should
   `read_file` first, then `edit_file` → approve → verify content.
3. **Reject path**: ask for a further edit → **Reject** → the model should
   acknowledge and not re-attempt the same edit.
4. **Remote**: connect SFTP → "append a comment line to <remote file copy>"
   → approve → refresh the SFTP panel and verify the remote content.
5. **Auto-apply**: enable the switch → a write lands without the modal but
   with a transcript card.
6. **Stop**: start a multi-step task → press Stop → the run ends at the next
   boundary; no pending approval should linger.
7. **Roster**: "列出当前打开的会话" → a `list_sessions` card with ids.
8. **Switch tab**: "切到 tab N" → the window switches immediately, no modal.
9. **Run a command**: "在 <会话> 执行 df -h" → a command modal shows the
   target and the exact command → **Apply** types it into that terminal and
   the output comes back as a tool result; **Reject** tells the model and
   nothing is typed.
10. **Auto-apply never bypasses commands**: with auto-apply ON, a
    `run_command` still shows the command modal.
11. **Structural actions**: "新建一个 tab" / "连接 <主机>" / "分屏" /
    "关闭 tab N" → action modals; the last tab cannot be closed.
12. **Stop mid-command**: ask it to run `tail -f <file>` → Apply → Stop →
    the run ends with partial output and the terminal behaves normally
    afterwards.
13. **History continuity**: chat about a topic → switch to Agent → the
    earlier turns are still visible and referenced (one conversation).
14. **Skills surface**: the icon floating just outside the composer input
    box's top-right corner (hover wash) → the full-window skill browser
    opens at the diff viewer's position (library = left column, the
    header shows title + count + the selected skill's path); Source mono
    lines by default, the Rendered toggle re-renders the markdown; drag
    two source lines → right-click offers send-to-AI; **Ask about this
    skill** → back to the conversation with the ask prompt pre-filled;
    ✕ → back to the conversation (with an empty library the browser
    stays open so ✕ remains reachable); the browser footer opens the
    skills folder.
15. **Failed turn recovery**: point the base URL at a dead port (or stop
    your gateway) → send → the error line shows and **Send unlocks
    immediately** (no endless spinner); fix the endpoint and send again →
    the run proceeds and the error is gone.
16. **Slash skills**: type `/` in the composer → a completion popup opens
    above the input box listing the local library; `/de` filters it;
    ↑↓ move the highlight (the terminal panes never grab the
    keystrokes); ↵ completes `/name ` without sending; Esc dismisses
    until the draft changes; an exact name + ↵ sends directly; the sent
    turn shows the typed line in the transcript while the skill body
    drives the run, and a suggested command still opens the Run
    confirmation; Settings → Skills shows a new entry whose trigger is
    the typed line; chat mode expands the same way; an SSH-focused tab
    expands a remote-project skill typed by full name.

## Implementation map

- `crates/portal-core/src/llm/` — tool-aware wire format + SSE tool-call accumulators
  (`stream_chat_with_tools`); `degrade_tool_history` + `trim_history`
  (`MAX_HISTORY_ITEMS`).
- `crates/portal-core/src/agent/` — UI-agnostic core: `tools.rs` (16 schemas + strict parsing
  + approval routing), `session.rs` (request channel, roster rendering,
  `ArmedCommand`), `runner.rs` (loop, approvals, command-output polling,
  the pre-turn file-skill scan/roster hydration, the slash dispatch that
  swaps the wire message for the expanded skill body), `skills.rs` (snippet
  skills), `skill_files.rs` (markdown file skills: frontmatter parsing,
  two-layer scan, roster, resolver, slash parse/expand), `skill_stats.rs`
  (file-skill usage
  stats: versioned local JSON keyed by normalized skill name, recorded
  when the user approves a load, with trigger + injected-memory-id
  attribution), `memory.rs` (knowledge memory: gated
  writes, scope-matched prompt injection, per-entry `use_count`,
  warn-only secret scan shared with tool results), `store.rs`
  (`FileStore`; `LocalStore`, `RemoteStore`), `diff.rs` (Myers line diff).
- `crates/portal-core/src/terminal/ai_capture.rs` — sentinel wrapping, output capture, display
  rewrite, `run_command_result` formatting.
- `crates/portal-core/src/terminal/digest.rs` — the bounded terminal snapshot
  (viewport / scrollback tail / finished jobs) rendered by `prompt_block`;
  alternate-screen viewports are suppressed with an explanatory note.
- `crates/portal-ui/src/app/ai_session_bridge.rs` — the GUI-side executor: roster snapshots,
  id resolution, request execution, command arming.
- `crates/portal-ui/src/ui/types/session.rs` — `TerminalSession::run_ai_command`, the single
  arming point shared by the Run-confirm path and the `run_command` tool.
- `crates/portal-ui/src/ui/views/ai_drawer.rs` — mode switch (locked while running),
  the composer corner entry that opens the skill browser (`skills.rs`:
  entry + TTL-cached library scan; `skill_viewer.rs`: the full-window
  browser takeover; `slash.rs`: the composer's `/` completion popup and
  dismissal latch),
  transcript, tool cards, the three-arm approval modal, auto-apply/Stop.
- `crates/portal-core/src/sftp/` — `ListDirSync`/`ReadFileSync`/`WriteFileSync` commands acked
  through a oneshot, bypassing the GUI-polled response queue.
