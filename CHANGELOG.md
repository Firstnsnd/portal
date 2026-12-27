# Changelog

All notable changes to Portal will be documented in this file.

## [0.19.18] - 2026-12-27

### Added

- **SFTP transfer resilience: auto-reconnect with full resume** - Large transfers no longer die with the connection. Every transfer runs inside a recovery loop: on a dropped link the task backs off exponentially (2/4/8/16/30 s ±20 % jitter, 5 attempts, cancellable at every step), re-establishes the transport (auth bounded to 60 s), and re-issues the *same job* — downloads continue from the `.portal-partial` sidecar's offset, uploads continue inside a `.filepart` temp name against the `.portal-upart` identity marker (size + mtime + target must all match, else a fresh start; a part already holding the full size finalizes without recopying), and directory transfers walk their queue again with already-matching targets skipped by size while collecting per-file failures (details capped at 5, everything counted) instead of aborting the queue. The progress bar shows the recovery as a **Reconnecting attempt n/5** phase (frozen bar in the warning color, speed/ETA read `--`); when retries exhaust, a failed strip appears at the panel's bottom with the job name, the error, and one-click **Resume** (re-issues the parked job over the same or a lazily re-established connection) or dismiss. Directory completions with failures surface a tally dialog (skipped count, failed files, "…and N more"); skipped-only completions stay silent. Uploads now shield identity end-to-end — the destination never shows a half-written file — and fsync-before-rename/close replaces the old fire-and-forget close; the completion rename is remove-then-rename (plain SFTPv3 rename refuses existing targets; posix-rename is unreachable through russh-sftp's session). Transfer artifact names (`.filepart`, `.portal-partial`, `.portal-upart`) are filtered from both panels' listings regardless of the hidden-files toggle. The SFTP connection path finally honors the settings' keepalive interval (previously hardcoded; the terminal's keepalive probe cap drops 30 → 3 to detect dead NATs sooner).

### Fixed

- **The left SFTP panel never showed a transfer progress bar** - Only the right panel rendered one (and on the full-view rect, not its own half). Both remote panels now render their own progress bar and failed strip anchored to their own panel rect, so two transfers can be watched (and cancelled/resumed) independently.

## [0.19.13] - 2026-12-25

### Added

