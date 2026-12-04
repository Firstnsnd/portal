# Changelog

All notable changes to Portal will be documented in this file.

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
