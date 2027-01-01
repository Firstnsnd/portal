//! # Per-tab AI chat state
//!
//! The chat drawer and draggable orb share this state. There is ONE
//! conversation per tab: the transcript, wire history, streaming text,
//! approvals and errors all live in [`crate::agent::types::AgentRunState`]
//! behind the shared `agent` handle. Chat and Agent mode are capability
//! switches over that one conversation (see [`begin_ai_turn`]); this struct
//! keeps only the drawer's own UI concerns.

use std::sync::{Arc, Mutex};

use crate::agent::diff::DiffView;
use crate::agent::memory::KnowledgeEntry;
use crate::agent::types::AgentRunHandle;
use crate::llm::types::{ExecutionEnvironment, ToolSpec};

/// Shared handle the background runner and the UI both use to read/write state.
pub type AiChatHandle = Arc<Mutex<AiChatState>>;

/// One changed file inside the docked full-diff viewer.
#[derive(Debug, Clone)]
pub struct DiffViewerFile {
    /// Target path as shown in the viewer's file list.
    pub path: String,
    pub diff: Arc<DiffView>,
}

/// The docked full-diff viewer's contents. Tool cards and approval modals
/// only show stats/preview; this carries the complete diffs the viewer
/// panel renders — one entry per changed file: the list on the left, the
/// selected file's diff on the right. `pending_call_id` links the viewer to
/// an open file-write approval: when set and still matching the pending
/// approval, the viewer shows Apply/Reject so the decision can be made
/// inside the large view.
#[derive(Debug, Clone)]
pub struct DiffViewerState {
    pub files: Vec<DiffViewerFile>,
    /// Index into `files` of the file shown on the right.
    pub selected: usize,
    pub pending_call_id: Option<String>,
}

impl DiffViewerState {
    /// A viewer with exactly one file (the approval-modal entry point).
    pub fn single(
        path: impl Into<String>,
        diff: DiffView,
        pending_call_id: Option<String>,
    ) -> Self {
        Self {
            files: vec![DiffViewerFile {
                path: path.into(),
                diff: Arc::new(diff),
            }],
            selected: 0,
            pending_call_id,
        }
    }
}

/// One listed skill inside the full-skill viewer: its library metadata plus
/// the file body, read (and char-capped) once at open time — the library
/// lists LOCAL skills only, so bodies are plain local reads.
#[derive(Debug, Clone)]
pub struct SkillViewerItem {
    pub meta: crate::agent::skill_files::SkillFile,
    pub body: String,
}

/// The docked full-skill viewer's contents. The Skills library rows only
/// carry name/description/source; this carries the complete bodies so the
/// viewer can show the raw source or the rendered markdown. `raw` selects
/// the body face (true = mono source lines, false = rendered markdown).
#[derive(Debug, Clone)]
pub struct SkillViewerState {
    pub items: Vec<SkillViewerItem>,
    /// Index into `items` of the skill shown in the body.
    pub selected: usize,
    pub raw: bool,
}

impl SkillViewerState {
    /// A viewer over a freshly read library snapshot: `selected` is the row
    /// that was clicked (clamped), the face defaults to raw (mono source).
    pub fn open(items: Vec<SkillViewerItem>, selected: usize) -> Self {
        Self {
            selected: selected.min(items.len().saturating_sub(1)),
            items,
            raw: true,
        }
    }
}

/// State of one tab's AI chat (drawer + orb).
#[derive(Debug, Clone)]
pub struct AiChatState {
    /// Whether the drawer is open.
    pub open: bool,
    /// Draft text in the composer.
    pub input: String,
    /// Drag offset of the orb relative to its default bottom-right anchor,
    /// as an `(x, y)` pair so this state stays toolkit-neutral (the egui
    /// adapter converts at its boundary).
    pub orb_offset: (f32, f32),
    /// A command awaiting user confirmation before running (from a code block).
    pub confirm_run: Option<String>,
    /// A command queued to run on the next frame (see `Tab::pending_ai_command`).
    pub pending_run: Option<String>,
    /// Drawer mode: false = command chat (no tools advertised), true = file
    /// agent (file tools advertised + agent prompt). Per-tab; the transcript
    /// is shared and continuous across switches.
    pub agent_mode: bool,
    /// Unified run state (transcript, wire history, streaming, approvals,
    /// errors). Shared with the runner thread; lives for the tab's lifetime.
    pub agent: AgentRunHandle,
    /// Currently open full-diff viewer, if any.
    pub diff_viewer: Option<DiffViewerState>,
    /// Currently open full-skill viewer, if any (opened from the composer's
    /// corner entry). Mutually exclusive with [`Self::diff_viewer`] — the
    /// UI never renders two takeovers.
    pub skill_viewer: Option<SkillViewerState>,
    /// Whether the user has opened the skill browser at least once this
    /// session. While false, the composer's corner entry paints its hint
    /// label immediately on hover (egui's tooltip waits out a delay and can
    /// be missed entirely on a quick hover-and-click); after the first
    /// open it drops back to the ordinary tooltip.
    pub skills_entry_used: bool,
    /// Sent messages for the composer's Up/Down history recall, oldest
    /// first, capped at [`MAX_INPUT_HISTORY`].
    pub input_history: Vec<String>,
    /// Index into [`Self::input_history`] while navigating with the arrow
    /// keys; `None` when not navigating (the composer shows the live draft).
    pub history_pos: Option<usize>,
    /// Draft saved when history recall starts, restored when navigating past
    /// the newest entry.
    pub history_draft: Option<String>,
    /// The run phase this scan last observed, for the job-notification
    /// completion edge (prev running → cur Idle/Failed). Written every frame
    /// by `poll_agent_notifications`; lives here so it travels with the tab
    /// when the tab detaches to another window, and so a closed tab takes
    /// its state with it — no map on `PortalApp` to go stale.
    pub last_seen_phase: crate::agent::types::AgentPhase,
    /// The pending approval's call id this scan last observed, for the
    /// job-notification approval edge. A call-id comparison, not a phase
    /// one: within one turn the status stays `WaitingApproval` across
    /// consecutive approvals (the runner re-parks with a fresh id), so
    /// only the id change can announce the second ask. Same contract as
    /// [`Self::last_seen_phase`] — written every frame, settings gate
    /// delivery only, and it travels with the tab.
    pub last_seen_pending_call_id: Option<String>,
}