- **Animated terminal backgrounds** - The terminal background image now plays animated files: GIF, APNG, and animated WebP decode to their full frame sequences (`image`'s animation decoders composite partial frames, so every frame is full-canvas) and advance by their own per-frame delays while the pane is open. Playback reuses one texture updated in place (`TextureHandle::set`), so frame switches never change the texture id and the paint path is oblivious to animation; still images behave exactly as before. Frames are capped at 4096px per side (downsampled to stay inside wgpu device limits) and the whole animation at a 256 MB decoded budget (~30 full-HD frames — beyond it the animation plays its truncated prefix). A failed decode is cached and logged once instead of retrying every frame.

### Changed

- **Vector icon system site-wide (Lucide, zero new dependencies)** - The ~90 scattered UI glyphs (`☰ >_ ↕ 🔑 🕙 ⚙ ● × ◉ ⚠ 🗑 ✕ ▶ ✓ ✗ 👀 ↻ 📂 📁 📄 ⤓ ✏ ❌ ✦ ‹ › ▲ ▼ …`) are replaced by [Lucide](https://lucide.dev) line icons (lucide-static **0.544.0 pinned**, ISC) rendered as epaint vector shapes: the SVGs are flattened to polylines at generation time (`make icons` → `scripts/gen_lucide_icons.py` → generated `src/ui/icons/lucide_data.rs`), and `src/ui/icons/` is a dumb interpreter — 24-unit scale, `PathShape` strokes, precomputed joint discs standing in for the round caps/joins epaint lacks. Size/stroke-width come from `IconStyle` presets per context (nav/toolbar 16·1.75, file rows 14·1.75, inline chips 12·2, tabs 14·2, dialogs 20-24·1.5, empty states 32·1.5, primary buttons 16·2); call sites never hand-tune either value. No icon font (epaint strokes can't vary width) and no raster textures (per-theme/hover recoloring would churn a texture cache). Status indicators stay filled dots (`icons::status_dot`); file rows classify by extension via `entry_icon` (code/archive/key/text, symlinks as Link2, folders with an accent wash behind the icon); clickable icons go through `widgets::icon_button` (≥16px click target, hover wash) and `+ New Host`-style prefixed buttons through `widgets::icon_text_button` (the `+ `/🔑 glyph prefixes are stripped from all seven languages). Toast level icons, search-bar prev/next/close, tab close/broadcast/ellipsis/new, drawer closes, delete/lock/forward badges, replay controls, history dots, AI role marks (Sparkles), the draggable orb, and the metrics rate arrows all migrate; text-width-budget participants stay glyphs by design (breadcrumb `…`, crosshair `↓x ↑y`, terminal content, `⌘` shortcut notation). Button-prefixed `+`/🔑 strings, two dead i18n keys (`batch_add_from_hosts`, `storage_keychain`), and the interim dead-code allows are removed; `docs/DESIGN_SPEC.md` gains a §3.8 icon chapter with the preset table, the ISC attribution, and a glyph-residue audit grep.

### Fixed

- **The agent's remote file channel survives a flaky first open** - The per-connection SFTP channel behind the agent's remote file tools was a one-shot attempt at connect time: a slow server or a momentary channel refusal (server under load, MaxSessions limits) left the session without a remote file endpoint until reconnect, and agent file calls on that host reported "no remote session connected". The channel open now retries transient failures every 5 s for the session's lifetime (each attempt bounded by the 10 s exec timeout, retries stopping the moment the connection dies), so the endpoint appears as soon as the server accepts a channel; a server that definitively rejects the `sftp` subsystem is recognized as final and not retried.

## [0.19.12] - 2026-12-25

### Added

- **AI file agent (Phase 1: direct file read/write)** - The AI assistant gains an **Agent** mode (per-tab toggle at the top of the AI drawer). Instead of suggesting commands, the agent reads and edits files directly through four tools — `list_dir`, `read_file`, `write_file`, `edit_file` — in a multi-turn tool-calling loop (up to 15 turns) against both the **local machine** and the **connected remote host over SFTP** (scope is per tool call; no remote session connected → the tools say so instead of connecting implicitly). Safety model unchanged: **every write shows a colored diff preview and requires Apply** (Reject feeds back to the model), a session-scoped **auto-apply** switch exists but defaults OFF, and reads run without approval. Each tool call leaves a transcript card with scope badge, path, status, and an inspectable diff; a Stop button aborts at turn/tool boundaries (an abort while an approval is pending counts as Reject). Uses native tool calling on both OpenAI-compatible and Anthropic backends — models without tool support surface an HTTP 400-style error. Details and risks: `docs/AI_AGENT.md`. Classic command chat mode is unchanged.
- **AI session awareness (read-only roster grounding)** - The system prompt now embeds a roster of the hosting window's terminal tabs and sessions — stable ids, titles, active/focused markers, local/ssh kind, host, state, working directory — so the model can ground its answers in what is actually open. Tabs and sessions share one process-wide id counter (a stale id returns a recoverable error listing the ids that do exist, prompting a fresh roster); ids are valid for the process lifetime only and never persisted. Every roster row and tool result carries display labels only (`tab 12 "Terminal 12"`, `user@prod-01`, state, cwd) — never credentials — and requests are bound to the originating window's token, so one window's drawer cannot steer another.
- **AI session control (every mutation behind a human gate)** - Agent mode gains seven session tools: `list_sessions` (free), `switch_tab` (free — a pure view change, per decision), `close_tab`, `new_tab`, `connect_host`, `split_pane` (each an action modal), and `run_command` (a command modal showing the target session and the exact command; **never bypassed by auto-apply** — the AI cannot type anything into a terminal without explicit per-command confirmation). `run_command` types the command into exactly one session with the output tapped and fed back (tail-capped to 4000 chars, 120s completion timeout, partial output labeled), arming shares one code path with the Run-confirm flow, and the wrapper stays out of shell history (up-arrow recalls the bare command). `connect_host` resolves configured host entries by exact saved name only — the model cannot connect to arbitrary hosts or supply credentials. Stop works at all three waiting points: an approval aborts as Reject, a running command's tap is detached immediately with partial output reported, and structural waits report "stopped by the user". The last tab of a window cannot be closed by the AI.
- **Approval modals for commands and structural actions** - The approval modal is now three-armed: file changes keep the colored diff view; command approvals show the target (`tab N · session M (host)`) above a selectable monospace command box; structural actions show their description. Session tools hide the filesystem scope badge on transcript cards (the compact target label takes its place), and the three new UI strings ship in all seven languages (en/zh/ja/ko/es/ru/fr).
- **Full-diff viewer for AI file changes** - Tool cards and approval previews truncate large diffs, leaving no way to review a big rewrite. Every tool card and file-approval now shows only the change statistics (`+N −M`) plus an **Open full diff** button that opens a **full-window review surface covering the content display area** (the real tab bar and status bar stay visible; the nav sidebar, terminal, and AI drawer are covered while open; both return when it closes via the surface's ✕; line-number gutter for both the old and the new side and the `+N −M` header), and — when opened from a pending file-write approval — the Apply/Reject decision right inside the viewer, so the choice can be made from the full view instead of the cramped modal. Diffs beyond 4 000 lines show an explicit "N more lines not shown" note. The new strings ship in all seven languages (en/zh/ja/ko/es/ru/fr).
- **Grouped multi-file change cards + two-column full-diff viewer** - Consecutive file-write cards in one agent turn no longer flood the transcript one bubble per file: they now render as a **single bubble** listing every changed file (scope badge, path, per-file status chip and `+N −M`, combined totals in the header). Clicking a file row — or the footer button — opens the full-diff viewer, which is now **two-column**: the left column lists all files of the group (path + change stats, current one highlighted), the right shows the selected file's complete diff; picking a row switches it instantly. When opened from a pending approval the viewer still carries Apply/Reject for the whole batch. The viewer itself covers the content display area — nav sidebar, terminal, and AI drawer — instead of floating as a modal window (those surfaces are covered while the review is open and return when it closes, and the layout re-fits automatically on window resize), and its surfaces match Portal's own panel styling: the file list takes the nav sidebar's exact slot and tone, the header takes the tab bar's slot (the same sidebar tone), the pending-approval footer reuses the tab bar's exact frame, and the diff takes the terminal's terminal tone — mirroring the window's sidebar|content split so there is a single, consistent sidebar while reviewing. The viewer's edges carry clear divider-color seams against the real tab bar and status bar (their surfaces share the bars' tone, so without them the takeover would melt into the chrome), and the list rows are two-line — the file name at full column width on the first line, the change stats right-aligned below it — instead of squeezing a tiny name beside the stats; the header's file info renders small (secondary chrome, not a second title).
- **Composer input history for the AI drawer** - ↑/↓ in the composer recall previously sent messages, shell-style: Up engages from an empty composer or with the caret on the first line (multiline drafts keep caret motion on later lines), saves the live draft on the first step, steps through up to 100 entries, and Down walks back — past the newest entry it restores the draft. Editing a recalled entry leaves history mode; plain arrows only (Shift/Cmd combos keep their selection/movement roles); the caret parks at the end of the recalled text.
- **Selectable diff text with send-to-AI** - The full-diff viewer's lines now join the transcript's selection capture: dragging selects diff text (with the same frozen-highlight treatment while the right-click menu is open), and the menu offers 发送到AI (drops the fragment, newline-joined, into the composer and focuses it), 复制选中, and 复制整段 acting on the file's complete diff — not just the rendered tail beyond the 4 000-line cap.

### Changed

- **File operations of a turn share one bubble** - The transcript used to group consecutive **write** cards but give every read/listing its own card, so an agent turn that read three files before editing one flooded the chat. All consecutive file operations — `read_file`, `list_dir`, `write_file`, `edit_file` — now share a single bubble: same header (tool names, combined `+N −M` only when something changed), one row per file op, write rows clickable into the full-diff viewer (read rows are inert — there is no diff to show) and the "Open full diff" entry only when the run actually changed files. Any non-file tool or text reply still splits the run, preserving chronology.
- **The bottom bars share one height; the version is a link** - The nav sidebar's bottom (settings) row now derives from the same height token as the content area's status bar (and the SFTP panels' footers), and that shared height was raised from 24px to 28px — the window's bottom edge reads as one continuous, roomier line across sidebar and content instead of the sidebar's row sticking up at a different height. The version label in the sidebar's row is now a click target: it opens the GitHub release page for the running version (hover highlight, pointer cursor, and a tooltip; the row's other area still opens Settings). New string ships in all seven languages (en/zh/ja/ko/es/ru/fr).
- **Agent file tools follow the focused pane's host** - The active tab's selected pane decides where the AI agent's file operations land, instead of the SFTP dual-panel's connection: an SSH pane targets its own remote host through an SFTP channel opened on that very connection (no second connection, no re-auth — 2FA sessions untouched; the channel opens at connect time and closes with the session), a local pane targets this machine in its own working directory. The `scope` argument is now optional — omitted (the normal case) means the focused pane's host; a remote-targeted call with no channel available fails with an explanatory error and never falls back to writing locally, and remote write diffs ride the same channel (before/after read over SFTP). Tool cards show the resolved scope.
- **One continuous AI conversation across Chat/Agent** - Chat and Agent are now capability switches over a single per-tab conversation (shared transcript, wire history, streaming and error state) instead of two independent transcripts: mode switching no longer loses context, tool cards stay visible in both modes, and the switch is disabled while a turn is running. When a turn runs with no tools advertised (Chat mode), any tool-carrying history degrades to plain-text echoes on both backends (Anthropic rejects tool history without a `tools` block; OpenAI-compatible servers vary), and the wire history is trimmed to the last 160 items in whole turn groups so tool-call/result pairs are never split.
- **The drawer title carries the model id inline** - The active model's id now rides the title line right after "AI Assistant" in the same dim small style, instead of occupying its own line.

### Fixed

- **The connecting overlay covers the whole pane** - The Connecting/Authenticating backdrop only filled the terminal grid rect, which is inset from the pane edges (8px sides, 6px top), leaving visible strips of the raw pane along every edge; it (and the SSH error backdrop, same construction) now covers the entire pane area, with the status text and Cancel button centered on the full pane.
- **Cancel on a connecting SSH no longer crashes or dead-ends the app** - Clicking **Cancel** on the Connecting overlay used to close the pane, which could panic the whole app (the tab was removed mid-frame and the rest of the frame still indexed it) and, on a tab whose only pane was that session, silently did nothing — leaving a hanging connection with no way out. Cancel now aborts the in-flight dial directly (`SshSession::cancel_connect`): the pane stays, the state lands in *Disconnected (cancelled)*, and the reconnect banner takes over. Closing the pane via its ✕ still works as before.
- **Stop now cancels an in-flight model request** - Pressing Stop while the assistant was generating used to do nothing until the request happened to return: the abort flag was only checked between turns/tools, and the streaming read loop had no timeout, so a stalled connection wedged the run (and the Stop button) indefinitely. The SSE read loop now polls the run's abort flag before every chunk (closing the connection when set), the request gets bounded connect (15s) and inter-chunk read (180s) timeouts, a stop pressed mid-request finalizes the run as stopped instead of surfacing a transport error, and the streaming bubble disappears the moment Stop is pressed.
- **AI chat copy honors a mouse-selected fragment** - Selecting text in an AI reply (Chat or Agent transcript) and right-clicking now offers **发送到AI / 复制选中** acting on just the selected span, with the whole message still reachable as **复制整段**. The fragment comes from Portal's own selection capture (per-span galley registry) instead of the system clipboard — the clipboard only ever held the last manual copy, and egui deselects one frame before a menu button's click lands, so neither source could yield the selection. Dragging from a bubble's padding now selects text instead of falling through to scroll (short messages had almost no grabbable area), streaming replies and code cards participate, and copied/sent text is the rendered text (markdown stripped), matching what the user sees. Two capture bugs used to make the menu unreliable: the right-click itself re-anchored the drag (now only primary-button presses participate in selection capture), and the menu item's press wiped the snapshot a moment before the menu read it — egui's context menus are *not* egui Popups, so the capture could not see the menu was open and treated the item press as a fresh text drag, recomposing the selection against whichever transcript rows the floating menu happened to cover. While a transcript menu is open (menus self-report on open; `any_popup_open` covers the rest), the capture state is frozen, so the menu reliably acts on the selection the drag produced.
- **The drag selection stays highlighted while the copy menu is open** - egui clears its native text-selection highlight on any pointer press outside the hovered label — including the right-click that opens the copy menu — so by the time the menu appeared the selected span looked deselected and there was no visual difference between "selection intact" and "selection lost". During the menu gesture (menu open, right button down, or a menu item pressed) Portal now paints its own frozen highlight wash over the captured selection geometry in the native selection color, and drops it the moment the gesture ends (Escape/menu close), so the user can see exactly what the menu will act on.
- **The viewer's list column fills the sidebar's slot exactly** - The diff list width was measured against the viewer's own rect, rendering narrower than the nav sidebar it replaces (a scale-dependent fraction of the window vs the sidebar's own clamp); it now uses the same screen-based formula, so the takeover keeps one consistent sidebar edge. The diff body's add/remove highlight bands no longer bleed ~3px past the pane's right edge: egui's `ScrollArea::both()` pads its clip rect with the visuals' clip margin on every side, so the tint bands were measured against a rect slightly wider than the content area — they now span the content rect itself.

## [0.19.11] - 2026-12-04

### Fixed

- **SSH probe exec no longer hangs the session** - A server that accepts the `exec` channel but never sends EOF used to stall the connection in `Connecting` indefinitely. Shell, OS, architecture, ZMODEM, and metrics probes now time out after 10s and fall back gracefully.
- **Host-key removal now writes `known_hosts` atomically** - Removing a changed host key rewrites the file via a temp-file + fsync + rename (owner-only `0600`) instead of a truncating write, so a crash mid-write can no longer corrupt `known_hosts`.
- **Credential types no longer leak secrets through `Debug`** - `AuthMethod`, `ResolvedAuth`, and `ResolvedProxy` now use redacting `Debug` impls, so passwords and private keys never appear in logs or error output.

### Changed

- **Unified terminal tap choreography** - The local PTY and SSH output paths now share one `feed_chunk` routine (display rewrite, VTE parse, grid version bump, asciicast tap, AI capture tap) instead of two drift-prone copies. No user-visible change.

## [0.18.8] - 2026-11-14

### Added
- **File-manager "Open here" actions (finally working)** - Right-click a folder in Finder → Quick Actions → *New Portal Tab Here* / *New Portal Window Here* opens a tab or window at that folder. The original v0.15.2 implementation never registered with macOS: the `.workflow` bundles shipped without a `Contents/Info.plist` (without its `NSServices` entry the Services daemon ignores them entirely) and carried wrong `workflowMetaData`. Install logic now lives in `src/integration.rs` with a one-click **Install/Uninstall** button in Settings → General (also available as `portal --install-integration`); status detection flags old broken installs as "Needs Reinstall".
- **SFTP "Open Terminal Here"** - Right-click a local panel in the dual-panel file browser to open a new terminal tab at that directory (focused, in the window you invoked from).

### Fixed
- **"Open here" actions died after closing the last window** - Closing the final visible window unlinked the single-instance IPC socket while the process was still alive (the root window only hides), so every later action launched a duplicate instance. The socket is now removed only on true exit.
- **Broken shell instead of an authorization prompt on protected folders** - Right-clicking a TCC-protected folder (Desktop/Documents/Downloads) spawned a shell stuck in an unresolvable working directory (prompt showed `.`, tools died with "operation not permitted"). Portal now probes the folder before spawning: inaccessible folders open a dialog offering to open the macOS authorization settings and retry (Full Disk Access for the app that launched Portal); the terminal falls back to ~ meanwhile.

## [0.18.7] - 2026-11-08

### Added
- **SFTP copy & paste** - Copy files/folders with ⌘C or the right-click menu and paste into either panel (remote → remote included); pasting into the source folder auto-renames ("name copy" / "副本"). Transfer runs through the existing SFTP task pipeline with progress, cancel, and error reporting.

## [0.17.0] - 2026-10-25

### Added
- **Dynamic port forwarding (-D / SOCKS5)** - New forward kind: Portal runs a local SOCKS5 server (CONNECT, no-auth) that tunnels each request through the SSH connection. Configured per host alongside local/remote forwards.
- **Remote forwards (-R) now actually activate** - Forwards configured before connecting are registered on the server at connect time, the assigned port is shown, and stopping a remote forward now sends `cancel-tcpip-forward`. (Previously `-R` entries were stored but never opened.)
- **ssh-agent authentication** - New credential type "SSH Agent": keys from `SSH_AUTH_SOCK` are tried in order at connect time (no key material is stored or read from disk). Falls back to keyboard-interactive when the agent has no usable key.
- **Connections through a proxy** - Per-host HTTP CONNECT or SOCKS5 proxy (optional auth); the proxy password is stored in the keychain, never in `hosts.json`. Applies to direct connections and jump-host hops alike.
- **Session restore** - Tabs, pane splits, local shells (with working directory) and SSH sessions are restored on the next launch. Saved on a 20s debounce and on clean quit; SSH sessions reconnect through the normal flow, and a host deleted since the snapshot falls back to a local shell with a banner line. Toggle in Settings → General (`restore_sessions`).
- **Real ZMODEM transfers (rz/sz)** - Terminal right-click menu offers ZMODEM upload/download: lrzsz-semantics engine runs locally against the session stream, a status chip shows handshake/progress/cancel, and the download directory is configurable in Settings → Terminal. Protocol frames are diverted before the terminal grid and recordings, so scrollback and `.cast` files stay clean.
- **SFTP / ZMODEM capability probe** - Servers are probed for the SFTP subsystem (and ZMODEM availability) after connect; the hosts list shows a "No SFTP" badge and unsupported menu actions are greyed out instead of hanging until timeout.

### Fixed
- **Startup crash loop from emptied tabs in the session snapshot** - A tab snapshotted between session teardown and tab close (`"sessions": []`) underflowed the focus-index clamp and aborted every launch (panic across the ObjC boundary → SIGABRT). Empty tabs are no longer persisted, are skipped at restore, and an all-empty snapshot falls back to a fresh window.
- **Terminal output rendered twice** - The ZMODEM routing hook parsed every output chunk once and the legacy parse ran again: echoed characters doubled on the prompt line, shell error lines printed twice, and asciicast recordings captured every chunk twice. The routing emit is now the single render path.
- **Doubled keystrokes under Chinese IME direct commit** - With an IME in English/direct-commit mode the keydown and the next-frame IME commit both wrote the character; a cross-frame echo-suppression queue now drops the late echo for characters already written by the key path (Enter/Tab included).
- **Terminal focus could not return from the AI composer** - Clicking a terminal pane now unconditionally reclaims keyboard focus even while the AI input holds it.
- **SFTP capability probe no longer stalls the session** - The probe runs on a spawned task instead of blocking the SSH command loop (a server that never replies to the subsystem request used to freeze input processing for up to 10s).

## [0.16.4] - 2026-10-21

### Added
- **Session recording (asciicast v2)** - Record any local or SSH session to a `.cast` file via the terminal right-click menu; recordings capture the PTY output stream with timestamps (no video, tiny files). A red REC indicator shows in the status bar while recording.
- **Replay library & player** - New Replay page: built-in player with play/pause and 0.5x–4x speed, plus a library rendered in the hosts-page design language with a usage bar (count · total size · Open Folder), host filter chips, inline rename (rewrites the recording's title header), reveal in Finder, and batch multi-select delete.
- **Recording entry points** - Stopping a recording shows a clickable saved-toast that opens it in the player; the terminal context menu and the REC indicator both link to "this host's recordings" with the library pre-filtered to that host.
- **Host association** - Recordings carry a `portal_host` header field so they stay associated with their host even after renaming the file.
- **Retention policy** - Settings → Terminal → Recordings: delete recordings older than N days and/or cap total storage (oldest deleted first). Enforced at startup and swept hourly; 0 = keep forever.
- **Auto-record** - Optionally record every new session automatically (globally or per host).

### Fixed
- **Replay of mid-session recordings no longer loses the prompt** - Starting a recording mid-session snapshots the current screen as the first event, so replay opens on exactly what was visible (prompt included).
- **Keyboard input no longer dies after Tab** - Terminal panes re-claim focus every frame instead of gating on `wants_keyboard_input()`, which silently dropped all keystrokes after Tab completion.
- **PTY writes no longer drop keystrokes under output pressure** - Non-blocking master-fd writes now poll POLLOUT and retry instead of failing with EAGAIN.

## [0.16.3] - 2026-10-21

### Changed
- **Reorganized Settings page** - A left-hand navigation groups settings into five sections (General, Appearance, Terminal, AI, Shortcuts) with content on the right, replacing the previous single long scroll page. Language settings moved into General; Appearance now holds Font and Theme.

## [0.16.2] - 2026-10-20

### Changed
- **Consistent inline code size** - Inline code in AI Markdown replies now uses the same point size as surrounding prose (monospace font only), keeping wrapped lines baseline-aligned instead of visually mismatched.
- **Animated waiting bubble** - While waiting for the first token, the assistant bubble shows three accent dots bouncing in a loop (no "loading" label), replacing the previous static empty bubble.

## [0.16.1] - 2026-10-20

### Changed
- **Broadcast entry in the context menu** - The broadcast toggle now lives in the terminal right-click context menu (label reflects enable/disable state); removed the button from the top-right tools drawer.
- **Single right-hand drawer** - The AI Assistant drawer and the tools drawer (Metrics/Snippets/Tunnels) now share one panel: opening either dismisses the other so only one is visible at a time.

## [0.16.0] - 2026-10-20

### Added
- **AI Assistant** - In-terminal chat drawer and draggable orb backed by an LLM (OpenAI-compatible or Anthropic). Streams replies, renders Markdown (headings, bold/italic/code, links, lists, block quotes), and shows fenced shell commands as runnable cards with Run/Copy actions.
- **Execution-environment awareness** - The AI system prompt embeds the target session's real environment (OS/arch/shell/cwd); SSH sessions probe the remote `uname`/`$SHELL` so suggested commands match the remote host, not the local machine.
- **Command safety** - AI-suggested commands never run automatically: every command requires two explicit approvals (Run button → confirm dialog) before reaching the terminal.

### Changed
- Selectable text throughout AI chat bubbles (copy any snippet with the mouse, in addition to right-click copy-all and per-block Copy).
- Code blocks render in-place within the prose and scroll horizontally when longer than the drawer.

## [0.12.0] - 2026-03-29

### Added
- **Clickable URLs** - Auto-detect URLs in terminal output (http/https/ftp/ssh/git), hover highlight with underline, click to open in browser
- **Port Forwards in Host Drawer** - Add/edit/remove port forwarding rules directly when creating or editing a host
- **Keyboard Shortcuts System** - All shortcuts now configurable in Settings; added New Tab (Cmd+T), Close Tab (Cmd+W), Close Pane (Cmd+Shift+P), Next/Prev Tab (Cmd+Shift+]/[)
- **Connection History** - Recent SSH connections shown on Hosts page

### Fixed
- **Keychain Delete** - Fixed "delete_credential" i18n key missing (showed "???") and delete not actually removing from system keychain
- **Host List Interaction** - Replaced Edit button with Connect; single-click row to edit (removed double-click)
- **Compiler Warnings** - Removed all dead code and eliminated all build warnings

## [0.11.1] - 2026-03-25

### Fixed
- **Recent Connections Auth** - Fixed authentication not being preserved when connecting from recent connections list
- **PTY Resource Leak** - Fixed PTY resource leak causing zombie processes to accumulate
- **SFTP Resource Leaks** - Fixed resource leaks in SFTP browser and port forwarding
- **Terminal Reflow** - Fixed empty terminal cursor issue during resize/reflow operations
- **Keychain Form Placeholders** - Fixed placeholder text showing "???" due to missing i18n keys

### Added
- **VTE Test Suite** - Comprehensive ANSI escape sequence tests for SSH ls output parsing
- **Terminal Reflow Tests** - Added test coverage for terminal resize and cursor positioning

### Improved
- **Form Input Styling** - Unified all form input styling across the application:
  - Consistent font sizes (13px for singleline, 12px for multiline)
  - Consistent text colors using theme.fg_primary
  - All placeholders use italic styling with transparency
  - Applied to 33 TextEdit widgets across all views

## [0.11.0] - 2026-03-24

### Added
- **Light Color Themes** - Added Solarized Light, GitHub Light, and One Light themes
- **SSH Tunnels** - Local (-L) and remote (-R) port forwarding with start/stop controls
- **Command Snippets** - Save and run frequently used commands (Cmd+Shift+S)
- **Tunnels View** - Dedicated view for managing SSH tunnel configurations
- **Snippets Drawer** - Quick snippet selector from terminal view
- **Tab Bar Menu** - "..." menu with Snippets and Broadcast toggle options
- **More Language Support** - Added French, Spanish, and Russian translations

### Fixed
- **Terminal Layout** - Tab bar now at top, status bar at bottom, terminal in middle
- **Split Divider Clipping** - Divider lines no longer appear in snippets drawer
- **Tunnel Form Inputs** - Input fields now use proper width instead of infinite
- **Dropdown Colors** - All dropdown menus now use theme-configurable background colors
- **Theme Button Contrast** - Light theme buttons now use medium-gray backgrounds for better text visibility

### Improved
- **Snippets Drawer Scope** - Snippets drawer now only appears in Terminal view
- **i18n Coverage** - All tunnel form labels and placeholders now properly translated
- **Theme System** - Added menu_bg field for consistent dropdown styling across all themes

## [0.10.5] - 2026-03-21

### Fixed
- **Detached Window Layout** - Fixed + button position in detached window tab bar (now inside scroll area like main window)
- **Tab Drag to Detach** - Ensured broadcast and new tab features work consistently in detached windows

### Improved
- **Code Organization** - Refactored main.rs into app module (app/mod.rs, app/tab_management.rs) for better maintainability

## [0.10.0] - 2026-03-03

### Added
- **Built-in File Editor** - Double-click files to open in embedded editor with save functionality
- **Hidden Files Toggle** - Show/hide hidden files with Cmd+Shift+H
- **File Details Display** - Show file size and modification time in SFTP browser
- **Column Alignment** - Aligned display for permissions, size, and date columns
- **Error Display** - SFTP operation errors shown in status bar with red color
- **Delete Confirmation** - Interactive dialog with progress tracking for deletions
- **Parent Directory Button** - ".." button in breadcrumb navigation
- **Terminal Click to Focus** - Click on terminal pane to focus for typing

### Fixed
- **CJK Text Selection** - Fixed double-click and triple-click selection for Chinese/Japanese/Korean characters
- **Double-click File Operations** - Fixed index mismatch when hidden files are filtered
- **Delete Confirmation with Hidden Files** - Delete dialog now correctly shows only visible file names
- **Context Menu with Hidden Files** - Context menu operations now work correctly with filtered entries
- **Terminal Mouse Events** - Improved click, double-click, triple-click, and drag detection

### Improved
- **Performance Optimizations** - Reduced memory allocations and CPU usage in SFTP view rendering
- **Mouse Drag Detection** - Better handling of drag vs click interactions in terminal
- **File Selection UI** - More intuitive keyboard navigation and selection management

## [0.9.0] - Previous Release

### Features
- Terminal emulation with ANSI color support
- SSH connections with password and key authentication
- SFTP file browser with dual-panel layout
- Drag and drop file transfers
- Split panes (horizontal/vertical)
- Multiple tabs
- System keychain integration
- Multi-language support (EN/ZH/JA/KO)