/// Cap on [`AiChatState::input_history`] — oldest entries drop first.
pub const MAX_INPUT_HISTORY: usize = 100;

impl AiChatState {
    /// Record a sent message for the composer's Up/Down recall. Consecutive
    /// duplicates collapse (pressing Enter twice on the same text must not
    /// eat two history steps) and the buffer keeps its cap.
    pub fn record_input_history(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        if self.input_history.last().map(|last| last != text) != Some(false) {
            self.input_history.push(text.to_owned());
        }
        if self.input_history.len() > MAX_INPUT_HISTORY {
            let overflow = self.input_history.len() - MAX_INPUT_HISTORY;
            self.input_history.drain(0..overflow);
        }
        self.history_pos = None;
        self.history_draft = None;
    }
}

impl Default for AiChatState {
    fn default() -> Self {
        Self {
            open: false,
            input: String::new(),
            orb_offset: (0.0, 0.0),
            confirm_run: None,
            pending_run: None,
            agent_mode: false,
            agent: Arc::new(Mutex::new(crate::agent::types::AgentRunState::default())),
            diff_viewer: None,
            skill_viewer: None,
            skills_entry_used: false,
            input_history: Vec::new(),
            history_pos: None,
            history_draft: None,
            last_seen_phase: crate::agent::types::AgentPhase::Idle,
            last_seen_pending_call_id: None,
        }
    }
}

/// Everything the agent system prompt needs about the current context.
///
/// `local_root` / `remote_root` are the SFTP panels' current directories —
/// the default scopes the model should resolve relative targets against.
#[derive(Clone)]
pub struct AgentContext {
    /// The tab's focused terminal session (os/arch/shell/cwd/host).
    pub env: ExecutionEnvironment,
    pub local_root: String,
    /// Present only when an SFTP panel is connected for this window.
    pub remote_root: Option<String>,
    /// Display name of the connected remote host, when any.
    pub remote_host: Option<String>,
    /// Resolves the focused pane's remote SFTP endpoint at call time (the
    /// store waits out a still-connecting session). `None` when the focused
    /// pane is local — remote file calls then fail cleanly.
    pub remote_watch: Option<crate::agent::store::RemoteEndpointWatch>,
    /// Short human-readable snapshot of the focused remote session's
    /// connection state at send time ("connected", "connecting",
    /// "disconnected: …") — prompt grounding and drawer hints only; the
    /// watch remains the source of truth at call time.
    pub remote_state: Option<String>,
    /// Roster of the hosting window's tabs/sessions (read-only snapshot at
    /// send time) so prompts can ground session addressing by stable id.
    pub roster: Vec<crate::agent::session::SessionInfo>,
    /// The hosting window's opaque token (`crate::ui_port::WindowToken`) —
    /// every session-control request the runner makes is bound to it (the
    /// bridge refuses others).
    pub window: crate::ui_port::WindowToken,
    /// What an omitted file-tool `scope` means for this turn: the focused
    /// pane's host (remote for an SSH pane, local otherwise).
    pub default_scope: crate::agent::types::Scope,
    /// Snapshot of the focused terminal (viewport text, scrollback tail,
    /// finished long jobs) captured at send time — the agent's window onto
    /// the screen. `None` when the privacy toggle is off, the session is
    /// blank, or extraction failed; the prompt then simply omits the block.
    pub terminal_digest: Option<crate::terminal::digest::TerminalDigest>,
    /// The cross-conversation knowledge store for this turn. The fold is
    /// the enabled flag: `Some(handle)` ⇔ memory is on for the turn (the
    /// UI folds the settings toggle at construction) — the prompt then
    /// carries the scope-matched entries and the runner offers the
    /// `save_memory`/`forget_memory` tools.
    pub memory: Option<crate::agent::memory::MemoryHandle>,
    /// Snapshot of the snippet library for this turn, folded with the
    /// settings switch: an empty vec ⇔ skills are off (the prompt then
    /// carries no Skills block and the `run_skill` tool is stripped). A
    /// non-empty vec lists every skill the model may run this turn.
    pub skills: Vec<crate::config::Snippet>,
    /// File-skill directories for this turn, folded with the same settings
    /// switch: `None` ⇔ file skills are off (no roster is injected and the
    /// `load_skill` tool is stripped). The scan itself runs on the runner
    /// thread before turn 1 — the UI never touches skill files.
    pub file_skills: Option<crate::agent::skill_files::SkillDirs>,
    /// Usage-stats store for file skills (`None` = stats off, e.g. tests).
    /// The runner records one count per approved `load_skill`.
    pub skill_stats: Option<crate::agent::skill_stats::SkillStatsHandle>,
}

impl std::fmt::Debug for AgentContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentContext")
            .field("env", &self.env)
            .field("local_root", &self.local_root)
            .field("remote_root", &self.remote_root)
            .field("remote_host", &self.remote_host)
            .field("remote_watch", &self.remote_watch.as_ref().map(|_| "…"))
            .field("remote_state", &self.remote_state)
            .field("roster", &self.roster)
            .field("window", &self.window)
            .field("default_scope", &self.default_scope)
            .field(
                "terminal_digest",
                &self.terminal_digest.as_ref().map(|d| d.char_count()),
            )
            .field("memory", &self.memory.is_some())
            .field("skills", &self.skills.len())
            .field("file_skills", &self.file_skills.is_some())
            .field("skill_stats", &self.skill_stats.is_some())
            .finish()
    }
}

/// Build the agent system prompt in two parts. The **head** is everything up
/// to and including the snippet-skills block; the **tail** is the rest
/// (memory, terminal digest, tool rules, Markdown contract). The runner
/// splices the file-skill roster between the two right after the scan —
/// the prompt is rebuilt from `env.system_prompt` on every turn, so the
/// tail has to survive separately for that insertion. `memories` are the
/// scope-matched knowledge entries for this turn
/// ([`crate::agent::memory::inject_for_prompt`] output); an empty slice
/// renders no memory block at all. `skills` is the snippet snapshot for the
/// turn; an empty slice renders no Skills block.
pub fn build_agent_prompt_parts(
    ctx: &AgentContext,
    memories: &[KnowledgeEntry],
    skills: &[crate::config::Snippet],
) -> (String, String) {
    let shell = if ctx.env.shell.is_empty() {
        "sh"
    } else {
        ctx.env.shell.as_str()
    };
    let local_root = if ctx.local_root.is_empty() {
        "?"
    } else {
        ctx.local_root.as_str()
    };
    let mut head = format!(
        "You are Portal's file agent: you read and edit files directly with the \
         provided tools instead of suggesting commands.\n\n\
         Context:\n\
         - Local machine: {os} ({arch}), shell {shell}, local starting directory: {local_root}\n",
        os = ctx.env.os,
        arch = ctx.env.arch,
        shell = shell,
        local_root = local_root,
    );
    // The focused pane's host governs the default: an SSH pane's file tools
    // act remotely (over the SFTP channel opened on that very connection),
    // a local pane's act locally. Say so, and how to cross over.
    match (ctx.default_scope, &ctx.remote_host) {
        (crate::agent::types::Scope::Remote, Some(host)) => {
            let root = ctx
                .remote_root
                .clone()
                .unwrap_or_else(|| "the session's home".to_string());
            match &ctx.remote_watch {
                Some(_) => {
                    let state = ctx.remote_state.as_deref().unwrap_or("connected");
                    head.push_str(&format!(
                        "- The focused session runs on remote host {host}; file tools act \
                         there by DEFAULT over an SFTP channel on that very connection \
                         (starting directory {root}) — omit scope or pass \"remote\"; pass \
                         \"local\" only to touch the machine Portal runs on. The remote \
                         session is currently {state}. A remote call made while the \
                         session is still coming up WAITS (up to 45 s) for it — no need \
                         to warn first. A disconnected session is not waited for: say the \
                         session is down and offer the reconnect_pane tool (or ask the \
                         user to reconnect) instead of writing to the local machine.\n"
                    ));
                }
                None => {
                    head.push_str(&format!(
                        "- The focused session runs on remote host {host} (starting \
                         directory {root}), but no SFTP endpoint can be reached on it yet \
                         (the server may lack the subsystem). File tools default to that \
                         remote; \"remote\" calls fail until a channel is available — \
                         report that instead of writing to the local machine.\n"
                    ));
                }
            }
        }
        (crate::agent::types::Scope::Remote, None) => {
            head.push_str(
                "- File tools default to the focused session's remote host; no SFTP channel \
                 is connected, so \"remote\" calls fail until one is available — report \
                 that instead of writing to the local machine.\n",
            );
        }
        (crate::agent::types::Scope::Local, _) => {
            head.push_str(
                "- File tools act on the local machine by DEFAULT (the focused session is \
                 local). Omit scope; pass \"remote\" only if the user asks for a host \
                 served over SFTP, which none currently is.\n",
            );
        }
    }
    head.push_str(&crate::agent::session::roster_prompt_block(&ctx.roster));
    // Stable knowledge lands before the volatile screen snapshot: the
    // roster grounds addressing, skills and memory state durable facts,
    // the digest is the most ephemeral layer.
    head.push_str(&crate::agent::skills::prompt_block(skills));

    let mut tail = crate::agent::memory::prompt_block(memories);
    if let Some(d) = &ctx.terminal_digest {
        tail.push_str(&crate::terminal::digest::prompt_block(d));
    }
    tail.push_str(
        "\nTool rules:\n\
         - Paths must be absolute.\n\
         - Read a file before editing it, so old_string matches its exact current content.\n\
         - Prefer edit_file (unique old_string) for changes to existing files; use write_file \
         only for new files or deliberate full rewrites.\n\
         - Write operations require the user's approval with a diff preview; if the user \
         rejects a change, do not re-attempt the same edit.\n\
         - When the task is done, stop calling tools and summarize the changes in text.\n\n\
         Every reply must follow this Markdown contract:\n\
         - Never use ATX headings (no `#`, `##`, ... `######` lines). Use a **bold** line \
         for emphasis instead.\n\
         - Use `- ` for bullet lists and `1.` `2.` for ordered lists.\n\
         - Do not use Markdown tables; present tabular data as lists.\n\
         - Write math in LaTeX: inline `$...$`, display `$$...$$`.",
    );
    (head, tail)
}

/// Build the agent system prompt: tool contract + execution context + the
/// same Markdown contract the chat assistant uses (so replies render in the
/// drawer's zero-dependency markdown view). See [`build_agent_prompt_parts`]
/// for the head/tail split the runner uses to splice in the file-skill
/// roster.
pub fn build_agent_system_prompt(
    ctx: &AgentContext,
    memories: &[KnowledgeEntry],
    skills: &[crate::config::Snippet],
) -> String {
    let (head, tail) = build_agent_prompt_parts(ctx, memories, skills);
    format!("{head}{tail}")
}

/// Build the default system prompt describing the execution environment so the
/// assistant proposes commands that actually run where they'll be executed.
/// When the window has open sessions, a roster block grounds session
/// addressing (see `crate::agent::session::roster_prompt_block`).
///
/// This is pure and injectable for testing; see [`tests`].
pub fn build_system_prompt(
    env: &ExecutionEnvironment,
    roster: &[crate::agent::session::SessionInfo],
    terminal: Option<&crate::terminal::digest::TerminalDigest>,
    memories: &[KnowledgeEntry],
    skills: &[crate::config::Snippet],
) -> String {
    let location = match &env.host {
        Some(host) => format!("connected to remote host {host}"),
        None => "running on the local machine".to_string(),
    };
    let shell = if env.shell.is_empty() {
        "sh"
    } else {
        env.shell.as_str()
    };
    let cwd = if env.cwd.is_empty() {
        "?"
    } else {
        env.cwd.as_str()
    };

    let mut s = format!(
        "You are a terminal assistant {location}. The execution environment is \
         {os} ({arch}), shell {shell}, working directory {cwd}. When you suggest \
         a command to run, wrap it in a ```sh code block so it can be executed, \
         and ensure the command is valid for {os} with shell {shell} and working \
         directory {cwd}.\n\n\
         Every reply must follow this Markdown contract:\n\
         - Never use ATX headings (no `#`, `##`, ... `######` lines). Use a \
         **bold** line for emphasis instead.\n\
         - Use `- ` for bullet lists and `1.` `2.` for ordered lists.\n\
         - Do not use Markdown tables; present tabular data as lists.\n\
         - Write math in LaTeX: inline `$...$`, display `$$...$$`.",
        location = location,
        os = env.os,
        arch = env.arch,
        shell = shell,
        cwd = cwd,
    );
    s.push_str(&crate::agent::session::roster_prompt_block(roster));
    // Stable knowledge before the volatile screen snapshot (same order as
    // the agent prompt).
    s.push_str(&crate::agent::skills::prompt_block(skills));
    s.push_str(&crate::agent::memory::prompt_block(memories));
    if let Some(d) = terminal {
        s.push_str(&crate::terminal::digest::prompt_block(d));
    }
    s
}

/// Tool set + system prompt parts for one drawer mode (pure, so tests can
/// pin the mapping): chat advertises no tools and uses the command-assistant
/// prompt (empty tail — it needs no roster splice point); agent advertises
/// the file-tool set and the agent prompt split into head/tail. Memory-off
/// turns (`ctx.memory == None`) have the memory tools stripped from the
/// agent set, skills-off turns (`ctx.skills` empty) the `run_skill` tool,
/// file-skills-off turns (`ctx.file_skills == None`) the `load_skill` tool —
/// the model must neither see nor call what is disabled. `memories` and
/// `skills` feed the prompt blocks in both modes (knowledge informs answers
/// even in chat).
fn mode_capabilities(
    agent_mode: bool,
    ctx: &AgentContext,
    memories: &[KnowledgeEntry],
) -> (Vec<ToolSpec>, String, String) {
    let (mut tools, head, tail) = if agent_mode {
        let (head, tail) = build_agent_prompt_parts(ctx, memories, &ctx.skills);
        (crate::agent::tools::tool_specs(), head, tail)
    } else {
        (
            Vec::new(),
            build_system_prompt(
                &ctx.env,
                &ctx.roster,
                ctx.terminal_digest.as_ref(),
                memories,
                &ctx.skills,
            ),
            String::new(),
        )
    };
    if ctx.memory.is_none() {
        tools.retain(|t| !crate::agent::tools::is_memory_tool(&t.name));
    }
    if ctx.skills.is_empty() {
        tools.retain(|t| !crate::agent::tools::is_skill_tool(&t.name));
    }
    if ctx.file_skills.is_none() {
        tools.retain(|t| !crate::agent::tools::is_file_skill_tool(&t.name));
    }
    (tools, head, tail)
}

/// Start one AI turn on a background thread — the single spawn entry point,
/// shared by the drawer's composer and the run-feedback watcher.
///
/// Chat and Agent mode are capability switches over ONE continuous
/// conversation: the runner pushes `text` as the next user message (callers
/// must NOT pre-push it), streams the reply, and appends everything — tool
/// cards included — to the shared transcript. The API key is resolved from
/// the keychain on the runner thread; a missing key surfaces as the
/// `no_api_key` sentinel in the agent state's error.
pub fn begin_ai_turn(
    cfg: crate::llm::types::LlmConfig,
    agent_mode: bool,
    ctx: AgentContext,
    remote_watch: Option<crate::agent::store::RemoteEndpointWatch>,
    handle: AiChatHandle,
    text: String,
) {
    let agent = match handle.lock() {
        Ok(s) => Arc::clone(&s.agent),
        Err(_) => return,
    };
    // A fresh run must not inherit a stale Stop request.
    if let Ok(st) = agent.lock() {
        st.abort.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    // Cross-conversation memory: scope-filter + touch once, entries into
    // the prompt (both builders), the handle into the env for the tools.
    // `Some(handle)` ⇔ enabled — the UI folds the settings toggle at
    // context construction, so a disabled turn does zero disk I/O here.
    let memories = match &ctx.memory {
        Some(m) => crate::agent::memory::inject_for_prompt(
            m,
            ctx.remote_host.as_deref(),
            Some(ctx.env.cwd.as_str()).filter(|c| !c.is_empty()),
        ),
        None => Vec::new(),
    };
    let (tools, system_prompt, system_prompt_tail) = mode_capabilities(agent_mode, &ctx, &memories);
    let env = crate::agent::runner::AgentEnv {
        local: Box::new(crate::agent::store::LocalStore),
        remote: remote_watch.map(|watch| {
            Box::new(crate::agent::store::RemoteStore::new(watch))
                as Box<dyn crate::agent::store::FileStore>
        }),
        system_prompt,
        system_prompt_tail,
        tools,
        window: ctx.window,
        default_scope: ctx.default_scope,
        session_tx: None,
        // "Current session" bindings for a scopeless host/dir save_memory:
        // the focused pane's host identity and working directory.
        host: ctx.remote_host.clone(),
        cwd: Some(ctx.env.cwd.clone()).filter(|c| !c.is_empty()),
        memory: ctx.memory.clone(),
        // Snippet snapshot frozen at send time; empty ⇔ skills disabled.
        skills: ctx.skills.clone(),
        // File-skill dirs frozen at send time; None ⇔ file skills disabled.
        // The scan itself runs on the runner thread, before turn 1.
        file_skills: ctx.file_skills.clone(),
        skill_files: Vec::new(),
        skill_stats: ctx.skill_stats.clone(),
        // Frozen for skill-load attribution: which memory entries went into
        // THIS turn's prompt (empty = memory off or no matches).
        matched_memory_ids: memories.iter().map(|m| m.id).collect(),
    };
    // The stream layer polls this flag between chunks, so Stop cancels an
    // in-flight model request instead of waiting for it to finish.
    let provider = crate::agent::runner::LlmTurnProvider::new(cfg, String::new())
        .with_abort(agent.lock().map(|s| s.abort.clone()).unwrap_or_default());
    crate::agent::runner::spawn_agent_turn(provider, env, agent, text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::types::{os_label, shell_label};

    fn agent_ctx() -> AgentContext {
        AgentContext {
            env: ExecutionEnvironment {
                os: "macOS".to_string(),
                arch: "aarch64".to_string(),
                shell: "zsh".to_string(),
                cwd: "/tmp/work".to_string(),
                host: None,
            },
            local_root: "/tmp/work".to_string(),
            remote_root: None,
            remote_host: None,
            remote_watch: None,
            remote_state: None,
            roster: Vec::new(),
            window: crate::ui_port::WindowToken(0xA11),
            default_scope: crate::agent::types::Scope::Local,
            terminal_digest: None,
            memory: None,
            skills: Vec::new(),
            file_skills: None,
            skill_stats: None,
        }
    }

    fn roster_row(
        tab_id: u64,
        session_id: u64,
        tab_active: bool,
    ) -> crate::agent::session::SessionInfo {
        crate::agent::session::SessionInfo {
            tab_id,
            tab_title: format!("Terminal {tab_id}"),
            tab_active,
            session_id,
            session_focused: true,
            kind: "local",
            host: None,
            state: "running".to_string(),
            cwd: Some("/tmp/work".to_string()),
        }
    }

    #[test]
    fn default_state_is_closed_idle() {
        let s = AiChatState::default();
        assert!(!s.open);
        assert!(!s.agent_mode);
        assert!(s.confirm_run.is_none());
        assert!(s.pending_run.is_none());
        assert!(!s.agent.lock().unwrap().is_running());
    }

    #[test]
    fn system_prompt_embeds_local_environment() {
        let env = ExecutionEnvironment::local();
        let prompt = build_system_prompt(&env, &[], None, &[], &[]);
        // OS, arch, shell, and working directory should all be described.
        assert!(prompt.contains(&env.os));
        assert!(prompt.contains(&env.arch));
        assert!(prompt.contains(&env.shell));
        assert!(prompt.contains("local machine"));
        // The prompt must instruct code-block formatting so Run works.
        assert!(prompt.contains("```sh"));
        // The Markdown contract: no ATX headings, dash/number lists only,
        // no tables, LaTeX math.
        assert!(prompt.contains("Never use ATX headings"));
        assert!(prompt.contains("`- ` for bullet lists"));
        assert!(prompt.contains("Do not use Markdown tables"));
        assert!(prompt.contains("inline `$...$`"));
    }

    #[test]
    fn system_prompt_embeds_remote_environment() {
        let env = ExecutionEnvironment {
            os: "Linux".to_string(),
            arch: "x86_64".to_string(),
            shell: "bash".to_string(),
            cwd: "/home/alice".to_string(),
            host: Some("alice@prod-01".to_string()),
        };
        let prompt = build_system_prompt(&env, &[], None, &[], &[]);
        assert!(prompt.contains("Linux"));
        assert!(prompt.contains("x86_64"));
        assert!(prompt.contains("bash"));
        assert!(prompt.contains("/home/alice"));
        assert!(prompt.contains("alice@prod-01"));
        assert!(prompt.contains("connected to remote host"));
    }

    #[test]
    fn local_environment_has_no_host() {
        let env = ExecutionEnvironment::local();
        assert!(env.host.is_none());
        assert!(!env.os.is_empty());
        assert!(!env.shell.is_empty());
    }

    #[test]
    fn shell_label_is_basename() {
        let s = shell_label();
        assert!(!s.contains('/'));
        assert!(!s.is_empty());
    }

    #[test]
    fn os_label_is_nonempty() {
        assert!(!os_label().is_empty());
    }

    #[test]
    fn mode_capabilities_chat_advertises_no_tools() {
        let ctx = agent_ctx();
        let (tools, prompt, tail) = mode_capabilities(false, &ctx, &[]);
        assert!(tools.is_empty(), "chat mode must advertise no tools");
        // The chat prompt is the command-assistant one (env + code blocks).
        assert_eq!(
            prompt,
            build_system_prompt(
                &ctx.env,
                &ctx.roster,
                ctx.terminal_digest.as_ref(),
                &[],
                &[]
            )
        );
        assert!(prompt.contains("```sh"));
        // Chat never needs the roster splice point: its tail stays empty.
        assert!(tail.is_empty(), "chat prompts must have an empty tail");
        // Empty roster → no roster block.
        assert!(!prompt.contains("Addressing contract"));
    }

    #[test]
    fn system_prompt_grounds_session_ids_from_roster() {
        let mut ctx = agent_ctx();
        ctx.roster = vec![roster_row(7, 3, true)];
        let prompt = build_system_prompt(
            &ctx.env,
            &ctx.roster,
            ctx.terminal_digest.as_ref(),
            &[],
            &[],
        );
        assert!(prompt.contains("tab 7 \"Terminal 7\" [active]"));
        assert!(prompt.contains("session 3"));
        assert!(prompt.contains("never guess or invent ids"));
    }

    #[test]
    fn agent_prompt_embeds_roster_and_contract() {
        let mut ctx = agent_ctx();
        ctx.roster = vec![roster_row(7, 3, true), roster_row(9, 4, false)];
        let p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(p.contains("tab 7 \"Terminal 7\" [active]"));
        assert!(p.contains("tab 9 \"Terminal 9\""));
        assert!(p.contains("session 3"));
        assert!(p.contains("session 4"));
        assert!(p.contains("never guess or invent ids"));
    }

    #[test]
    fn mode_capabilities_agent_advertises_file_tools() {
        let mut ctx = agent_ctx();
        // Memory + skills + file skills on → the full tool set.
        ctx.memory = Some(temp_store());
        ctx.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            "/tmp/full-lens-skills",
            None,
            crate::agent::types::Scope::Local,
        ));
        ctx.skills = vec![crate::config::Snippet {
            id: "1".into(),
            name: "deploy".into(),
            command: "deploy".into(),
            group: String::new(),
            description: String::new(),
        }];
        let (tools, head, tail) = mode_capabilities(true, &ctx, &[]);
        let specs = crate::agent::tools::tool_specs();
        assert_eq!(tools.len(), specs.len());
        assert_eq!(
            tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            specs.iter().map(|t| t.name.as_str()).collect::<Vec<_>>()
        );
        assert_eq!(
            format!("{head}{tail}"),
            build_agent_system_prompt(&ctx, &[], &ctx.skills)
        );
        assert!(head.contains("file agent"));
        assert!(tail.contains("edit_file"));
    }

    /// A store over a nonexistent path: empty, and saves would go nowhere
    /// harmful (only `mode_capabilities` reads the Some/None fold here).
    fn temp_store() -> crate::agent::memory::MemoryHandle {
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::agent::memory::MemoryStore::load(std::path::Path::new(
                "/tmp/portal_ai_chat_nonexistent/ai_memory.json",
            )),
        ))
    }

    #[test]
    fn mode_capabilities_filters_memory_tools_when_disabled() {
        // agent_ctx() ships memory: None + empty skills → both capability
        // groups are stripped from the agent set; the file/session tools
        // stay.
        let ctx = agent_ctx();
        let (tools, ..) = mode_capabilities(true, &ctx, &[]);
        assert_eq!(tools.len(), 12);
        assert!(
            tools
                .iter()
                .all(|t| !crate::agent::tools::is_memory_tool(&t.name)),
            "a disabled turn must not offer the memory tools"
        );

        // Memory on, skills off → the two memory tools come back.
        let mut on = agent_ctx();
        on.memory = Some(temp_store());
        let (tools, ..) = mode_capabilities(true, &on, &[]);
        assert_eq!(tools.len(), 14);
        assert!(tools
            .iter()
            .any(|t| t.name == crate::agent::tools::TOOL_SAVE_MEMORY));
        assert!(tools
            .iter()
            .any(|t| t.name == crate::agent::tools::TOOL_FORGET_MEMORY));

        // Skills on, memory off → only run_skill comes back.
        let mut sk = agent_ctx();
        sk.skills = vec![crate::config::Snippet {
            id: "1".into(),
            name: "deploy".into(),
            command: "deploy".into(),
            group: String::new(),
            description: String::new(),
        }];
        let (tools, ..) = mode_capabilities(true, &sk, &[]);
        assert_eq!(tools.len(), 13);
        assert!(tools
            .iter()
            .any(|t| t.name == crate::agent::tools::TOOL_RUN_SKILL));
        assert!(tools
            .iter()
            .all(|t| !crate::agent::tools::is_memory_tool(&t.name)));

        // Both on → the full set. load_skill joins only when file-skill
        // dirs are folded in too (agent_ctx() ships None).
        let mut both = sk;
        both.memory = Some(temp_store());
        both.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            "/tmp/both-on-skills",
            None,
            crate::agent::types::Scope::Local,
        ));
        let (tools, ..) = mode_capabilities(true, &both, &[]);
        assert_eq!(tools.len(), 16);

        // Chat mode advertises no tools in either case.
        let (chat_tools, ..) = mode_capabilities(false, &both, &[]);
        assert!(chat_tools.is_empty());
    }

    #[test]
    fn mode_capabilities_strip_skill_tool_when_disabled() {
        // Empty skills ⇔ disabled: run_skill must vanish from the set while
        // every other tool stays.
        let ctx = agent_ctx();
        let (tools, ..) = mode_capabilities(true, &ctx, &[]);
        assert!(
            tools
                .iter()
                .all(|t| !crate::agent::tools::is_skill_tool(&t.name)),
            "a skills-off turn must not offer run_skill"
        );
    }

    #[test]
    fn mode_capabilities_strips_load_skill_when_file_skills_none() {
        // file_skills: None ⇔ file-skills disabled: load_skill must vanish
        // from the set while every other tool stays; Some(dirs) keeps it.
        let mut on = agent_ctx();
        on.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            "/tmp/work/.portal/skills",
            None,
            crate::agent::types::Scope::Local,
        ));
        let ctx = agent_ctx();
        let (off, ..) = mode_capabilities(true, &ctx, &[]);
        let (enabled, ..) = mode_capabilities(true, &on, &[]);
        assert!(
            off.iter()
                .all(|t| !crate::agent::tools::is_file_skill_tool(&t.name)),
            "a file-skills-off turn must not offer load_skill"
        );
        assert!(
            enabled
                .iter()
                .any(|t| t.name == crate::agent::tools::TOOL_LOAD_SKILL),
            "a file-skills-on turn must offer load_skill"
        );
    }

    #[test]
    fn agent_prompt_head_ends_after_skills_block_and_tail_holds_rules() {
        // The split point matters: the runner splices the file-skill roster
        // between head and tail, so the head must end with the snippet block
        // and the tail must carry memory → digest → tool rules, in order.
        let mut ctx = agent_ctx();
        ctx.roster = vec![roster_row(7, 3, true)];
        ctx.terminal_digest = Some(crate::terminal::digest::TerminalDigest {
            viewport: "vaniot@mac ~ % cargo test".to_string(),
            alt_screen: false,
            tail: String::new(),
            jobs: Vec::new(),
        });
        let (head, tail) = build_agent_prompt_parts(&ctx, &[], &[]);
        assert!(head.contains("Addressing contract"));
        assert!(!head.contains("Tool rules:"));
        assert!(tail.contains("Tool rules:"));
        assert!(tail.contains("Markdown contract"));
        assert!(tail.contains("cargo test"), "digest belongs to the tail");
        let joined = format!("{head}{tail}");
        assert_eq!(joined, build_agent_system_prompt(&ctx, &[], &[]));
        assert!(
            joined.find("session 3").unwrap() < joined.find("cargo test").unwrap(),
            "roster must stay before the digest"
        );
    }

    #[test]
    fn both_prompts_render_skills_block_between_roster_and_memory() {
        let skills = vec![crate::config::Snippet {
            id: "1".into(),
            name: "deploy".into(),
            command: "deploy {{host}}".into(),
            group: "Ops".into(),
            description: "Ships the app".into(),
        }];
        let mut ctx = agent_ctx();
        ctx.roster = vec![roster_row(7, 3, true)];
        ctx.terminal_digest = Some(crate::terminal::digest::TerminalDigest {
            viewport: "vaniot@mac ~ % cargo test".to_string(),
            alt_screen: false,
            tail: String::new(),
            jobs: Vec::new(),
        });

        // Agent prompt: roster < skills < memory < digest.
        let entries = vec![KnowledgeEntry {
            id: 7,
            text: "use pnpm in this repo".to_string(),
            scope: crate::agent::memory::MemoryScope::Global,
            created_at: 1,
            last_used_at: 1,
            use_count: 0,
        }];
        let agent_p = build_agent_system_prompt(&ctx, &entries, &skills);
        let roster_at = agent_p.find("Addressing contract").expect("roster");
        let skills_at = agent_p.find("Skills the user saved").expect("skills block");
        let memory_at = agent_p.find("Long-term knowledge").expect("memory block");
        let digest_at = agent_p.find("Focused terminal snapshot").expect("digest");
        assert!(roster_at < skills_at && skills_at < memory_at && memory_at < digest_at);
        // Content: name, description, template, params.
        assert!(agent_p.contains("name: deploy"));
        assert!(agent_p.contains("description: Ships the app"));
        assert!(agent_p.contains("command: deploy {{host}}"));

        // Chat prompt carries the block in the same slot.
        let chat_p = build_system_prompt(
            &ctx.env,
            &ctx.roster,
            ctx.terminal_digest.as_ref(),
            &entries,
            &skills,
        );
        let chat_skills_at = chat_p.find("Skills the user saved").expect("skills");
        let chat_memory_at = chat_p.find("Long-term knowledge").expect("memory");
        assert!(chat_skills_at < chat_memory_at);
    }

    #[test]
    fn no_skills_renders_no_block() {
        let ctx = agent_ctx();
        let agent_p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(!agent_p.contains("Skills the user saved"));
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, None, &[], &[]);
        assert!(!chat_p.contains("Skills the user saved"));
    }

    #[test]
    fn both_prompts_render_memory_block_between_roster_and_digest() {
        let entries = vec![KnowledgeEntry {
            id: 7,
            text: "use pnpm in this repo".to_string(),
            scope: crate::agent::memory::MemoryScope::Global,
            created_at: 1,
            last_used_at: 1,
            use_count: 0,
        }];
        let digest = crate::terminal::digest::TerminalDigest {
            viewport: "vaniot@mac ~ % cargo test".to_string(),
            alt_screen: false,
            tail: String::new(),
            jobs: Vec::new(),
        };
        let mut ctx = agent_ctx();
        ctx.roster = vec![roster_row(7, 3, true)];
        ctx.terminal_digest = Some(digest.clone());

        // Agent prompt: the block renders and lands AFTER the roster (its
        // ids ground the forget_memory tool) but BEFORE the volatile
        // terminal digest.
        let agent_p = build_agent_system_prompt(&ctx, &entries, &[]);
        assert!(agent_p.contains("Long-term knowledge"));
        assert!(agent_p.contains("- [id 7] use pnpm in this repo (scope: global)"));
        let roster_at = agent_p.find("Addressing contract").expect("roster present");
        let memory_at = agent_p.find("Long-term knowledge").expect("memory present");
        let digest_at = agent_p
            .find("Focused terminal snapshot")
            .expect("digest present");
        assert!(memory_at > roster_at && memory_at < digest_at);
        // The memory section itself is prose bullets, not a fenced block
        // (the digest section around it IS fenced raw terminal text).
        let memory_section = &agent_p[memory_at..digest_at];
        assert!(
            !memory_section.contains("```"),
            "entries are prose bullets, not a fenced block"
        );

        // The chat prompt carries the same block in the same position.
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, Some(&digest), &entries, &[]);
        assert!(chat_p.contains("Long-term knowledge"));
        let chat_roster_at = chat_p.find("Addressing contract").expect("roster");
        let chat_memory_at = chat_p.find("Long-term knowledge").expect("memory");
        let chat_digest_at = chat_p.find("Focused terminal snapshot").expect("digest");
        assert!(
            chat_memory_at > chat_roster_at && chat_memory_at < chat_digest_at,
            "chat prompt ordering must match the agent prompt"
        );
    }

    #[test]
    fn no_memory_renders_no_block() {
        // Empty selection (or memory off) → no block in either prompt.
        let ctx = agent_ctx();
        let agent_p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(!agent_p.contains("Long-term knowledge"));
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, None, &[], &[]);
        assert!(!chat_p.contains("Long-term knowledge"));
    }

    #[test]
    fn agent_prompt_embeds_roots_and_tool_rules() {
        let p = build_agent_system_prompt(&agent_ctx(), &[], &[]);
        // Local context + starting directory.
        assert!(p.contains("macOS"));
        assert!(p.contains("aarch64"));
        assert!(p.contains("/tmp/work"));
        // Tool contract essentials.
        assert!(p.contains("absolute"));
        assert!(p.contains("edit_file"));
        assert!(p.contains("write_file"));
        assert!(p.contains("reject"));
        // Local-focused pane → local is the DEFAULT; no remote is offered.
        assert!(p.contains("local machine by DEFAULT"));
        assert!(!p.contains("scope \"remote\""));
        // The markdown contract is shared with the chat prompt.
        assert!(p.contains("Never use ATX headings"));
    }

    #[test]
    fn agent_prompt_announces_connected_remote() {
        let mut ctx = agent_ctx();
        ctx.default_scope = crate::agent::types::Scope::Remote;
        ctx.remote_root = Some("/srv/app".to_string());
        ctx.remote_host = Some("prod-01".to_string());
        // A live endpoint watch: the prompt says remote is the DEFAULT and
        // that calls wait for a still-coming-up session, but reconnecting a
        // disconnected one goes through the reconnect_pane tool.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<crate::sftp::SftpCommand>();
        ctx.remote_watch = Some(std::sync::Arc::new(move || {
            crate::agent::store::RemoteEndpointPoll::Ready(tx.clone())
        }));
        ctx.remote_state = Some("connected".to_string());
        let p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(p.contains("prod-01"));
        assert!(p.contains("/srv/app"));
        // The remote host is the DEFAULT target, not an opt-in scope.
        assert!(p.contains("by DEFAULT"));
        assert!(p.contains("pass \"local\""));
        // Disconnect handling points the model at the guarded tool.
        assert!(p.contains("reconnect_pane"));
    }

    #[test]
    fn agent_prompt_warns_when_ssh_pane_has_no_channel_yet() {
        // SSH-focused pane with NO endpoint watch at all (a server that
        // cannot host the channel): the default stays remote and the model
        // must report, never write locally.
        let mut ctx = agent_ctx();
        ctx.default_scope = crate::agent::types::Scope::Remote;
        ctx.remote_host = Some("prod-01".to_string());
        ctx.remote_root = None;
        let p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(p.contains("prod-01"));
        assert!(p.contains("no SFTP endpoint"));
        assert!(p.contains("report that instead of writing to the local machine"));
    }

    #[test]
    fn both_prompts_render_terminal_digest_block() {
        let digest = crate::terminal::digest::TerminalDigest {
            viewport: "vaniot@mac ~ % cargo test".to_string(),
            alt_screen: false,
            tail: "warning: unused import".to_string(),
            jobs: vec![crate::terminal::digest::JobSummary {
                exit_code: Some(0),
                ran: std::time::Duration::from_secs(125),
                finished_ago: std::time::Duration::from_secs(240),
            }],
        };
        // Agent prompt: the block rides AgentContext.
        let mut ctx = agent_ctx();
        // The ordering assertion needs a roster block to anchor against
        // (agent_ctx() ships an empty roster → no roster section).
        ctx.roster = vec![roster_row(7, 3, true)];
        ctx.terminal_digest = Some(digest.clone());
        let agent_p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(agent_p.contains("Focused terminal snapshot"));
        assert!(agent_p.contains("vaniot@mac ~ % cargo test"));
        assert!(agent_p.contains("- exit code 0, ran 2m 05s, finished 4m 00s ago"));
        // The block lands after the roster section.
        let roster_at = agent_p.find("Addressing contract").expect("roster present");
        let digest_at = agent_p
            .find("Focused terminal snapshot")
            .expect("digest present");
        assert!(digest_at > roster_at);
        // Chat prompt: the block is the third parameter.
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, Some(&digest), &[], &[]);
        assert!(chat_p.contains("Focused terminal snapshot"));
        assert!(chat_p.contains("Scrollback just above the screen"));
    }

    #[test]
    fn alt_screen_digest_replaces_viewport_with_a_note() {
        let digest = crate::terminal::digest::TerminalDigest {
            viewport: String::new(),
            alt_screen: true,
            tail: "before vim".to_string(),
            jobs: Vec::new(),
        };
        let mut ctx = agent_ctx();
        ctx.terminal_digest = Some(digest.clone());
        let agent_p = build_agent_system_prompt(&ctx, &[], &[]);
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, Some(&digest), &[], &[]);
        for p in [&agent_p, &chat_p] {
            assert!(p.contains("Focused terminal snapshot"));
            assert!(p.contains("alternate screen"), "the note must say why");
            // "content withheld" must not read as "blank screen".
            assert!(!p.contains("(screen is empty)"));
            assert!(p.contains("before vim"), "tail survives the suppression");
        }
    }

    #[test]
    fn no_digest_renders_no_block() {
        let ctx = agent_ctx();
        assert!(ctx.terminal_digest.is_none());
        let agent_p = build_agent_system_prompt(&ctx, &[], &[]);
        assert!(!agent_p.contains("Focused terminal snapshot"));
        let chat_p = build_system_prompt(&ctx.env, &ctx.roster, None, &[], &[]);
        assert!(!chat_p.contains("Focused terminal snapshot"));
    }

    #[test]
    fn agent_state_lives_in_chat_state_by_default() {
        let s = AiChatState::default();
        let a = s.agent.lock().unwrap();
        assert!(!a.is_running());
        assert!(!a.auto_apply);
        assert!(a.entries.is_empty());
        assert!(a.history.is_empty());
    }
}
