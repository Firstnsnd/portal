//! # Agent loop runner
//!
//! Drives the multi-turn tool loop: stream a model turn, execute its tool
//! calls (writes gated by user approval), feed the results back, repeat.
//!
//! Threading mirrors `ui::state::ai_chat::begin_ai_turn`: a plain OS thread
//! mutates shared state behind `Arc<Mutex<..>>` and wakes the UI through
//! `crate::repaint`. The core [`run_agent_loop`] is synchronous and takes a
//! [`TurnProvider`] so tests can script turns without any network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;

use crate::llm::types::{
    trim_history, ChatItem, ChatMessage, ChatRole, LlmConfig, ToolCall, ToolResult, ToolSpec,
    TurnOutcome, MAX_HISTORY_ITEMS,
};

use super::diff::{diff_lines, DiffView};
use super::memory::{
    unix_now, with_store, AddError, KnowledgeEntry, MemoryHandle, MemoryScope, SecretCategory,
    MAX_ENTRIES, MAX_ENTRY_CHARS,
};
use super::session::{self, ArmedCommand, SessionRequest, SplitArg};
use super::store::FileStore;
use super::tools::{
    cap_tool_result, format_listing, parse_tool_call, prepare_change, ApprovalNeed, PlannedChange,
    ToolRequest,
};
use super::types::{
    AgentRunHandle, ApprovalDecision, PendingApproval, RunStatus, Scope, ToolCard, ToolStatus,
    TranscriptEntry, MAX_AGENT_TURNS,
};

/// How long a session-tool request may wait for the GUI's reply. The GUI
/// services requests once per frame, so even a busy window answers far
/// inside this; the bound only guards a closing/quitting app.
const SESSION_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Bridge sender: queues one request for the GUI. `None` (production) uses
/// the static channel (`session::send_session_request`); tests inject a
/// fake to stay off the process-global channel.
pub type SessionSender = Arc<dyn Fn(SessionRequest) -> Result<(), String> + Send + Sync>;

/// Model backend for one agent run.
pub trait TurnProvider: Send {
    fn turn(
        &mut self,
        items: &[ChatItem],
        tools: &[ToolSpec],
        on_text: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, String>;
}

/// Real provider over [`crate::llm::stream::stream_chat_with_tools`]. The API
/// key is resolved from the keychain lazily on first use (i.e. on the runner
/// thread, never blocking the UI).
pub struct LlmTurnProvider {
    cfg: LlmConfig,
    api_key: String,
    /// The run's Stop flag, polled by the streaming read loop between
    /// chunks, so Stop cancels an in-flight model request. `None` = never
    /// abort (tests).
    abort: Option<Arc<AtomicBool>>,
}

impl LlmTurnProvider {
    pub fn new(cfg: LlmConfig, api_key: String) -> Self {
        Self {
            cfg,
            api_key,
            abort: None,
        }
    }

    /// Attach the run's abort flag (see [`AgentRunState::abort`]).
    pub fn with_abort(mut self, abort: Arc<AtomicBool>) -> Self {
        self.abort = Some(abort);
        self
    }

    fn ensure_key(&mut self) -> Result<(), String> {
        if self.api_key.is_empty() {
            let backend = match self.cfg.backend {
                crate::llm::types::LlmBackend::OpenAiCompatible => "openai",
                crate::llm::types::LlmBackend::Anthropic => "anthropic",
            };
            self.api_key =
                crate::config::load_llm_api_key(backend).ok_or_else(|| "no_api_key".to_string())?;
        }
        Ok(())
    }
}

impl TurnProvider for LlmTurnProvider {
    fn turn(
        &mut self,
        items: &[ChatItem],
        tools: &[ToolSpec],
        on_text: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, String> {
        self.ensure_key()?;
        let never_abort = AtomicBool::new(false);
        let abort = self.abort.as_deref().unwrap_or(&never_abort);
        crate::llm::stream::stream_chat_with_tools(
            &self.cfg,
            &self.api_key,
            items,
            tools,
            abort,
            on_text,
        )
    }
}

/// Filesystem access + prompt the runner needs for one session context.
pub struct AgentEnv {
    /// Always present: the local machine.
    pub local: Box<dyn FileStore>,
    /// Present only when an SFTP session is connected for this context.
    pub remote: Option<Box<dyn FileStore>>,
    /// What an omitted `scope` on a file-tool call means: the focused
    /// pane's host (remote for an SSH pane, local otherwise). Also the
    /// guard a failing remote call must not fall back past — the runner
    /// reports "no SFTP channel" rather than writing locally.
    pub default_scope: Scope,
    /// System prompt (tool contract + environment, built by the UI layer).
    pub system_prompt: String,
    /// Tools advertised to the model for this run. Chat-mode turns pass an
    /// empty list: the request builders then degrade any tool-carrying
    /// history to plain text echoes (see `llm::types::degrade_tool_history`).
    pub tools: Vec<ToolSpec>,
    /// The window hosting the drawer that spawned this run — the opaque
    /// token every session request is bound to (the bridge refuses requests
    /// for other windows).
    pub window: crate::ui_port::WindowToken,
    /// Session-request sender (see [`SessionSender`]); `None` = the static
    /// channel.
    pub session_tx: Option<SessionSender>,
    /// The focused session's host identity (`user@host`, as rendered by the
    /// panel context) — the "current session" binding for a host-scoped
    /// `save_memory`. `None` on a local-only context.
    pub host: Option<String>,
    /// The focused session's working directory (remote cwd for SSH panes,
    /// OSC 7 for local) — the "current session" binding for a dir-scoped
    /// `save_memory`.
    pub cwd: Option<String>,
    /// The knowledge store this run may save to / forget from. `None` =
    /// memory is disabled for the turn (capability-filtered tools never
    /// reach here; this is the defensive backstop with its own clean
    /// error).
    pub memory: Option<MemoryHandle>,
    /// The snippet library snapshot frozen at send time. Empty = skills
    /// are disabled for the turn (capability-filtered tools never reach
    /// here; an empty list still resolves as "unknown skill" cleanly).
    pub skills: Vec<crate::config::Snippet>,
    /// File-based skill scan targets for this run. `None` = disabled for
    /// the turn (the capability filter strips `load_skill`; this field is
    /// the defensive backstop).
    pub file_skills: Option<crate::agent::skill_files::SkillDirs>,
    /// Scanned file skills, frozen by [`hydrate_skill_files`] on the
    /// runner thread before turn 1. Empty = disabled or nothing found
    /// (load_skill is stripped in both cases).
    pub skill_files: Vec<crate::agent::skill_files::SkillFile>,
    /// Usage-stats store for file skills (`None` = stats disabled, e.g.
    /// in tests; production folds the process-wide handle). Recorded on
    /// every approved `load_skill`.
    pub skill_stats: Option<crate::agent::skill_stats::SkillStatsHandle>,
    /// Ids of the memory entries injected into this run's prompt, frozen by
    /// the caller (`begin_ai_turn`) at send time for skill-load attribution.
    /// Empty = memory off or no matches — never read for behavior, only
    /// recorded.
    pub matched_memory_ids: Vec<u64>,
    /// Volatile tail of the system prompt (memory + digest + tool rules).
    /// `hydrate_skill_files` appends the file-skills roster to
    /// `system_prompt` BEFORE this, so stable knowledge stays ahead of the
    /// volatile screen snapshot without touching `run_agent_loop`.
    pub system_prompt_tail: String,
}

/// Tool-result content fed back when this run has no remote endpoint at all
/// (the focused pane is local — there is no remote host). An SSH pane whose
/// session is still coming up goes through the endpoint watch instead: the
/// call waits, and only a disconnected/erroring session fails with its real
/// reason.
pub const NO_REMOTE_SESSION: &str = "Error: no remote host exists for this run — the \
focused pane is a local session. Use scope \"local\" for these files; ask the user to \
connect a host if they need remote work.";

/// Spawn the loop on a background thread. The user message and every
/// transcript update are written into `handle` by the runner itself — the
/// caller must NOT pre-push the user message.
pub fn spawn_agent_turn<P: TurnProvider + Send + 'static>(
    provider: P,
    env: AgentEnv,
    handle: AgentRunHandle,
    user_message: String,
) {
    let runner_handle = Arc::clone(&handle);
    let spawned = std::thread::Builder::new()
        .name("ai-agent".to_string())
        .spawn(move || {
            let mut provider = provider;
            // The file-skill scan does local-fs/SFTP I/O, so it runs HERE —
            // the UI threads freeze only directories, never touch files.
            // `run_agent_loop` takes `&AgentEnv`, so the scan must mutate
            // the local copy before the loop borrows it.
            let mut env = env;
            hydrate_skill_files(&mut env, &user_message);
            run_agent_loop(&mut provider, &env, &runner_handle, user_message);
        });
    if spawned.is_err() {
        if let Ok(mut s) = handle.lock() {
            s.status = RunStatus::Failed("could not spawn the agent thread".to_string());
            s.error = Some("could not spawn the agent thread".to_string());
        }
        crate::repaint::notify_repaint();
    }
}

/// Freeze the file-skill layer for this run (runner thread only, before
/// turn 1): scan global + project dirs, splice the roster into the prompt
/// ahead of its volatile tail, and strip `load_skill` when nothing was
/// found — the model must see neither a roster nor the tool when there is
/// nothing to load. Chat turns advertise no tools and get no roster; they
/// only need the frozen scan for a leading `/name` slash dispatch, so a
/// plain chat message skips the scan entirely (over SFTP it is a serial
/// listdir-plus-reads tax on every message).
fn hydrate_skill_files(env: &mut AgentEnv, user_message: &str) {
    let tail = std::mem::take(&mut env.system_prompt_tail);
    if let Some(dirs) = env.file_skills.clone() {
        let agent_turn = !env.tools.is_empty();
        // Chat: only a slash-prefixed draft can dispatch (the composer sends
        // trimmed text and `slash_dispatch_split` demands the bare prefix;
        // ASCII `/` or full-width `／`).
        let maybe_dispatch = crate::agent::skill_files::slash_prefix_len(user_message).is_some();
        if agent_turn || maybe_dispatch {
            let files = crate::agent::skill_files::scan_dirs(
                &dirs,
                env.local.as_ref(),
                env.remote.as_deref(),
            );
            if agent_turn {
                if files.is_empty() {
                    env.tools
                        .retain(|t| t.name != crate::agent::tools::TOOL_LOAD_SKILL);
                } else {
                    let block = crate::agent::skill_files::roster_block(&files);
                    env.system_prompt.push_str(&block);
                }
            }
            env.skill_files = files;
        }
    }
    env.system_prompt.push_str(&tail);
}

/// A `/name args` dispatch resolved against the frozen scan: everything
/// needed to expand the skill body into the wire prompt.
struct SlashDispatch {
    name: String,
    path: String,
    prompt: String,
}

/// Expand a leading `/name` dispatch (Claude-style slash invocation) into
/// the wire prompt. `None` → the typed text goes out verbatim: not a
/// dispatch, an unknown/ambiguous name, an unreadable body, or no scan.
/// The user explicitly picked the skill, so no approval dialog gates the
/// expansion — the commands the skill suggests still go through
/// `run_command` and its own approval. The body read is fs/SFTP I/O: it
/// runs here — after the run slot is claimed, never under the lock (the
/// UI polls the run status every frame and must not wait on it).
fn expand_slash_dispatch(env: &AgentEnv, typed: &str) -> Option<SlashDispatch> {
    let (skill, _rest) = crate::agent::skill_files::slash_dispatch_split(&env.skill_files, typed)?;
    let store: &dyn FileStore = match skill.scope {
        Scope::Local => env.local.as_ref(),
        Scope::Remote => env.remote.as_deref()?,
    };
    let body = store.read(&skill.path).ok()?;
    // The nudge names `save_memory`, so it may only ride along when that
    // tool is actually advertised this run: memory on AND a real tool set
    // (chat turns advertise no tools — memory alone would be dead text).
    let memory_tools_advertised = env.memory.is_some() && !env.tools.is_empty();
    Some(SlashDispatch {
        name: skill.name.clone(),
        path: skill.path.clone(),
        prompt: crate::agent::skill_files::expand_slash_prompt(
            skill,
            typed,
            &cap_tool_result(body),
            memory_tools_advertised,
        ),
    })
}

/// Run the agent loop synchronously until the model stops calling tools, the
/// turn budget is exhausted, the user aborts, or a transport error occurs.
pub fn run_agent_loop(
    provider: &mut dyn TurnProvider,
    env: &AgentEnv,
    handle: &AgentRunHandle,
    user_message: String,
) {
    // Idle guard: refuse a second loop on this tab instead of interleaving two
    // runners into one transcript. The composer disables Send while a run is
    // in flight, so this is a belt-and-braces guard (feedback watcher racing a
    // fresh user message, a slow thread spawn landing after a new turn…).
    // The guard and the claim share one lock section: from this moment a
    // second loop must be refused, NOT from when this one's (possibly
    // SFTP-speed) expansion below finishes.
    {
        let mut s = lock(handle);
        if s.is_running() {
            s.error = Some("an AI turn is already running in this tab".to_string());
            return;
        }
        s.status = RunStatus::Streaming;
    }
    let (decision_tx, decision_rx) = mpsc::channel::<ApprovalDecision>();
    // Client-side expansion of a leading `/name` dispatch: the wire prompt
    // carries the skill body, while the transcript keeps showing what the
    // user typed. The body read is I/O — it runs AFTER the claim but never
    // under the lock (the UI polls the run status every frame).
    let expansion = expand_slash_dispatch(env, &user_message);
    {
        let mut s = lock(handle);
        s.entries.push(TranscriptEntry::User {
            text: user_message.clone(),
        });
        let wire = expansion
            .as_ref()
            .map_or_else(|| user_message.clone(), |d| d.prompt.clone());
        s.history.push(ChatItem::Text(ChatMessage::user(wire)));
        s.error = None;
        s.decisions = Some(decision_tx);
        // Run clock + clear any residue from a previous run that ended in a
        // user stop (same reason `begin_ai_turn` resets the abort flag).
        s.started_at = Some(std::time::Instant::now());
        s.stopped_by_user = false;
    }
    // Observability: a slash dispatch is an explicit user invocation, but
    // it must count like an approved load — name, path, and the typed line
    // as the trigger (the expanded prompt deliberately leads with it, so
    // the wire history records the same trigger for later model-initiated
    // loads in this run).
    if let (Some(d), Some(stats)) = (&expansion, &env.skill_stats) {
        crate::agent::skill_stats::record_load(
            stats,
            &d.name,
            &d.path,
            &user_message,
            &env.matched_memory_ids,
        );
    }
    repaint();

    let tools: &[ToolSpec] = &env.tools;
    for turn_idx in 0..MAX_AGENT_TURNS {
        if aborted(handle) {
            finalize_stopped(handle);
            return;
        }

        // ── Stream one model turn over (system + trimmed history) ────────
        let mut items = Vec::with_capacity(handle.lock().map(|s| s.history.len()).unwrap_or(0) + 1);
        items.push(ChatItem::Text(ChatMessage::system(
            env.system_prompt.clone(),
        )));
        if let Ok(s) = handle.lock() {
            items.extend(trim_history(&s.history, MAX_HISTORY_ITEMS));
        }

        {
            let mut s = lock(handle);
            s.streaming_text = Some(String::new());
        }
        repaint();
        let outcome = provider.turn(&items, tools, &mut |t| {
            if let Ok(mut s) = handle.lock() {
                if let Some(buf) = s.streaming_text.as_mut() {
                    buf.push_str(t);
                }
            }
            repaint();
        });
        {
            let mut s = lock(handle);
            s.streaming_text = None;
        }
        // A Stop pressed while the request was in flight lands here (the
        // stream layer returned early): honor it before treating whatever
        // the transport produced as an error.
        if aborted(handle) {
            finalize_stopped(handle);
            return;
        }
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                finalize_failed(handle, e);
                return;
            }
        };

        let turn_text = outcome.text;
        if !turn_text.is_empty() {
            let mut s = lock(handle);
            s.entries.push(TranscriptEntry::Assistant {
                text: turn_text.clone(),
            });
        }

        if outcome.tool_calls.is_empty() {
            // Final reply: keep it in the wire history so a follow-up user
            // message sees the assistant's answer before it.
            if !turn_text.is_empty() {
                lock(handle)
                    .history
                    .push(ChatItem::Text(ChatMessage::assistant(turn_text)));
            }
            finalize_idle(handle);
            return;
        }
        if turn_idx == MAX_AGENT_TURNS - 1 {
            // The budget ran out with calls still pending: record them as
            // unanswered so the transcript reflects reality, then fail.
            lock(handle).history.push(ChatItem::AssistantToolUse {
                text: turn_text,
                tool_calls: outcome.tool_calls,
            });
            finalize_failed(handle, max_turns_msg());
            return;
        }

        {
            let mut s = lock(handle);
            s.history.push(ChatItem::AssistantToolUse {
                text: turn_text.clone(),
                tool_calls: outcome.tool_calls.clone(),
            });
            s.status = RunStatus::ExecutingTools;
        }
        repaint();

        // ── Execute the turn's tool calls ────────────────────────────────
        let mut results: Vec<ToolResult> = Vec::new();
        let mut stopped = false;
        for call in outcome.tool_calls {
            if aborted(handle) {
                stopped = true;
                break;
            }
            let (card, content) = execute_call(env, handle, &call, &decision_rx);
            let mut s = lock(handle);
            s.entries.push(TranscriptEntry::Tool(card));
            drop(s);
            results.push(ToolResult {
                call_id: call.id,
                content,
            });
            repaint();
        }
        {
            let mut s = lock(handle);
            s.history.push(ChatItem::ToolResults { results });
        }
        if stopped {
            finalize_stopped(handle);
            return;
        }
    }
}

/// Secret scan over a finalized tool result (read_file / run_command only).
/// WARN-ONLY: the verdict lands on the card and as a note at the head of
/// the content — the result is never blocked, redacted, or parked on an
/// approval. Scans exactly what the model will see: content past
/// `cap_tool_result`/`cap_tail` is not scanned and not warned.
fn scan_tool_result(content: &str) -> Option<SecretCategory> {
    crate::agent::memory::scan_for_secrets(content)
}

/// The model-facing warn-only note. English by house convention for tool
/// results; the original content stays verbatim below.
fn with_secret_warning(content: &str, category: SecretCategory) -> String {
    format!(
        "Note: this result appears to contain {}. Do not repeat it verbatim in \
         your reply, and never store it via save_memory.\n\n{}",
        category.as_str(),
        content
    )
}

/// Execute one tool call: read-only tools run at once; write-class tools
/// produce a planned change and either auto-apply or park on the approval
/// channel; session-control tools route through the GUI bridge. Returns the
/// transcript card and the wire result content.
fn execute_call(
    env: &AgentEnv,
    handle: &AgentRunHandle,
    call: &ToolCall,
    decision_rx: &Receiver<ApprovalDecision>,
) -> (ToolCard, String) {
    let request = match parse_tool_call(call) {
        Ok(r) => r,
        Err(e) => {
            // Parsing itself failed → placeholder card still names the tool
            // so the transcript shows what went wrong.
            let card = ToolCard {
                name: call.name.clone(),
                scope: None,
                path: String::new(),
                status: ToolStatus::Error(e.clone()),
                diff: None,
                warning: None,
            };
            return (card, e);
        }
    };
    let card_base = |status: ToolStatus, diff: Option<DiffView>| ToolCard {
        name: request.name().to_string(),
        scope: request.scope(),
        path: request.target_label(),
        status,
        diff,
        warning: None,
    };

    // ── Knowledge tools touch neither filesystem nor session state; the
    // session-control tools route through the GUI bridge. ─────────────────
    match &request {
        ToolRequest::SaveMemory { .. } | ToolRequest::ForgetMemory { .. } => {
            return execute_memory_call(env, handle, call, &request, card_base, decision_rx);
        }
        ToolRequest::LoadSkill { .. } => {
            return execute_skill_file_call(env, handle, call, &request, card_base, decision_rx);
        }
        ToolRequest::ListSessions
        | ToolRequest::SwitchTab { .. }
        | ToolRequest::CloseTab { .. }
        | ToolRequest::RunCommand { .. }
        | ToolRequest::NewTab { .. }
        | ToolRequest::ConnectHost { .. }
        | ToolRequest::SplitPane { .. }
        | ToolRequest::ReconnectPane { .. }
        | ToolRequest::RunSkill { .. } => {
            return execute_session_call(env, handle, call, &request, card_base, decision_rx)
        }
        ToolRequest::ListDir { .. }
        | ToolRequest::ReadFile { .. }
        | ToolRequest::WriteFile { .. }
        | ToolRequest::EditFile { .. } => {}
    }

    let scope = request.scope().unwrap_or(env.default_scope);
    // From here on, cards carry the RESOLVED scope: an omitted scope acted
    // on the run's default host, and the transcript must say which one.
    let card_base = |status: ToolStatus, diff: Option<DiffView>| ToolCard {
        name: request.name().to_string(),
        scope: Some(scope),
        path: request.target_label(),
        status,
        diff,
        warning: None,
    };
    let store: &dyn FileStore = match scope {
        Scope::Local => env.local.as_ref(),
        Scope::Remote => match env.remote.as_ref() {
            Some(r) => r.as_ref(),
            None => {
                return (
                    card_base(ToolStatus::Error(NO_REMOTE_SESSION.to_string()), None),
                    NO_REMOTE_SESSION.to_string(),
                )
            }
        },
    };

    // ── Read-only tools run at once; write-class goes through the gate ──
    if request.is_write() {
        return execute_write(store, scope, handle, call, &request, card_base, decision_rx);
    }
    let result = match &request {
        ToolRequest::ListDir { path, .. } => match store.list(path) {
            Ok(entries) => {
                let content = format_listing(&entries, path);
                return (card_base(ToolStatus::Ok, None), content);
            }
            Err(e) => e,
        },
        ToolRequest::ReadFile { path, .. } => match store.read(path) {
            Ok(content) => {
                // Warn-only secret scan over the capped content — exactly
                // what the model will see; nothing is blocked or redacted.
                let capped = cap_tool_result(content);
                let warning = scan_tool_result(&capped);
                let content = match warning {
                    Some(c) => with_secret_warning(&capped, c),
                    None => capped,
                };
                return (
                    card_base(ToolStatus::Ok, None).with_warning(warning),
                    content,
                );
            }
            Err(e) => e,
        },
        ToolRequest::WriteFile { .. } | ToolRequest::EditFile { .. } => {
            unreachable!("write-class handled above")
        }
        _ => unreachable!("session tools handled above"),
    };
    (card_base(ToolStatus::Error(result.clone()), None), result)
}

/// Write-class execution: plan (verify) → auto-apply or approval gate.
/// `scope` is the RESOLVED scope of the call (explicit, or the run's
/// default) — cards and approvals must show what will actually happen.
#[allow(clippy::type_complexity)]
fn execute_write(
    store: &dyn FileStore,
    scope: Scope,
    handle: &AgentRunHandle,
    call: &ToolCall,
    request: &ToolRequest,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    decision_rx: &Receiver<ApprovalDecision>,
) -> (ToolCard, String) {
    let change = match prepare_change(store, request) {
        Ok(c) => c,
        Err(e) => return (card_base(ToolStatus::Error(e.clone()), None), e),
    };
    let diff = diff_lines(&change.before, &change.after);

    let auto_apply = handle.lock().map(|s| s.auto_apply).unwrap_or(false);
    if auto_apply {
        return apply_change(store, &change, card_base, Some(&diff));
    }

    let decision = park_for_approval(
        handle,
        decision_rx,
        PendingApproval::File {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            scope,
            path: change.path.clone(),
            before: change.before.clone(),
            after: change.after.clone(),
            diff: diff.clone(),
        },
    );

    match decision {
        Some(ApprovalDecision::Apply) => apply_change(store, &change, card_base, Some(&diff)),
        Some(ApprovalDecision::Reject) | None => {
            let why = if decision.is_none() {
                "Stopped by the user before approval."
            } else {
                "The user rejected this change."
            };
            let content = format!(
                "{why} Do not re-attempt the same edit; adjust the proposal or ask how to proceed."
            );
            (card_base(ToolStatus::Rejected, Some(diff)), content)
        }
    }
}

/// Park a pending approval on the shared state, block until the user answers
/// the modal (or hits Stop), then clear it and hand back the decision.
/// Shared by the file-write and the session-tool paths.
fn park_for_approval(
    handle: &AgentRunHandle,
    decision_rx: &Receiver<ApprovalDecision>,
    pending: PendingApproval,
) -> Option<ApprovalDecision> {
    {
        let mut s = lock(handle);
        s.pending = Some(pending);
        s.status = RunStatus::WaitingApproval;
    }
    repaint();

    let decision = wait_decision(decision_rx, handle);
    {
        let mut s = lock(handle);
        s.pending = None;
    }
    repaint();
    decision
}

/// The user query the current run started from: the LAST `ChatItem::Text`
/// with `ChatRole::User` in the run state's stored history, scanned
/// backwards. The idle guard keeps one run per run state, and the user
/// message is pushed into that history before turn 1, so the scan always
/// lands on THIS run's message — even after turn 1 added assistant text.
/// The stored history is never trimmed (only per-request copies are), so
/// this is O(session length) — fine: it runs once per approved load, never
/// on the send path.
fn last_user_query(handle: &AgentRunHandle) -> Option<String> {
    let s = lock(handle);
    s.history.iter().rev().find_map(|item| match item {
        ChatItem::Text(m) if m.role == ChatRole::User => Some(m.content.clone()),
        _ => None,
    })
}

/// File-skill loading: resolve the name against the run's scanned roster,
/// read the body through the matching store, park for the approval modal
/// showing the source path + body preview, and on Apply feed the full body
/// back as the tool result. Loading executes nothing — the instructions
/// then drive the other tools, each keeping its own approval gate. Unknown
/// /ambiguous names and failed reads resolve BEFORE the modal (self-
/// correctable errors, no park) so an approved load always shows real
/// content — the same philosophy as run_skill's expanded-command preview.
#[allow(clippy::type_complexity)]
fn execute_skill_file_call(
    env: &AgentEnv,
    handle: &AgentRunHandle,
    call: &ToolCall,
    request: &ToolRequest,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    decision_rx: &Receiver<ApprovalDecision>,
) -> (ToolCard, String) {
    let ToolRequest::LoadSkill { name } = request else {
        unreachable!("load_skill routing dispatches only LoadSkill")
    };

    // Backstop: the capability filter strips this tool when file skills
    // are disabled for the turn; this is the defensive second gate.
    if env.skill_files.is_empty() {
        let msg = "Error: file skills are disabled for this run.".to_string();
        return (card_base(ToolStatus::Error(msg.clone()), None), msg);
    }

    // Resolve pre-park: unknown/ambiguous names are self-correctable.
    let skill = match crate::agent::skill_files::resolve_skill_file(&env.skill_files, name) {
        Ok(s) => s.clone(),
        Err(e) => {
            let msg = format!("Error: {e}");
            return (card_base(ToolStatus::Error(msg.clone()), None), msg);
        }
    };

    // Read the body pre-park: the modal must show the real preview, and a
    // failed read is self-correctable (retry or pick another skill).
    let store: &dyn FileStore = match skill.scope {
        Scope::Local => env.local.as_ref(),
        Scope::Remote => match env.remote.as_ref() {
            Some(r) => r.as_ref(),
            None => {
                let msg = format!(
                    "Error: skill \"{}\" lives on the remote host ({}), but this run has \
                     no remote session.",
                    skill.name, skill.path
                );
                return (card_base(ToolStatus::Error(msg.clone()), None), msg);
            }
        },
    };
    let body = match store.read(&skill.path) {
        Ok(b) => cap_tool_result(b),
        Err(e) => {
            let msg = format!(
                "Error: cannot read skill \"{}\" ({}): {e}",
                skill.name, skill.path
            );
            return (card_base(ToolStatus::Error(msg.clone()), None), msg);
        }
    };

    let pending = PendingApproval::Command {
        call_id: call.id.clone(),
        name: request.name().to_string(),
        target_label: skill.path.clone(),
        command: crate::agent::skill_files::approval_preview(&body),
    };
    let decision = park_for_approval(handle, decision_rx, pending);
    // Success/reject cards are built inline (not via card_base) so they
    // carry the RESOLVED scope badge and the source path.
    let card = |status| ToolCard {
        name: request.name().to_string(),
        scope: Some(skill.scope),
        path: skill.path.clone(),
        status,
        diff: None,
        warning: None,
    };
    match decision {
        Some(ApprovalDecision::Apply) => {
            // Observability: count the approved load (process-wide store)
            // and attribute it — the user query this run started from plus
            // the memory ids injected into its prompt.
            if let Some(stats) = &env.skill_stats {
                let query = last_user_query(handle).unwrap_or_default();
                crate::agent::skill_stats::record_load(
                    stats,
                    &skill.name,
                    &skill.path,
                    &query,
                    &env.matched_memory_ids,
                );
            }
            // Feedback loop (Skill → Memory): nudge the model to write the
            // reusable outcome back. Only when memory is enabled this run —
            // otherwise save_memory is not among the advertised tools and
            // the guidance would be dead text.
            let guidance = if env.memory.is_some() {
                crate::agent::skill_files::memory_nudge(&skill.name)
            } else {
                String::new()
            };
            let content = format!(
                "Loaded skill \"{}\" from {} ({} layer). The text below is guidance only \
                 — nothing has been executed; work through it with the other tools, \
                 approving each step.{}\n\n{}",
                skill.name,
                skill.path,
                skill.source.as_str(),
                guidance,
                body
            );
            (card(ToolStatus::Ok), content)
        }
        Some(ApprovalDecision::Reject) => {
            let content = "The user rejected loading this skill. Do not re-attempt it; ask \
                           how to proceed."
                .to_string();
            (card(ToolStatus::Rejected), content)
        }
        None => {
            let content = "Stopped by the user before approval.".to_string();
            (card(ToolStatus::Rejected), content)
        }
    }
}

/// Queue one bridge request (test-injectable sender, else the static
/// channel).
fn dispatch_request(env: &AgentEnv, req: SessionRequest) -> Result<(), String> {
    match &env.session_tx {
        Some(f) => f(req),
        None => session::send_session_request(req),
    }
}

/// Send one bridge request and wait for the GUI's text reply, honoring
/// abort and a generous per-frame timeout.
fn send_and_await(
    env: &AgentEnv,
    req: SessionRequest,
    rx: tokio::sync::oneshot::Receiver<Result<String, String>>,
    abort: &AtomicBool,
) -> Result<String, String> {
    dispatch_request(env, req)?;
    session::await_reply(rx, abort, SESSION_REQUEST_TIMEOUT)
}

/// Session-control tools. `list_sessions` and `switch_tab` run at once
/// (a read and a pure view change); every other session tool parks on an
/// approval modal first. `run_command` NEVER honors `auto_apply` — hard
/// safety rule: the AI must not execute a terminal command without a human
/// confirmation, even with auto-apply enabled.
#[allow(clippy::type_complexity)]
fn execute_session_call(
    env: &AgentEnv,
    handle: &AgentRunHandle,
    call: &ToolCall,
    request: &ToolRequest,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    decision_rx: &Receiver<ApprovalDecision>,
) -> (ToolCard, String) {
    let abort = lock(handle).abort.clone();

    // ── Immediate tools: straight to the GUI ────────────────────────────
    if request.approval() == ApprovalNeed::None {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let req = match request {
            ToolRequest::ListSessions => SessionRequest::ListSessions {
                window: env.window,
                reply: tx,
            },
            ToolRequest::SwitchTab { tab_id } => SessionRequest::SwitchTab {
                window: env.window,
                tab: *tab_id,
                reply: tx,
            },
            _ => unreachable!("only immediate session tools reach here"),
        };
        return match send_and_await(env, req, rx, &abort) {
            Ok(text) => (card_base(ToolStatus::Ok, None), text),
            Err(e) => (card_base(ToolStatus::Error(e.clone()), None), e),
        };
    }

    // ── Approval-gated tools: describe the action, park for the modal ──
    // run_skill resolves its snippet and expands parameters BEFORE the
    // modal: an unknown/ambiguous name or a missing parameter is a
    // self-correctable error (no park, nothing shown to the user), while an
    // approved run must show the fully expanded command.
    let skill_expanded = match request {
        ToolRequest::RunSkill { name, params } => {
            match crate::config::resolve_snippet_command(&env.skills, name, params) {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("Error: {e}");
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
            }
        }
        _ => String::new(),
    };
    let pending = match request {
        ToolRequest::CloseTab { tab_id } => PendingApproval::Action {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            description: format!("Close tab {tab_id} and its sessions."),
        },
        ToolRequest::NewTab { cwd } => PendingApproval::Action {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            description: match cwd {
                Some(c) => format!("Open a new local terminal tab in {c}."),
                None => "Open a new local terminal tab.".to_string(),
            },
        },
        ToolRequest::ConnectHost { name } => PendingApproval::Action {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            description: format!("Open a tab connected to the configured host \"{name}\"."),
        },
        ToolRequest::ReconnectPane { session_id } => PendingApproval::Action {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            description: format!(
                "Reconnect {} with its saved host config.",
                match session_id {
                    Some(id) => format!("remote session {id}"),
                    None => "the focused pane's remote session".to_string(),
                }
            ),
        },
        ToolRequest::SplitPane { tab_id, direction } => PendingApproval::Action {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            description: format!(
                "Split {} {}.",
                match tab_id {
                    Some(t) => format!("tab {t}'s focused pane"),
                    None => "the active tab's focused pane".to_string(),
                },
                match direction {
                    Some(SplitArg::Vertical) => "vertically",
                    _ => "horizontally",
                },
            ),
        },
        ToolRequest::RunCommand {
            session_id: _,
            command,
        } => PendingApproval::Command {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            target_label: request.target_label(),
            command: command.clone(),
        },
        ToolRequest::RunSkill { .. } => PendingApproval::Command {
            call_id: call.id.clone(),
            name: request.name().to_string(),
            target_label: request.target_label(),
            command: skill_expanded.clone(),
        },
        _ => unreachable!("file tools never reach the session path"),
    };

    let decision = park_for_approval(handle, decision_rx, pending);
    match decision {
        Some(ApprovalDecision::Apply) => {}
        Some(ApprovalDecision::Reject) => {
            let content = "The user rejected this action. Do not re-attempt it; ask how to \
                           proceed."
                .to_string();
            return (card_base(ToolStatus::Rejected, None), content);
        }
        None => {
            let content = "Stopped by the user before approval.".to_string();
            return (card_base(ToolStatus::Rejected, None), content);
        }
    }

    // ── Approved: execute over the bridge ───────────────────────────────
    match request {
        ToolRequest::RunCommand {
            session_id,
            command,
        } => execute_run_command(env, card_base, *session_id, command.clone(), &abort),
        // A skill runs like run_command, targeting the focused session
        // (session_id None) with the command resolved at parse time.
        ToolRequest::RunSkill { .. } => {
            execute_run_command(env, card_base, None, skill_expanded, &abort)
        }
        other => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let req = match other {
                ToolRequest::CloseTab { tab_id } => SessionRequest::CloseTab {
                    window: env.window,
                    tab: *tab_id,
                    reply: tx,
                },
                ToolRequest::NewTab { cwd } => SessionRequest::NewTab {
                    window: env.window,
                    cwd: cwd.clone(),
                    reply: tx,
                },
                ToolRequest::ConnectHost { name } => SessionRequest::ConnectHost {
                    window: env.window,
                    name: name.clone(),
                    reply: tx,
                },
                ToolRequest::SplitPane { tab_id, direction } => SessionRequest::SplitPane {
                    window: env.window,
                    tab: *tab_id,
                    direction: *direction,
                    reply: tx,
                },
                ToolRequest::ReconnectPane { session_id } => SessionRequest::ReconnectPane {
                    window: env.window,
                    session: *session_id,
                    reply: tx,
                },
                _ => unreachable!("handled above"),
            };
            match send_and_await(env, req, rx, &abort) {
                Ok(text) => (card_base(ToolStatus::Applied, None), text),
                Err(e) => (card_base(ToolStatus::Error(e.clone()), None), e),
            }
        }
    }
}

/// Knowledge-memory tools (`save_memory` / `forget_memory`). Lock
/// discipline is the load-bearing rule here: validate (secret gate, cap,
/// id/substring resolution) under a SHORT store lock, release it, park on
/// the approval modal, and only re-lock to mutate. Holding the store lock
/// across the park would block the settings-page manager (and any save the
/// user makes from it) for as long as the modal stays open.
#[allow(clippy::type_complexity)]
fn execute_memory_call(
    env: &AgentEnv,
    handle: &AgentRunHandle,
    call: &ToolCall,
    request: &ToolRequest,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    decision_rx: &Receiver<ApprovalDecision>,
) -> (ToolCard, String) {
    let some_store = match &env.memory {
        Some(m) => m.clone(),
        None => {
            let msg = "Error: knowledge memory is disabled for this run. Ask the user to \
                       enable it in Settings → AI."
                .to_string();
            return (card_base(ToolStatus::Error(msg.clone()), None), msg);
        }
    };

    match request {
        ToolRequest::SaveMemory { text, scope, value } => {
            // Scope resolution needs no store lock — it binds against the
            // run's environment (an explicit value wins over the current
            // session's host/cwd).
            let resolved = match (scope.as_deref(), value.as_deref()) {
                (None | Some("global"), _) => MemoryScope::Global,
                (Some("host"), Some(v)) => MemoryScope::host(v),
                (Some("host"), None) => match &env.host {
                    Some(h) => MemoryScope::host(h),
                    None => {
                        let msg = "Error: scope \"host\" binds to the current session, but this \
                                   run has no remote host. Pass an explicit `value` or use the \
                                   default global scope."
                            .to_string();
                        return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                    }
                },
                (Some("dir"), Some(v)) => MemoryScope::dir(v),
                (Some("dir"), None) => match &env.cwd {
                    Some(c) => MemoryScope::dir(c),
                    None => {
                        let msg = "Error: scope \"dir\" binds to the current session's working \
                                   directory, which is unknown for this run. Pass an explicit \
                                   `value` or use the default global scope."
                            .to_string();
                        return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                    }
                },
                _ => unreachable!("parse_tool_call rejects unknown scope words"),
            };

            // Short lock: cap + validate + gate. The user never confirms a
            // save the store would refuse anyway — a full memory or a
            // credential-shaped text errors out BEFORE any modal.
            let normalized = match with_store(&some_store, |store| {
                if store.entry_count() >= MAX_ENTRIES {
                    return Err(AddError::Full);
                }
                store.validate_add(text)
            }) {
                Ok(n) => n,
                Err(AddError::Secret(category)) => {
                    let msg = format!(
                        "Refused: this looks like {}. Portal never stores credentials in \
                         memory — describe the secret's role instead of its value.",
                        category.as_str()
                    );
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
                Err(AddError::Empty) => {
                    let msg = "Error: the entry text is empty after normalization.".to_string();
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
                Err(AddError::TooLong) => {
                    let msg = format!(
                        "Error: the entry must be at most {} characters; summarize it.",
                        MAX_ENTRY_CHARS
                    );
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
                Err(AddError::Full) => {
                    let msg = format!(
                        "Error: memory is full ({MAX_ENTRIES}/{MAX_ENTRIES}). Suggest which \
                         entries the user can remove."
                    );
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
            };

            let pending = PendingApproval::Action {
                call_id: call.id.clone(),
                name: request.name().to_string(),
                description: format!(
                    "Save this to long-term memory?\n\n\"{normalized}\"\n\nScope: {}",
                    resolved.label()
                ),
            };
            let decision = park_for_approval(handle, decision_rx, pending);
            match decision {
                Some(ApprovalDecision::Apply) => {
                    // Re-lock to mutate. The cap is re-checked here: entries
                    // may have grown (e.g. a manual save) while the modal
                    // sat open.
                    match with_store(&some_store, |store| {
                        store.commit_add(normalized.clone(), resolved.clone(), unix_now())
                    }) {
                        Ok(id) => {
                            let count = with_store(&some_store, |s| s.entry_count());
                            let msg = format!(
                                "Saved as id {id} ({count}/{MAX_ENTRIES}). Injected into \
                                 future prompts matching its scope."
                            );
                            (card_base(ToolStatus::Applied, None), msg)
                        }
                        Err(AddError::Full) => {
                            let msg = format!(
                                "Error: memory is full ({MAX_ENTRIES}/{MAX_ENTRIES}). Suggest \
                                 which entries the user can remove."
                            );
                            (card_base(ToolStatus::Error(msg.clone()), None), msg)
                        }
                        Err(_) => unreachable!("text was validated; only Full can fail"),
                    }
                }
                Some(ApprovalDecision::Reject) => {
                    let msg = "The user rejected this save. Do not re-attempt it; ask what \
                               they would like remembered instead."
                        .to_string();
                    (card_base(ToolStatus::Rejected, None), msg)
                }
                None => (
                    card_base(ToolStatus::Rejected, None),
                    "Stopped by the user before approval.".to_string(),
                ),
            }
        }
        ToolRequest::ForgetMemory { id, text } => {
            // Short lock: resolve the selector. A miss or an ambiguous
            // substring errors WITHOUT parking a modal for nothing.
            let resolved_id = match with_store(&some_store, |store| {
                store.resolve_forget(*id, text.as_deref())
            }) {
                Ok(found) => found,
                Err(candidates) if candidates.is_empty() => {
                    let msg = format!(
                        "Error: no memory entry matches {}. Check the ids listed in the \
                         Memory block of the system prompt.",
                        forget_selector(id, text)
                    );
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
                Err(candidates) => {
                    let mut msg = format!(
                        "Error: {} entries match {} — call forget_memory again with the \
                         exact id of the one to remove:\n",
                        candidates.len(),
                        forget_selector(id, text)
                    );
                    let shown: Vec<KnowledgeEntry> = with_store(&some_store, |store| {
                        store
                            .entries()
                            .iter()
                            .filter(|e| candidates.contains(&e.id))
                            .take(10)
                            .cloned()
                            .collect()
                    });
                    for e in shown {
                        let truncated: String = e.text.chars().take(60).collect();
                        msg.push_str(&format!("- id {}: {truncated}\n", e.id));
                    }
                    return (card_base(ToolStatus::Error(msg.clone()), None), msg);
                }
            };

            let pending = PendingApproval::Action {
                call_id: call.id.clone(),
                name: request.name().to_string(),
                description: with_store(&some_store, |store| {
                    match store.entries().iter().find(|e| e.id == resolved_id) {
                        Some(e) => {
                            let truncated: String = e.text.chars().take(120).collect();
                            format!(
                                "Remove this saved knowledge entry?\n\n[id {}] {truncated}",
                                e.id
                            )
                        }
                        None => format!("Remove memory entry {resolved_id}?"),
                    }
                }),
            };
            let decision = park_for_approval(handle, decision_rx, pending);
            match decision {
                Some(ApprovalDecision::Apply) => {
                    let removed = with_store(&some_store, |store| store.remove(resolved_id));
                    let msg = if removed {
                        format!("Removed entry {resolved_id}.")
                    } else {
                        format!("Entry {resolved_id} was already gone; nothing to remove.")
                    };
                    (card_base(ToolStatus::Applied, None), msg)
                }
                Some(ApprovalDecision::Reject) => {
                    let msg = "The user rejected this removal. Do not re-attempt it.".to_string();
                    (card_base(ToolStatus::Rejected, None), msg)
                }
                None => (
                    card_base(ToolStatus::Rejected, None),
                    "Stopped by the user before approval.".to_string(),
                ),
            }
        }
        _ => unreachable!("execute_memory_call only sees memory tools"),
    }
}

/// Human text for a forget selector, used in error messages.
fn forget_selector(id: &Option<u64>, text: &Option<String>) -> String {
    match (id, text) {
        (Some(i), _) => format!("id {i}"),
        (None, Some(t)) => format!("text {t:?}"),
        (None, None) => "(no selector)".to_string(),
    }
}

/// The command was approved: ask the GUI to arm it in the target session,
/// then poll the armed capture (100 ms) until it completes, the timeout
/// hits, or the user stops. The runner builds the tool result itself —
/// no separate watcher thread.
#[allow(clippy::type_complexity)]
fn execute_run_command(
    env: &AgentEnv,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    session_id: Option<u64>,
    command: String,
    abort: &AtomicBool,
) -> (ToolCard, String) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let req = SessionRequest::RunCommand {
        window: env.window,
        session: session_id,
        command: command.clone(),
        reply: tx,
    };
    if let Err(e) = dispatch_request(env, req) {
        return (card_base(ToolStatus::Error(e.clone()), None), e);
    }
    // The bridge replies as soon as it has ARMED the command — i.e. after the
    // command was already typed into the target terminal. Aborting this wait
    // would leave the tap attached with nobody to detach it, so it is not
    // honored here (the wait is a fraction of a frame in practice, bounded by
    // the timeout); Stop takes effect in the output loop below, which always
    // detaches before returning.
    let never_abort = AtomicBool::new(false);
    let armed: ArmedCommand = match session::await_reply(rx, &never_abort, SESSION_REQUEST_TIMEOUT)
    {
        Ok(a) => a,
        Err(e) => return (card_base(ToolStatus::Error(e.clone()), None), e),
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(RUN_COMMAND_TIMEOUT);
    let mut timed_out = false;
    let mut stopped = false;
    loop {
        let done = armed.capture.lock().map(|c| c.done).unwrap_or(false);
        if done {
            break;
        }
        if abort.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // Detach the tap — but only if no newer Run already replaced this
    // capture (Arc::ptr_eq guard, same choreography as the Run-confirm
    // watcher).
    if let Ok(mut slot) = armed.slot.lock() {
        if slot
            .as_ref()
            .is_some_and(|c| std::sync::Arc::ptr_eq(c, &armed.capture))
        {
            *slot = None;
        }
    }
    let (output, exit_code) = match armed.capture.lock() {
        Ok(mut c) => (c.take_output(), c.exit_code),
        Err(_) => (String::new(), None),
    };
    let content = crate::terminal::ai_capture::run_command_result(
        &command,
        &output,
        exit_code,
        timed_out,
        stopped,
        &armed.session_label,
    );
    // Warn-only secret scan on the finalized content — partial output can
    // hold a secret too, so the Rejected card is flagged as well.
    let warning = scan_tool_result(&content);
    let content = match warning {
        Some(c) => with_secret_warning(&content, c),
        None => content,
    };
    if stopped {
        (
            card_base(ToolStatus::Rejected, None).with_warning(warning),
            content,
        )
    } else {
        (
            card_base(ToolStatus::Ok, None).with_warning(warning),
            content,
        )
    }
}

/// Same window as the chat run-feedback: a completed marker must arrive
/// within this bound or the (partial) output is fed back anyway.
const RUN_COMMAND_TIMEOUT: u64 = crate::terminal::ai_capture::RUN_COMMAND_TIMEOUT_SECS;

/// Apply a planned change with a drift guard: re-read the file and require
/// the content to still be exactly what was planned against.
fn apply_change(
    store: &dyn FileStore,
    change: &PlannedChange,
    card_base: impl Fn(ToolStatus, Option<DiffView>) -> ToolCard,
    diff: Option<&DiffView>,
) -> (ToolCard, String) {
    let drifted = match store.read(&change.path) {
        Ok(current) => current != change.before,
        Err(_) => !change.before.is_empty(),
    };
    if drifted {
        let msg = format!(
            "The file changed on disk since this change was planned; not applied. Re-read {} \
             and retry.",
            change.path
        );
        return (
            card_base(ToolStatus::Error(msg.clone()), diff.cloned()),
            msg,
        );
    }
    match store.write(&change.path, &change.after) {
        Ok(()) => {
            let msg = format!("OK: wrote {} to {}", change.after.len(), change.path);
            (card_base(ToolStatus::Applied, diff.cloned()), msg)
        }
        Err(e) => (card_base(ToolStatus::Error(e.clone()), diff.cloned()), e),
    }
}

/// Block on the approval channel, aborting promptly (treated as Reject) when
/// the user hits Stop while the modal is up.
fn wait_decision(
    decision_rx: &Receiver<ApprovalDecision>,
    handle: &AgentRunHandle,
) -> Option<ApprovalDecision> {
    loop {
        match decision_rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(d) => return Some(d),
            Err(RecvTimeoutError::Timeout) => {
                if aborted(handle) {
                    return None;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn aborted(handle: &AgentRunHandle) -> bool {
    handle
        .lock()
        .map(|s| s.abort.load(Ordering::Relaxed))
        .unwrap_or(false)
}

fn lock(handle: &AgentRunHandle) -> std::sync::MutexGuard<'_, super::types::AgentRunState> {
    handle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn repaint() {
    crate::repaint::notify_repaint();
}

fn max_turns_msg() -> String {
    format!(
        "Reached the {MAX_AGENT_TURNS}-turn limit for one request. Ask a follow-up to continue."
    )
}

fn finalize_idle(handle: &AgentRunHandle) {
    let mut s = lock(handle);
    s.status = RunStatus::Idle;
    s.decisions = None;
    repaint();
}

fn finalize_stopped(handle: &AgentRunHandle) {
    let mut s = lock(handle);
    s.entries.push(TranscriptEntry::Assistant {
        text: "Stopped by user.".to_string(),
    });
    s.status = RunStatus::Idle;
    s.decisions = None;
    // Mark the stop as user-caused: the completion scan routes on the
    // Idle edge, and a run the user ended themselves is not news.
    s.stopped_by_user = true;
    repaint();
}

fn finalize_failed(handle: &AgentRunHandle, err: String) {
    let mut s = lock(handle);
    s.status = RunStatus::Failed(err.clone());
    s.error = Some(err);
    s.decisions = None;
    repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::LocalStore;
    use crate::agent::tools::tool_specs;
    use crate::agent::types::AgentRunState;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Scripted provider for deterministic loop tests (no network).
    struct Scripted {
        turns: Vec<TurnOutcome>,
    }

    impl TurnProvider for Scripted {
        fn turn(
            &mut self,
            _items: &[ChatItem],
            _tools: &[ToolSpec],
            on_text: &mut dyn FnMut(&str),
        ) -> Result<TurnOutcome, String> {
            match self.turns.is_empty() {
                true => Ok(TurnOutcome::default()),
                false => {
                    let t = self.turns.remove(0);
                    if !t.text.is_empty() {
                        on_text(&t.text);
                    }
                    Ok(t)
                }
            }
        }
    }

    fn outcome(text: &str, calls: Vec<ToolCall>) -> TurnOutcome {
        TurnOutcome {
            text: text.to_string(),
            tool_calls: calls,
        }
    }

    fn call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments_json: args.to_string(),
        }
    }

    fn env() -> AgentEnv {
        AgentEnv {
            local: Box::new(LocalStore),
            remote: None,
            default_scope: Scope::Local,
            system_prompt: "sys".to_string(),
            system_prompt_tail: String::new(),
            tools: tool_specs(),
            window: crate::ui_port::WindowToken(0xC01),
            session_tx: None,
            host: Some("deploy@prod-01".to_string()),
            cwd: Some("/srv/app".to_string()),
            memory: Some(Arc::new(Mutex::new(
                crate::agent::memory::MemoryStore::empty(std::path::Path::new("/tmp/nonexistent")),
            ))),
            skills: Vec::new(),
            file_skills: None,
            skill_files: Vec::new(),
            skill_stats: None,
            matched_memory_ids: Vec::new(),
        }
    }

    fn temp_dir(tag: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("portal_agent_run_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().to_string()
    }

    /// Wait until a pending approval appears (or deadline), returning the state snapshot.
    fn wait_for_pending(handle: &AgentRunHandle) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let has = handle.lock().unwrap().pending.is_some();
            if has || Instant::now() > deadline {
                return has;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn send_decision(handle: &AgentRunHandle, d: ApprovalDecision) {
        let tx = handle
            .lock()
            .unwrap()
            .decisions
            .clone()
            .expect("decisions sender");
        tx.send(d).unwrap();
    }

    #[test]
    fn pure_text_turn_ends_the_run() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![outcome("Hello, I can edit files.", vec![])],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "hi".to_string());

        let s = handle.lock().unwrap();
        assert_eq!(s.entries.len(), 2); // user + assistant
        assert!(matches!(&s.entries[0], TranscriptEntry::User { .. }));
        assert!(matches!(&s.entries[1], TranscriptEntry::Assistant { .. }));
        assert_eq!(s.status, RunStatus::Idle);
        // Wire history: user + assistant text item.
        assert_eq!(s.history.len(), 2);
        assert!(matches!(s.history[1], ChatItem::Text(_)));
    }

    #[test]
    fn read_tool_feeds_content_back_and_finishes() {
        let dir = temp_dir("read");
        let path = format!("{dir}/note.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Reading.",
                    vec![call(
                        "c1",
                        "read_file",
                        serde_json::json!({"scope":"local","path":path}),
                    )],
                ),
                outcome("The file has two lines.", vec![]),
            ],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "what's in the file?".into());

        let s = handle.lock().unwrap();
        // entries: user, assistant("Reading."), tool card, assistant(final)
        assert_eq!(s.entries.len(), 4);
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        assert_eq!(card.name, "read_file");
        assert_eq!(card.path, path);
        // History: user, assistant_tool_use, tool_results, assistant(final)
        assert_eq!(s.history.len(), 4);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert_eq!(results.len(), 1);
                assert!(results[0].content.contains("alpha"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
        assert_eq!(s.status, RunStatus::Idle);
    }

    #[test]
    fn read_file_warns_when_content_holds_a_secret() {
        let dir = temp_dir("warn_pem");
        let path = format!("{dir}/id_rsa.txt");
        std::fs::write(&path, "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Reading.",
                    vec![call(
                        "c1",
                        "read_file",
                        serde_json::json!({"scope":"local","path":path}),
                    )],
                ),
                outcome("Got it.", vec![]),
            ],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "read the key file".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        // WARN-ONLY: the card is flagged, the run is not blocked.
        assert_eq!(card.warning, Some(SecretCategory::PrivateKey));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                let content = &results[0].content;
                assert!(
                    content.starts_with("Note: this result appears to contain a private key"),
                    "{content}"
                );
                assert!(
                    content.contains("-----BEGIN RSA PRIVATE KEY-----"),
                    "warn-only — the content itself is NOT redacted"
                );
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn read_file_clean_content_carries_no_warning() {
        let dir = temp_dir("warn_clean");
        let path = format!("{dir}/note.txt");
        std::fs::write(&path, "plain prose, nothing secret\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Reading.",
                    vec![call(
                        "c1",
                        "read_file",
                        serde_json::json!({"scope":"local","path":path}),
                    )],
                ),
                outcome("Fine.", vec![]),
            ],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "read the note".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.warning, None);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(
                    !results[0].content.contains("Note:"),
                    "clean content must not gain a warning note"
                );
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn edit_requires_approval_then_applies_on_decision() {
        let dir = temp_dir("apply");
        let path = format!("{dir}/conf.txt");
        std::fs::write(&path, "port=1\nhost=x\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Editing.",
                    vec![call(
                        "c1",
                        "edit_file",
                        serde_json::json!({"scope":"local","path":path,"old_string":"port=1","new_string":"port=2"}),
                    )],
                ),
                outcome("Done, port updated.", vec![]),
            ],
        };
        let env = Arc::new(env());
        let runner_handle = Arc::clone(&handle);
        let runner_env = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &runner_env, &runner_handle, "bump the port".into())
        });

        assert!(wait_for_pending(&handle), "approval modal must appear");
        {
            let s = handle.lock().unwrap();
            let PendingApproval::File {
                path: p,
                before,
                after,
                diff,
                ..
            } = s.pending.as_ref().unwrap()
            else {
                panic!("expected a file approval, got {:?}", s.pending);
            };
            assert_eq!(p.as_str(), path);
            assert_eq!(before, "port=1\nhost=x\n");
            assert_eq!(after, "port=2\nhost=x\n");
            assert_eq!(diff.added, 1);
            assert_eq!(diff.removed, 1);
            assert_eq!(s.status, RunStatus::WaitingApproval);
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "port=2\nhost=x\n");
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Applied);
        assert!(card.diff.is_some());
        // Final history keeps the rejection-free chain: …, tool_results(OK), assistant.
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.starts_with("OK: wrote"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
        assert_eq!(s.status, RunStatus::Idle);
    }

    #[test]
    fn rejected_edit_reports_rejection_to_the_model() {
        let dir = temp_dir("reject");
        let path = format!("{dir}/conf.txt");
        std::fs::write(&path, "a=1\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Editing.",
                    vec![call(
                        "c1",
                        "edit_file",
                        serde_json::json!({"scope":"local","path":path,"old_string":"a=1","new_string":"a=2"}),
                    )],
                ),
                outcome("Understood, nothing changed.", vec![]),
            ],
        };
        let env = Arc::new(env());
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "edit it".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Reject);
        runner.join().unwrap();

        // File untouched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a=1\n");
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("rejected"));
                assert!(results[0].content.contains("Do not re-attempt"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn drift_between_planning_and_apply_is_caught() {
        let dir = temp_dir("drift");
        let path = format!("{dir}/conf.txt");
        std::fs::write(&path, "a=1\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let provider = Scripted {
            turns: vec![outcome(
                "Editing.",
                vec![call(
                    "c1",
                    "edit_file",
                    serde_json::json!({"scope":"local","path":path,"old_string":"a=1","new_string":"a=2"}),
                )],
            )],
        };
        let env = Arc::new(env());
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "edit".into())
        });

        assert!(wait_for_pending(&handle));
        // The user edits the file themselves while the modal is open.
        std::fs::write(&path, "a=1\nuser_touched=9\n").unwrap();
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        // The user's manual edit survives; the AI change was NOT applied.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "a=1\nuser_touched=9\n"
        );
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(matches!(card.status, ToolStatus::Error(_)));
    }

    #[test]
    fn abort_while_awaiting_approval_stops_the_run() {
        let dir = temp_dir("abort");
        let path = format!("{dir}/conf.txt");
        std::fs::write(&path, "a=1\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let provider = Scripted {
            turns: vec![outcome(
                "Editing.",
                vec![call(
                    "c1",
                    "edit_file",
                    serde_json::json!({"scope":"local","path":path,"old_string":"a=1","new_string":"a=2"}),
                )],
            )],
        };
        let env = Arc::new(env());
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "edit".into())
        });

        assert!(wait_for_pending(&handle));
        handle.lock().unwrap().abort.store(true, Ordering::Relaxed);
        runner.join().unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a=1\n");
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
        // Final "Stopped by user." note appended.
        assert!(matches!(
            &s.entries.last().unwrap(),
            TranscriptEntry::Assistant { .. }
        ));
        assert_eq!(s.status, RunStatus::Idle);
        // The stop is user-caused — the completion scan must suppress it.
        assert!(s.stopped_by_user);
    }

    /// A provider that raises the run's abort flag mid-request and then
    /// fails like a closed connection — what the stream layer produces when
    /// the user presses Stop during a model request.
    struct AbortedMidRequest {
        handle: AgentRunHandle,
    }

    impl TurnProvider for AbortedMidRequest {
        fn turn(
            &mut self,
            _items: &[ChatItem],
            _tools: &[ToolSpec],
            on_text: &mut dyn FnMut(&str),
        ) -> Result<TurnOutcome, String> {
            on_text("partial reply");
            self.handle
                .lock()
                .unwrap()
                .abort
                .store(true, Ordering::Relaxed);
            Err("aborted by user".to_string())
        }
    }

    #[test]
    fn stop_pressed_mid_request_finalizes_stopped_not_failed() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = Arc::new(env());
        let mut provider = AbortedMidRequest {
            handle: Arc::clone(&handle),
        };
        run_agent_loop(&mut provider, &env, &handle, "hello".into());

        let s = handle.lock().unwrap();
        // The transport error must not surface: the stop wins.
        assert_eq!(s.status, RunStatus::Idle);
        assert!(s.error.is_none());
        assert!(s.streaming_text.is_none());
        assert!(s.stopped_by_user);
        assert!(matches!(
            s.entries.last().unwrap(),
            TranscriptEntry::Assistant { .. } // the "Stopped by user." note
        ));
    }

    #[test]
    fn auto_apply_skips_the_modal() {
        let dir = temp_dir("auto");
        let path = format!("{dir}/conf.txt");
        std::fs::write(&path, "a=1\n").unwrap();

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        handle.lock().unwrap().auto_apply = true;
        let mut provider = Scripted {
            turns: vec![outcome(
                "Editing.",
                vec![call(
                    "c1",
                    "edit_file",
                    serde_json::json!({"scope":"local","path":path,"old_string":"a=1","new_string":"a=2"}),
                )],
            )],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "edit".into());

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a=2\n");
        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "no modal in auto-apply mode");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Applied);
    }

    #[test]
    fn parse_failure_feeds_error_back_without_touching_disk() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Hmm.",
                    vec![call("c1", "rm_rf", serde_json::json!({"path":"/"}))],
                ),
                outcome("Sorry, I only have file tools.", vec![]),
            ],
        };
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "delete everything".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(matches!(card.status, ToolStatus::Error(_)));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("unknown tool"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
        assert_eq!(s.status, RunStatus::Idle);
        // A run that ended on its own is not a user stop, and the run clock
        // (used by the completion notification) must be set.
        assert!(!s.stopped_by_user);
        assert!(s.started_at.is_some());
    }

    #[test]
    fn remote_scope_without_session_errors_cleanly() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Checking remote.",
                    vec![call(
                        "c1",
                        "read_file",
                        serde_json::json!({"scope":"remote","path":"/etc/hosts"}),
                    )],
                ),
                outcome("No remote connection.", vec![]),
            ],
        };
        let env = env(); // remote: None
        run_agent_loop(&mut provider, &env, &handle, "read remote".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.scope, Some(Scope::Remote));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                // No remote store at all now means "the focused pane is a
                // local session" — the error must say so and never offer the
                // local machine as a fallback for a remote-targeted call.
                assert!(results[0].content.contains("no remote host"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    /// A write whose scope was OMITTED resolves against the run's default
    /// scope — an SSH-focused pane's default is Remote, so the write must
    /// land on the remote store (and the card must show the RESOLVED scope).
    #[test]
    fn omitted_scope_resolves_to_the_env_default() {
        use crate::sftp::SftpCommand;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<SftpCommand>();
        let served = Arc::new(Mutex::new(Vec::<String>::new()));
        let served_clone = Arc::clone(&served);
        std::thread::spawn(move || {
            // Minimal sync-command responder standing in for the pane's
            // SFTP dispatcher.
            while let Some(cmd) = cmd_rx.blocking_recv() {
                match cmd {
                    SftpCommand::WriteFileSync { path, done, .. } => {
                        served_clone.lock().unwrap().push(path);
                        let _ = done.send(Ok(()));
                    }
                    SftpCommand::ReadFileSync { done, .. } => {
                        let _ = done.send(Ok(Vec::new()));
                    }
                    _ => {}
                }
            }
        });
        let remote = crate::agent::store::RemoteStore::new(Arc::new(move || {
            crate::agent::store::RemoteEndpointPoll::Ready(cmd_tx.clone())
        }));

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Writing remotely.",
                    vec![call(
                        "c1",
                        "write_file",
                        serde_json::json!({"path":"/srv/app/x.txt","content":"hi"}),
                    )],
                ),
                outcome("Done.", vec![]),
            ],
        };
        // auto_apply ON so the write executes without a parked approval.
        handle.lock().unwrap().auto_apply = true;
        let mut env = env();
        env.default_scope = Scope::Remote;
        env.remote = Some(Box::new(remote));
        run_agent_loop(&mut provider, &env, &handle, "write it".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        // The card shows the RESOLVED scope, not "omitted".
        assert_eq!(card.scope, Some(Scope::Remote));
        assert_eq!(card.status, ToolStatus::Applied);
        assert_eq!(
            served.lock().unwrap().as_slice(),
            ["/srv/app/x.txt"],
            "the write must land on the REMOTE store"
        );
    }

    /// The safety property behind the pane-host default: when the default
    /// scope is Remote but no SFTP channel is connected, an omitted-scope
    /// write FAILS — it must never fall back to writing the local machine.
    #[test]
    fn omitted_remote_default_never_writes_locally() {
        let dir = temp_dir("omitted_remote_default");
        let path = format!("{dir}/must_not_exist.txt");

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Trying.",
                    vec![call(
                        "c1",
                        "write_file",
                        serde_json::json!({"path": path, "content":"hi"}),
                    )],
                ),
                outcome("Done.", vec![]),
            ],
        };
        let mut env = env(); // remote: None
        env.default_scope = Scope::Remote;
        // auto_apply ON so a regression that flips the default to Local
        // fails on the file's existence (the point of the test) instead of
        // parking on the approval modal forever.
        handle.lock().unwrap().auto_apply = true;
        run_agent_loop(&mut provider, &env, &handle, "write it".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(
            matches!(&card.status, ToolStatus::Error(e) if e.contains("no remote host")),
            "card status: {:?}",
            card.status
        );
        assert!(
            !std::path::Path::new(&path).exists(),
            "a remote-default write with no channel must NOT land locally"
        );
    }

    #[test]
    fn turn_budget_stops_runaway_loops() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        // A provider that always wants another read — must hit the limit.
        let mut provider = Scripted { turns: Vec::new() };
        // Fill with MAX_AGENT_TURNS tool-wanting turns (loop stops at the last).
        provider.turns = (0..MAX_AGENT_TURNS)
            .map(|i| {
                outcome(
                    "Again.",
                    vec![call(
                        &format!("c{i}"),
                        "read_file",
                        serde_json::json!({"scope":"local","path":"/etc/hosts"}),
                    )],
                )
            })
            .collect();
        let env = env();
        run_agent_loop(&mut provider, &env, &handle, "loop forever".into());

        let s = handle.lock().unwrap();
        assert!(matches!(s.status, RunStatus::Failed(_)));
        assert!(s
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("turn limit"));
    }

    #[test]
    fn transport_error_surfaces_in_state() {
        struct Broken;
        impl TurnProvider for Broken {
            fn turn(
                &mut self,
                _: &[ChatItem],
                _: &[ToolSpec],
                _: &mut dyn FnMut(&str),
            ) -> Result<TurnOutcome, String> {
                Err("HTTP 404: model not found".to_string())
            }
        }
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env();
        let mut p = Broken;
        run_agent_loop(&mut p, &env, &handle, "hi".into());
        let s = handle.lock().unwrap();
        assert!(matches!(&s.status, RunStatus::Failed(e) if e.contains("HTTP 404")));
        assert_eq!(s.error.as_deref(), Some("HTTP 404: model not found"));
    }

    /// Chat-mode env: no tools advertised. The provider records what it was
    /// handed so the test can assert the contract.
    #[test]
    fn chat_mode_advertises_no_tools() {
        struct RecordTools(Vec<usize>);
        impl TurnProvider for RecordTools {
            fn turn(
                &mut self,
                _: &[ChatItem],
                tools: &[ToolSpec],
                _: &mut dyn FnMut(&str),
            ) -> Result<TurnOutcome, String> {
                self.0.push(tools.len());
                Ok(TurnOutcome::default())
            }
        }
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = AgentEnv {
            local: Box::new(LocalStore),
            remote: None,
            default_scope: Scope::Local,
            system_prompt: "sys".to_string(),
            system_prompt_tail: String::new(),
            tools: Vec::new(), // chat mode
            window: crate::ui_port::WindowToken(0xC02),
            session_tx: None,
            host: None,
            cwd: None,
            memory: None,
            skills: Vec::new(),
            file_skills: None,
            skill_files: Vec::new(),
            skill_stats: None,
            matched_memory_ids: Vec::new(),
        };
        let mut p = RecordTools(Vec::new());
        run_agent_loop(&mut p, &env, &handle, "hi".into());
        assert_eq!(p.0, vec![0], "chat mode must advertise an empty tool list");
        let s = handle.lock().unwrap();
        assert_eq!(s.status, RunStatus::Idle);
    }

    #[test]
    fn second_run_while_busy_is_rejected_by_idle_guard() {
        struct NeverCalled;
        impl TurnProvider for NeverCalled {
            fn turn(
                &mut self,
                _: &[ChatItem],
                _: &[ToolSpec],
                _: &mut dyn FnMut(&str),
            ) -> Result<TurnOutcome, String> {
                panic!("the guarded run must not reach the provider");
            }
        }
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        // Pretend a run is already in flight.
        handle.lock().unwrap().status = RunStatus::Streaming;
        let env = env();
        let mut p = NeverCalled;
        run_agent_loop(&mut p, &env, &handle, "double fire".into());
        let s = handle.lock().unwrap();
        // Still the original run: no user entry appended, no decision channel.
        assert_eq!(s.entries.len(), 0);
        assert!(s.decisions.is_none());
        assert!(s
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("already running"));
    }

    // ── Session-control tools ────────────────────────────────────────────

    use crate::terminal::ai_capture::{AiCapture, AiCaptureSlot};

    /// Build an env whose session bridge is an in-test fake: every request
    /// is answered by `answer` synchronously on the runner thread. Keeps the
    /// process-global channel untouched (no cross-test stealing).
    fn env_with_answer<A>(answer: A) -> AgentEnv
    where
        A: Fn(SessionRequest) + Send + Sync + 'static,
    {
        let mut env = env();
        env.session_tx = Some(Arc::new(move |req: SessionRequest| {
            answer(req);
            Ok(())
        }));
        env
    }

    /// A capture already carrying a completed run (`output`, exit `code`).
    fn completed_capture(output: &[u8], code: i64) -> (Arc<Mutex<AiCapture>>, AiCaptureSlot) {
        let mut cap = AiCapture::new();
        let mut stream = b"__PORTAL_AI_BEGIN__\n".to_vec();
        stream.extend_from_slice(output);
        stream.extend_from_slice(format!("\n__PORTAL_AI_DONE__:{code}\n").as_bytes());
        cap.feed(&stream);
        assert!(cap.done, "test capture must be complete");
        let cap = Arc::new(Mutex::new(cap));
        (cap, Arc::new(Mutex::new(None)))
    }

    #[test]
    fn switch_tab_runs_immediately_without_approval() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env_with_answer(|req| match req {
            SessionRequest::SwitchTab { tab, reply, .. } => {
                let _ = reply.send(Ok(format!("switched to tab {tab} (T42)")));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Switching.",
                    vec![call("c1", "switch_tab", serde_json::json!({"tab_id": 42}))],
                ),
                outcome("There you are.", vec![]),
            ],
        };
        run_agent_loop(&mut provider, &env, &handle, "show me tab 42".into());

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "switch_tab must never park a modal");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        assert_eq!(card.path, "tab 42");
        assert_eq!(card.scope, None);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("switched to tab 42"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn stale_tab_id_surfaces_a_recoverable_error() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env_with_answer(|req| match req {
            SessionRequest::SwitchTab { reply, .. } => {
                let _ = reply.send(Err("unknown tab 99 in this window; open tabs are: 1, 2. \
                     Request a fresh session list if this looks stale"
                    .to_string()));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let mut provider = Scripted {
            turns: vec![
                outcome(
                    "Hmm.",
                    vec![call("c1", "switch_tab", serde_json::json!({"tab_id": 99}))],
                ),
                outcome("Let me re-list the sessions.", vec![]),
            ],
        };
        run_agent_loop(&mut provider, &env, &handle, "go to tab 99".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(matches!(card.status, ToolStatus::Error(_)));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("unknown tab 99"));
                assert!(results[0].content.contains("fresh session list"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn close_tab_parks_an_action_approval_then_applies() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env_with_answer(|req| match req {
            SessionRequest::CloseTab { tab, reply, .. } => {
                let _ = reply.send(Ok(format!("closed tab {tab}")));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Closing.",
                    vec![call("c1", "close_tab", serde_json::json!({"tab_id": 7}))],
                ),
                outcome("Closed.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "close tab 7".into())
        });

        assert!(wait_for_pending(&handle), "close_tab must park a modal");
        {
            let s = handle.lock().unwrap();
            match s.pending.as_ref().unwrap() {
                PendingApproval::Action {
                    name, description, ..
                } => {
                    assert_eq!(name, "close_tab");
                    assert!(description.contains("tab 7"), "got: {description}");
                }
                other => panic!("expected an action approval, got {other:?}"),
            }
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Applied);
    }

    #[test]
    fn rejected_split_pane_reports_rejection_to_the_model() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env_with_answer(|_req| panic!("no request may fire after a rejection"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Splitting.",
                    vec![call(
                        "c1",
                        "split_pane",
                        serde_json::json!({"direction": "vertical"}),
                    )],
                ),
                outcome("Understood, not splitting.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "split the pane".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Reject);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("rejected this action"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    /// HARD SAFETY RULE: `run_command` must park for the user's explicit
    /// confirmation even when `auto_apply` is on. auto_apply only ever
    /// covers file writes — never commands.
    #[test]
    fn run_command_parks_for_approval_even_with_auto_apply() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        handle.lock().unwrap().auto_apply = true;
        let env = env_with_answer(move |req| match req {
            SessionRequest::RunCommand { command, reply, .. } => {
                assert_eq!(command, "df -h");
                let (capture, slot) = completed_capture(b"hi", 0);
                let _ = reply.send(Ok(ArmedCommand {
                    capture,
                    slot,
                    session_label: "tab 1 · session 2 (local)".to_string(),
                }));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Checking disk.",
                    vec![call(
                        "c1",
                        "run_command",
                        serde_json::json!({"command": "df -h", "session_id": 2}),
                    )],
                ),
                outcome("Disk looks fine.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "check disk usage".into())
        });

        assert!(
            wait_for_pending(&handle),
            "auto_apply must NOT bypass the run_command modal"
        );
        {
            let s = handle.lock().unwrap();
            match s.pending.as_ref().unwrap() {
                PendingApproval::Command {
                    target_label,
                    command,
                    ..
                } => {
                    assert_eq!(target_label, "session 2");
                    assert_eq!(command, "df -h");
                }
                other => panic!("expected a command approval, got {other:?}"),
            }
            assert!(s.auto_apply, "the switch itself must stay untouched");
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                let content = &results[0].content;
                assert!(content.contains("Ran in tab 1 · session 2 (local)"));
                assert!(content.contains("Exit code: 0"));
                assert!(content.contains("hi"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn run_command_warns_when_output_holds_a_token() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = env_with_answer(move |req| match req {
            SessionRequest::RunCommand { reply, .. } => {
                let (capture, slot) =
                    completed_capture(b"deploy token: ghp_0123456789abcdefghijklmnopqrstuv", 0);
                let _ = reply.send(Ok(ArmedCommand {
                    capture,
                    slot,
                    session_label: "tab 1 · session 2 (local)".to_string(),
                }));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Running.",
                    vec![call(
                        "c1",
                        "run_command",
                        serde_json::json!({"command": "show token", "session_id": 2}),
                    )],
                ),
                outcome("Done.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "run it".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        assert_eq!(card.warning, Some(SecretCategory::ApiToken));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                let content = &results[0].content;
                assert!(
                    content.starts_with("Note: this result appears to contain an API token"),
                    "{content}"
                );
                assert!(
                    content.contains("ghp_0123456789abcdefghijklmnopqrstuv"),
                    "warn-only — the output itself is NOT redacted"
                );
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    fn skill_env(answer: impl Fn(SessionRequest) + Send + Sync + 'static) -> AgentEnv {
        let mut env = env_with_answer(answer);
        env.skills = vec![
            crate::config::Snippet {
                id: "1".into(),
                name: "deploy".into(),
                command: "deploy {{host}} --tag {{tag}}".into(),
                group: String::new(),
                description: String::new(),
            },
            crate::config::Snippet {
                id: "2".into(),
                name: "status".into(),
                command: "systemctl status app".into(),
                group: String::new(),
                description: String::new(),
            },
        ];
        env
    }

    #[test]
    fn run_skill_parks_with_fully_expanded_command() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = skill_env(|_req| panic!("a skill must not reach the bridge before approval"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Deploying.",
                    vec![call(
                        "c1",
                        "run_skill",
                        serde_json::json!(
                            {"name": "deploy", "params": {"host": "web-01", "tag": "v2"}}
                        ),
                    )],
                ),
                outcome("Waiting for approval.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "ship v2 to web-01".into())
        });

        assert!(wait_for_pending(&handle));
        {
            let s = handle.lock().unwrap();
            match s.pending.as_ref().unwrap() {
                PendingApproval::Command {
                    name,
                    target_label,
                    command,
                    ..
                } => {
                    assert_eq!(name, "run_skill");
                    assert_eq!(target_label, "skill \"deploy\"");
                    assert_eq!(command, "deploy web-01 --tag v2");
                }
                other => panic!("expected a command approval, got {other:?}"),
            }
        }
        // The user rejects: nothing reaches the session bridge.
        send_decision(&handle, ApprovalDecision::Reject);
        runner.join().unwrap();
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
    }

    #[test]
    fn run_skill_apply_sends_expanded_command_over_the_bridge() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = skill_env(move |req| match req {
            SessionRequest::RunCommand { command, reply, .. } => {
                assert_eq!(
                    command, "deploy web-01 --tag v2",
                    "the bridge must receive the EXPANDED command"
                );
                let (capture, slot) = completed_capture(b"shipped", 0);
                let _ = reply.send(Ok(ArmedCommand {
                    capture,
                    slot,
                    session_label: "tab 1 · session 3 (ssh)".to_string(),
                }));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Deploying.",
                    vec![call(
                        "c1",
                        "run_skill",
                        serde_json::json!(
                            {"name": "deploy", "params": {"host": "web-01", "tag": "v2"}}
                        ),
                    )],
                ),
                outcome("Shipped.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "ship it".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                let content = &results[0].content;
                assert!(content.contains("Ran in tab 1 · session 3 (ssh)"));
                assert!(content.contains("shipped"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn run_skill_unknown_name_errors_without_parking() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = skill_env(|req| panic!("no request may fire for an unknown skill: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Trying.",
                    vec![call("c1", "run_skill", serde_json::json!({"name": "nope"}))],
                ),
                outcome("Got it, not available.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "run the thing".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "an unknown skill must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("unknown skill \"nope\""), "{m}");
                assert!(m.contains("available skills"), "{m}");
                assert!(m.contains("deploy"), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    #[test]
    fn run_skill_ambiguous_name_errors_without_parking() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut env =
            skill_env(|req| panic!("no request may fire for an ambiguous skill: {req:?}"));
        env.skills.push(crate::config::Snippet {
            id: "3".into(),
            name: "Deploy".into(),
            command: "deploy-alt".into(),
            group: String::new(),
            description: String::new(),
        });
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Trying.",
                    vec![call(
                        "c1",
                        "run_skill",
                        serde_json::json!({"name": "DEPLOY"}),
                    )],
                ),
                outcome("Understood.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "run deploy".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "an ambiguous skill must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("ambiguous skill name"), "{m}");
                assert!(m.contains("candidates"), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    #[test]
    fn run_skill_missing_param_errors_before_any_approval() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = skill_env(|req| panic!("no request may fire for a missing param: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Deploying.",
                    vec![call(
                        "c1",
                        "run_skill",
                        serde_json::json!({"name": "deploy", "params": {"host": "web-01"}}),
                    )],
                ),
                outcome("Understood.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "ship it".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "a missing param must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("missing value for parameter \"tag\""), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    // ── File-skill tools (load_skill) ────────────────────────────────────

    /// A real temp global library with one `deploy.md` skill, frozen into
    /// the env the way [`hydrate_skill_files`] leaves it (scan done, roster
    /// spliced). Returns the env and the skill's absolute path. Skills live
    /// on disk through `LocalStore`, so tests share the real read path.
    fn file_skill_env(
        answer: impl Fn(SessionRequest) + Send + Sync + 'static,
    ) -> (AgentEnv, String) {
        // A unique dir per call: these tests run in parallel and a shared
        // path would let one test's cleanup wipe another's files mid-run.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "file_skills_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let deploy = std::path::Path::new(&global).join("deploy.md");
        std::fs::write(
            &deploy,
            "---\nname: deploy\ndescription: Ship the app\n---\nStep 1: build.\nStep 2: deploy.\n",
        )
        .unwrap();
        let mut env = env_with_answer(answer);
        env.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            &global,
            None,
            Scope::Local,
        ));
        env.system_prompt = "HEAD".to_string();
        env.system_prompt_tail = "TAIL".to_string();
        hydrate_skill_files(&mut env, "");
        let path = deploy.to_string_lossy().to_string();
        (env, path)
    }

    #[test]
    fn load_skill_parks_with_source_path_and_body_preview() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, path) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Got the instructions.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy the app".into())
        });

        assert!(wait_for_pending(&handle), "load_skill must park");
        {
            let s = handle.lock().unwrap();
            match s.pending.as_ref().unwrap() {
                PendingApproval::Command {
                    name,
                    target_label,
                    command,
                    ..
                } => {
                    assert_eq!(name, "load_skill");
                    assert_eq!(*target_label, path, "the modal shows the source path");
                    assert!(command.contains("Step 1: build."), "{command}");
                }
                other => panic!("expected a command approval, got {other:?}"),
            }
        }
        send_decision(&handle, ApprovalDecision::Reject);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
        assert_eq!(card.path, path);
    }

    #[test]
    fn load_skill_apply_feeds_the_body_back_as_tool_result() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, path) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Will follow the steps.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy the app".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
        assert_eq!(card.scope, Some(Scope::Local));
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                let content = &results[0].content;
                assert!(content.contains("Loaded skill \"deploy\""), "{content}");
                assert!(content.contains(&path), "{content}");
                assert!(content.contains("global layer"), "{content}");
                assert!(content.contains("nothing has been executed"), "{content}");
                assert!(content.contains("Step 2: deploy."), "{content}");
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    /// One scripted `load_skill "deploy"` turn: park → Apply → join,
    /// returning the tool-result content fed back to the model.
    fn run_load_apply(env: AgentEnv) -> String {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Will follow the steps.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy the app".into())
        });
        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();
        let s = handle.lock().unwrap();
        match &s.history[2] {
            ChatItem::ToolResults { results } => results[0].content.clone(),
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn load_skill_apply_records_a_skill_stat() {
        let (env, path) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        // Unique path per test run — parallel tests must not share it.
        let stats_path = std::env::temp_dir().join(format!(
            "portal_agent_skill_stats_{}_{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&stats_path);
        let stats = Arc::new(Mutex::new(crate::agent::skill_stats::SkillStats::empty(
            &stats_path,
        )));
        let mut env = env;
        env.skill_stats = Some(Arc::clone(&stats));

        run_load_apply(env);
        {
            let store = stats.lock().unwrap();
            let stat = store.lookup("deploy").expect("first load recorded");
            assert_eq!(stat.uses, 1);
            assert_eq!(stat.last_path, path);
            // Attribution: the harness sends exactly this query, and the
            // recorded trigger is its first line.
            assert_eq!(stat.last_trigger, "deploy the app");
        }

        // A second approved load (same store) counts up.
        let (env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let mut env = env;
        env.skill_stats = Some(Arc::clone(&stats));
        run_load_apply(env);
        let store = stats.lock().unwrap();
        assert_eq!(store.lookup("deploy").unwrap().uses, 2);
        assert!(!stats_path.with_extension("bad").exists());
    }

    #[test]
    fn load_skill_stat_records_memory_ids_from_env() {
        let (env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let mut env = env;
        // Tests bypass begin_ai_turn, so the field is set directly — this is
        // exactly what begin_ai_turn does at send time.
        env.matched_memory_ids = vec![3, 9, 12];
        let stats_path = std::env::temp_dir().join(format!(
            "portal_agent_skill_stats_ids_{}_{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&stats_path);
        let stats = Arc::new(Mutex::new(crate::agent::skill_stats::SkillStats::empty(
            &stats_path,
        )));
        env.skill_stats = Some(Arc::clone(&stats));
        run_load_apply(env);
        let stat = stats.lock().unwrap().lookup("deploy").unwrap().clone();
        assert_eq!(stat.last_memory_ids, vec![3, 9, 12]);

        // Over the cap: only the first MAX_RECORDED_MEMORY_IDS are recorded.
        let (env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let mut env = env;
        env.matched_memory_ids = (1..=14).collect();
        env.skill_stats = Some(Arc::clone(&stats));
        run_load_apply(env);
        let stat = stats.lock().unwrap().lookup("deploy").unwrap().clone();
        assert_eq!(stat.last_memory_ids.len(), 10);
        assert_eq!(stat.last_memory_ids, (1..=10).collect::<Vec<u64>>());
    }

    #[test]
    fn trigger_is_this_runs_message_not_a_previous_one() {
        // Two sequential runs over the SAME run state: the history after run
        // one carries the first query AND its assistant reply, so a forward
        // scan would return the stale query. The backwards scan must land on
        // the second run's message.
        let (env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let mut env = env;
        let stats_path = std::env::temp_dir().join(format!(
            "portal_agent_skill_stats_trig_{}_{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&stats_path);
        let stats = Arc::new(Mutex::new(crate::agent::skill_stats::SkillStats::empty(
            &stats_path,
        )));
        env.skill_stats = Some(Arc::clone(&stats));

        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mk_provider = || Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Will follow the steps.", vec![]),
            ],
        };
        let run = |handle: &AgentRunHandle, env: Arc<AgentEnv>, query: &str| {
            let provider = mk_provider();
            let query = query.to_string();
            let rh = Arc::clone(handle);
            let runner = std::thread::spawn(move || {
                let mut p = provider;
                run_agent_loop(&mut p, &env, &rh, query)
            });
            assert!(wait_for_pending(handle));
            send_decision(handle, ApprovalDecision::Apply);
            runner.join().unwrap();
        };
        let env_arc = Arc::new(env);
        run(&handle, Arc::clone(&env_arc), "first rollout request");
        run(&handle, env_arc, "second rollout request");

        let stat = stats.lock().unwrap().lookup("deploy").unwrap().clone();
        assert_eq!(stat.uses, 2);
        assert_eq!(
            stat.last_trigger, "second rollout request",
            "the trigger is the LAST user message, not run one's"
        );
    }

    #[test]
    fn load_skill_apply_content_carries_the_self_assessment_guidance() {
        // Memory on (env() default): the write-back nudge names save_memory
        // and the skill, so the model can tag its note for future runs.
        let (env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let content = run_load_apply(env);
        assert!(content.contains("save_memory"), "{content}");
        assert!(content.contains("steps \"deploy\" got wrong"), "{content}");

        // Memory off: save_memory is not among the advertised tools — the
        // guidance would be dead text and must be omitted.
        let (mut env, _) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        env.memory = None;
        let content = run_load_apply(env);
        assert!(!content.contains("save_memory"), "{content}");
    }

    #[test]
    fn load_skill_reject_feeds_rejection_to_the_model() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, _path) =
            file_skill_env(|req| panic!("no request may fire after a rejection: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Understood, moving on.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy the app".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Reject);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("rejected loading this skill"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    #[test]
    fn load_skill_unknown_name_errors_without_parking() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, _path) =
            file_skill_env(|req| panic!("no request may fire for an unknown skill: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Trying.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "nope"}),
                    )],
                ),
                outcome("Got it, not available.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "an unknown skill must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("unknown skill \"nope\""), "{m}");
                assert!(m.contains("available skills"), "{m}");
                assert!(m.contains("deploy"), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    #[test]
    fn load_skill_ambiguous_name_errors_without_parking() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (mut env, _path) =
            file_skill_env(|req| panic!("no request may fire for an ambiguous skill: {req:?}"));
        // Inject the colliding roster directly: two real files differing
        // only by case cannot coexist in one dir on a case-insensitive fs
        // (the second write would overwrite the first), but the frozen
        // roster can legitimately hold both after a case-sensitive scan
        // (e.g. a remote project layer).
        let mk = |name: &str| crate::agent::skill_files::SkillFile {
            name: name.to_string(),
            description: String::new(),
            source: crate::agent::skill_files::SkillSource::Global,
            path: format!("/tmp/portal_skills/{name}.md"),
            scope: Scope::Local,
        };
        env.skill_files = vec![mk("deploy"), mk("Deploy")];
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Trying.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "DEPLOY"}),
                    )],
                ),
                outcome("Understood.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "an ambiguous skill must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("ambiguous skill name"), "{m}");
                assert!(m.contains("candidates"), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    #[test]
    fn load_skill_unreadable_file_errors_without_parking() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, path) =
            file_skill_env(|req| panic!("no request may fire for an unreadable skill: {req:?}"));
        // The scan froze the roster before the file vanished — the runtime
        // read must now fail cleanly instead of parking on a dead preview.
        std::fs::remove_file(&path).unwrap();
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Understood.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none(), "an unreadable skill must never park");
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("cannot read skill \"deploy\""), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    /// HARD SAFETY RULE: `load_skill` must park for the user's explicit
    /// confirmation even when `auto_apply` is on — skill instructions only
    /// enter the conversation through a human-approved gate.
    #[test]
    fn load_skill_never_bypassed_by_auto_apply() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        handle.lock().unwrap().auto_apply = true;
        let (env, _path) =
            file_skill_env(|req| panic!("loading a skill must not reach the bridge: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Loaded.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy".into())
        });

        assert!(
            wait_for_pending(&handle),
            "auto_apply must NOT bypass the load_skill modal"
        );
        {
            let s = handle.lock().unwrap();
            assert!(s.auto_apply, "the switch itself must stay untouched");
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Ok);
    }

    #[test]
    fn load_skill_without_scanned_files_errors_cleanly() {
        // Defensive backstop: the capability filter should never let this
        // call through with an empty scan — if it does, the runner answers
        // with a clean error instead of panicking or parking.
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env =
            env_with_answer(|req| panic!("no request may fire without scanned skills: {req:?}"));
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Loading.",
                    vec![call(
                        "c1",
                        "load_skill",
                        serde_json::json!({"name": "deploy"}),
                    )],
                ),
                outcome("Understood.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "deploy".into())
        });
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        assert!(s.pending.is_none());
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        match &card.status {
            ToolStatus::Error(m) => {
                assert!(m.contains("file skills are disabled for this run"), "{m}");
            }
            other => panic!("expected an error status, got {other:?}"),
        }
    }

    // ── hydrate_skill_files (the pre-turn freeze) ────────────────────────

    fn hydrated_env(global: String, project: Option<&str>, tools: Vec<ToolSpec>) -> AgentEnv {
        let mut env = env();
        env.tools = tools;
        env.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            &global,
            project,
            Scope::Local,
        ));
        env.system_prompt = "HEAD".to_string();
        env.system_prompt_tail = "TAIL".to_string();
        env
    }

    fn write_skill(dir: &str, file: &str, content: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(std::path::Path::new(dir).join(file), content).unwrap();
    }

    #[test]
    fn hydrate_appends_roster_before_the_prompt_tail() {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "hydrate_roster_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write_skill(
            &global,
            "deploy.md",
            "---\ndescription: Ship it\n---\nBuild, then deploy.\n",
        );
        let mut env = hydrated_env(global, None, tool_specs());
        hydrate_skill_files(&mut env, "");

        let p = &env.system_prompt;
        assert!(p.starts_with("HEAD"), "the head must survive untouched");
        assert!(p.contains("File skills"), "{p}");
        assert!(p.contains("name: deploy"), "{p}");
        assert!(p.contains("source: global"), "{p}");
        assert!(p.ends_with("TAIL"), "the tail must land after the roster");
        let (roster_at, tail_at) = (p.find("name: deploy").unwrap(), p.find("TAIL").unwrap());
        assert!(
            p.find("HEAD").unwrap() < roster_at && roster_at < tail_at,
            "order must be head → roster → tail"
        );
        assert_eq!(env.skill_files.len(), 1);
        assert!(env
            .tools
            .iter()
            .any(|t| t.name == crate::agent::tools::TOOL_LOAD_SKILL));
    }

    #[test]
    fn hydrate_strips_load_skill_when_scan_finds_nothing() {
        // A path that does not exist = an empty layer; the model must see
        // neither a roster nor the tool in that case.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "hydrate_empty_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&global);
        let mut env = hydrated_env(global, None, tool_specs());
        hydrate_skill_files(&mut env, "");

        assert!(
            !env.tools
                .iter()
                .any(|t| t.name == crate::agent::tools::TOOL_LOAD_SKILL),
            "load_skill must be stripped when the scan finds nothing"
        );
        assert!(env.skill_files.is_empty());
        assert_eq!(env.system_prompt, "HEADTAIL");
    }

    #[test]
    fn hydrate_fills_skill_files_for_a_chat_slash_dispatch() {
        // Chat turns advertise no tools: no roster, no load_skill, and the
        // prompt is still head + tail verbatim — but a message that starts
        // with `/` may dispatch a skill client-side, so that case still
        // freezes the scan into `skill_files`.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "hydrate_chat_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write_skill(
            &global,
            "deploy.md",
            "---\ndescription: Ship it\n---\nBuild, then deploy.\n",
        );
        let mut env = hydrated_env(global.clone(), None, Vec::new());
        env.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            &global,
            None,
            Scope::Local,
        ));
        hydrate_skill_files(&mut env, "/deploy prod");

        assert_eq!(env.skill_files.len(), 1);
        assert_eq!(env.skill_files[0].name, "deploy");
        assert_eq!(env.system_prompt, "HEADTAIL");
        assert!(env.tools.is_empty());
    }

    #[test]
    fn hydrate_skips_the_scan_for_a_plain_chat_message() {
        // Chat + no leading slash: nothing can dispatch, so the (possibly
        // SFTP-serial) scan must not run at all — `skill_files` stays empty.
        // This is what keeps an SSH-focused chat turn from paying for the
        // library on every message.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "hydrate_chat_skip_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write_skill(
            &global,
            "deploy.md",
            "---\ndescription: Ship it\n---\nBuild, then deploy.\n",
        );
        let mut env = hydrated_env(global.clone(), None, Vec::new());
        env.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            &global,
            None,
            Scope::Local,
        ));
        hydrate_skill_files(&mut env, "why is vim slow over this ssh hop?");

        assert!(env.skill_files.is_empty());
        assert_eq!(env.system_prompt, "HEADTAIL");
        assert!(env.tools.is_empty());
    }

    // ── slash dispatch (client-side expansion of `/name args`) ──────────

    #[test]
    fn slash_dispatch_expands_body_into_wire_history_but_not_the_transcript() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, _path) = file_skill_env(|req| panic!("a slash dispatch must not park: {req:?}"));
        let mut provider = Scripted {
            turns: vec![outcome("Following the skill.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy prod".to_string());

        let s = handle.lock().unwrap();
        // Transcript: exactly what the user typed.
        match &s.entries[0] {
            TranscriptEntry::User { text } => assert_eq!(text, "/deploy prod"),
            other => panic!("expected user entry, got {other:?}"),
        }
        // Wire: the expanded prompt — typed line first, then the note, then
        // the body read from the skill file.
        match &s.history[0] {
            ChatItem::Text(m) => {
                assert!(m.content.starts_with("/deploy prod\n"), "{}", m.content);
                assert!(m.content.contains("Step 1: build."));
                assert!(m.content.contains("instead of arriving through load_skill"));
            }
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn slash_dispatch_leaves_unknown_names_verbatim() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, _path) = file_skill_env(|req| panic!("no request may fire: {req:?}"));
        let mut provider = Scripted {
            turns: vec![outcome("Ok.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/nope x".to_string());
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => assert_eq!(m.content, "/nope x"),
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn slash_dispatch_leaves_non_leading_tokens_verbatim() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, _path) = file_skill_env(|req| panic!("no request may fire: {req:?}"));
        let mut provider = Scripted {
            turns: vec![outcome("Ok.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "please /deploy".to_string());
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => assert_eq!(m.content, "please /deploy"),
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn slash_dispatch_records_stats_with_the_typed_trigger() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env, path) = file_skill_env(|req| panic!("a slash dispatch must not park: {req:?}"));
        let stats_path = std::env::temp_dir().join(format!(
            "portal_agent_slash_stats_{}_{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&stats_path);
        let stats = Arc::new(Mutex::new(crate::agent::skill_stats::SkillStats::empty(
            &stats_path,
        )));
        let mut env = env;
        env.skill_stats = Some(Arc::clone(&stats));
        env.matched_memory_ids = vec![7];

        let mut provider = Scripted {
            turns: vec![outcome("Following the skill.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy prod".to_string());

        let store = stats.lock().unwrap();
        let stat = store.lookup("deploy").expect("slash dispatch recorded");
        assert_eq!(stat.uses, 1);
        assert_eq!(stat.last_path, path);
        // The trigger is the typed line, not the expanded blob (the prompt
        // deliberately leads with it so both paths record the same thing).
        assert_eq!(stat.last_trigger, "/deploy prod");
        assert!(stat.last_memory_ids.contains(&7));
    }

    #[test]
    fn slash_dispatch_records_no_stats_when_the_body_read_fails() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let stats_path = std::env::temp_dir().join(format!(
            "portal_agent_slash_stats_err_{}_{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&stats_path);
        let stats = Arc::new(Mutex::new(crate::agent::skill_stats::SkillStats::empty(
            &stats_path,
        )));
        let mut env = env();
        env.skill_stats = Some(Arc::clone(&stats));
        env.skill_files = vec![crate::agent::skill_files::SkillFile {
            name: "deploy".to_string(),
            description: String::new(),
            source: crate::agent::skill_files::SkillSource::Global,
            path: "/nonexistent/deploy.md".to_string(),
            scope: Scope::Local,
        }];
        let mut provider = Scripted {
            turns: vec![outcome("Ok.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy".to_string());

        // Read failed → verbatim wire text, no stat.
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => assert_eq!(m.content, "/deploy"),
            other => panic!("expected a text item, got {other:?}"),
        }
        assert!(stats.lock().unwrap().lookup("deploy").is_none());
    }

    #[test]
    fn slash_dispatch_expands_in_chat_mode_too() {
        // Chat turns advertise no tools, but the slash expansion is a
        // client-side affordance — it must work identically there.
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (mut env, _path) =
            file_skill_env(|req| panic!("a slash dispatch must not park: {req:?}"));
        env.tools = Vec::new();
        let mut provider = Scripted {
            turns: vec![outcome("Following the skill.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy".to_string());
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => assert!(m.content.contains("Step 1: build.")),
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn chat_expansion_omits_the_memory_nudge_agent_mode_keeps_it() {
        // The nudge names save_memory — a tool chat turns do not advertise,
        // even when memory itself is enabled. It must ride along only in
        // agent turns.
        assert!(
            env().memory.is_some(),
            "the test env ships memory on by default"
        );

        // Chat: no tools → the expanded text must not invent the tool.
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (mut env, _path) =
            file_skill_env(|req| panic!("a slash dispatch must not park: {req:?}"));
        env.tools = Vec::new();
        let mut provider = Scripted {
            turns: vec![outcome("Following the skill.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy".to_string());
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => {
                assert!(m.content.contains("Step 1: build."));
                assert!(
                    !m.content.contains("save_memory"),
                    "chat turns have no save_memory tool: {}",
                    m.content
                );
            }
            other => panic!("expected a text item, got {other:?}"),
        }

        // Agent: tools advertised → the nudge still rides along.
        let handle2: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (env2, _path2) =
            file_skill_env(|req| panic!("a slash dispatch must not park: {req:?}"));
        assert!(!env2.tools.is_empty());
        let mut provider2 = Scripted {
            turns: vec![outcome("Following the skill.", vec![])],
        };
        run_agent_loop(&mut provider2, &env2, &handle2, "/deploy".to_string());
        let s2 = handle2.lock().unwrap();
        match &s2.history[0] {
            ChatItem::Text(m) => assert!(
                m.content.contains("save_memory"),
                "agent turns keep the nudge: {}",
                m.content
            ),
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn slash_expansion_caps_the_body_like_load_skill() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let global = temp_dir(&format!(
            "slash_cap_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write_skill(
            &global,
            "deploy.md",
            &format!(
                "---\nname: deploy\n---\n{}",
                "x".repeat(crate::agent::tools::MAX_TOOL_RESULT_CHARS + 500)
            ),
        );
        let mut env = env();
        env.file_skills = Some(crate::agent::skill_files::SkillDirs::for_test(
            &global,
            None,
            Scope::Local,
        ));
        hydrate_skill_files(&mut env, "");
        let mut provider = Scripted {
            turns: vec![outcome("Ok.", vec![])],
        };
        run_agent_loop(&mut provider, &env, &handle, "/deploy".to_string());
        let s = handle.lock().unwrap();
        match &s.history[0] {
            ChatItem::Text(m) => assert!(m.content.contains("truncated: content exceeded")),
            other => panic!("expected a text item, got {other:?}"),
        }
    }

    #[test]
    fn hydrate_without_file_skills_keeps_the_prompt() {
        // file_skills: None ⇔ disabled for the turn — hydrate must not scan,
        // not strip, and not splice; the capability filter owns the strip.
        let mut env = hydrated_env("/nonexistent/portal-skills".to_string(), None, tool_specs());
        env.file_skills = None;
        hydrate_skill_files(&mut env, "");

        assert!(env.skill_files.is_empty());
        assert_eq!(env.system_prompt, "HEADTAIL");
        assert!(env
            .tools
            .iter()
            .any(|t| t.name == crate::agent::tools::TOOL_LOAD_SKILL));
    }

    /// Stopping mid-command must detach the capture from the session's tap
    /// slot (guarded by `Arc::ptr_eq`) so the session's output stream is
    /// left clean for the user.
    #[test]
    fn abort_mid_command_detaches_its_capture() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        // An unfinished capture whose slot still holds it — what a live
        // armed session looks like.
        let capture = Arc::new(Mutex::new(AiCapture::new()));
        let slot: AiCaptureSlot = Arc::new(Mutex::new(Some(Arc::clone(&capture))));
        let slot_for_test = Arc::clone(&slot);
        let cap_for_test = Arc::clone(&capture);
        let env = env_with_answer(move |req| match req {
            SessionRequest::RunCommand { reply, .. } => {
                let _ = reply.send(Ok(ArmedCommand {
                    capture: Arc::clone(&capture),
                    slot: Arc::clone(&slot),
                    session_label: "tab 1 · session 2 (local)".to_string(),
                }));
            }
            other => panic!("unexpected request {other:?}"),
        });
        let provider = Scripted {
            turns: vec![outcome(
                "Running.",
                vec![call(
                    "c1",
                    "run_command",
                    serde_json::json!({"command": "tail -f /var/log/syslog"}),
                )],
            )],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "follow the log".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        // The user hits Stop while the command runs; the runner is polling
        // the (incomplete) capture now.
        handle.lock().unwrap().abort.store(true, Ordering::Relaxed);
        runner.join().unwrap();

        // The tap was detached — the slot is empty again and the capture
        // itself is intact for inspection.
        assert!(
            slot_for_test.lock().unwrap().is_none(),
            "the aborted run must detach its own capture"
        );
        assert!(!cap_for_test.lock().unwrap().done);
        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Rejected);
        match &s.history[2] {
            ChatItem::ToolResults { results } => {
                assert!(results[0].content.contains("stopped by the user"));
            }
            other => panic!("expected tool results, got {other:?}"),
        }
    }

    // ── Knowledge memory tools ──────────────────────────────────────────

    use crate::agent::memory::MemoryStore;

    /// Env whose memory store persists into a fresh temp dir.
    fn mem_env(tag: &str) -> AgentEnv {
        let mut e = env();
        let dir = temp_dir(&format!("mem_{tag}"));
        e.memory = Some(Arc::new(Mutex::new(MemoryStore::load(
            std::path::Path::new(&format!("{dir}/ai_memory.json")),
        ))));
        e
    }

    fn prefill(store: &MemoryHandle, texts: &[&str]) {
        with_store(store, |s| {
            for t in texts {
                s.commit_add((*t).to_string(), MemoryScope::Global, 1)
                    .unwrap();
            }
        });
    }

    #[test]
    fn memory_save_parks_then_applies_on_decision() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        // Even auto_apply must not bypass the modal (ApprovalNeed::Always).
        handle.lock().unwrap().auto_apply = true;
        let env = mem_env("save_applies");
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Saving.",
                    vec![call(
                        "c1",
                        "save_memory",
                        serde_json::json!({"text": "This project deploys with pnpm",
                            "scope": "host"}),
                    )],
                ),
                outcome("Saved.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "remember how this repo deploys".into())
        });

        assert!(
            wait_for_pending(&handle),
            "save_memory must park even with auto_apply on"
        );
        {
            let s = handle.lock().unwrap();
            match &s.pending {
                Some(PendingApproval::Action {
                    name, description, ..
                }) => {
                    assert_eq!(name, "save_memory");
                    assert!(description.contains("This project deploys with pnpm"));
                    assert!(description.contains("Scope: host prod-01"));
                }
                other => panic!("expected an Action pending, got {other:?}"),
            }
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Applied);
        // The stored entry: host scope resolved against the run's env.host,
        // text normalized, and persisted for the settings page to see.
        let store = env.memory.as_ref().unwrap();
        let entries: Vec<crate::agent::memory::KnowledgeEntry> =
            with_store(store, |st| st.entries().to_vec());
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].scope,
            MemoryScope::Host {
                host: "prod-01".to_string()
            },
            "scope \"host\" without a value binds the run's own host"
        );
    }

    #[test]
    fn memory_save_gate_refuses_before_modal() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = mem_env("save_gate");
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Saving.",
                    vec![call(
                        "c1",
                        "save_memory",
                        serde_json::json!({"text": "the token is abc12345"}),
                    )],
                ),
                outcome("Understood, I will not save that.", vec![]),
            ],
        };
        let mut p = provider;
        run_agent_loop(&mut p, &env, &handle, "remember the api token".into());

        // No modal ever parked; the gate refusal reached the model as an
        // error result; nothing was stored.
        let s = handle.lock().unwrap();
        assert!(s.pending.is_none());
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(
            matches!(&card.status, ToolStatus::Error(m) if m.contains("Refused")),
            "status: {:?}",
            card.status
        );
        let store = env.memory.as_ref().unwrap();
        let count = with_store(store, |st| st.entry_count());
        assert_eq!(count, 0, "a gated entry must never reach the store");
    }

    #[test]
    fn memory_save_refused_at_cap() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = mem_env("save_cap");
        prefill(env.memory.as_ref().unwrap(), &["filler"]);

        let store = env.memory.as_ref().unwrap();
        with_store(store, |s| {
            for i in 1..MAX_ENTRIES {
                s.commit_add(format!("entry {i}"), MemoryScope::Global, 1)
                    .unwrap();
            }
        });
        assert_eq!(with_store(store, |s| s.entry_count()), MAX_ENTRIES);

        let provider = Scripted {
            turns: vec![
                outcome(
                    "Saving.",
                    vec![call(
                        "c1",
                        "save_memory",
                        serde_json::json!({"text": "one entry too many"}),
                    )],
                ),
                outcome("I see — the memory is full.", vec![]),
            ],
        };
        let mut p = provider;
        run_agent_loop(&mut p, &env, &handle, "remember this".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(
            matches!(&card.status, ToolStatus::Error(m) if m.contains("memory is full")),
            "status: {:?}",
            card.status
        );
        assert_eq!(
            with_store(store, |st| st.entry_count()),
            MAX_ENTRIES,
            "refusing the add must not delete existing entries"
        );
    }

    #[test]
    fn memory_forget_by_id() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = mem_env("forget_id");
        prefill(
            env.memory.as_ref().unwrap(),
            &["Deploy uses pnpm", "Staging uses bun"],
        );
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Removing.",
                    vec![call("c1", "forget_memory", serde_json::json!({"id": 1}))],
                ),
                outcome("Removed.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "forget the pnpm note".into())
        });

        assert!(wait_for_pending(&handle));
        {
            let s = handle.lock().unwrap();
            match &s.pending {
                Some(PendingApproval::Action { description, .. }) => {
                    assert!(
                        description.contains("[id 1] Deploy uses pnpm"),
                        "the modal must show which entry dies: {description}"
                    );
                }
                other => panic!("expected an Action pending, got {other:?}"),
            }
        }
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert_eq!(card.status, ToolStatus::Applied);
        let store = env.memory.clone().unwrap();
        let texts: Vec<String> = with_store(&store, |st| {
            st.entries().iter().map(|e| e.text.clone()).collect()
        });
        assert_eq!(texts, vec!["Staging uses bun".to_string()]);
    }

    #[test]
    fn memory_forget_by_unique_substring() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = mem_env("forget_sub");
        prefill(
            env.memory.as_ref().unwrap(),
            &["Deploy uses pnpm", "Staging uses bun"],
        );
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Removing.",
                    vec![call(
                        "c1",
                        "forget_memory",
                        serde_json::json!({"text": "bun"}),
                    )],
                ),
                outcome("Removed.", vec![]),
            ],
        };
        let env = Arc::new(env);
        let rh = Arc::clone(&handle);
        let re = Arc::clone(&env);
        let runner = std::thread::spawn(move || {
            let mut p = provider;
            run_agent_loop(&mut p, &re, &rh, "forget the bun note".into())
        });

        assert!(wait_for_pending(&handle));
        send_decision(&handle, ApprovalDecision::Apply);
        runner.join().unwrap();

        let store = env.memory.clone().unwrap();
        let texts: Vec<String> = with_store(&store, |st| {
            st.entries().iter().map(|e| e.text.clone()).collect()
        });
        assert_eq!(texts, vec!["Deploy uses pnpm".to_string()]);
    }

    #[test]
    fn memory_forget_ambiguous_lists_candidates() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let env = mem_env("forget_ambig");
        prefill(
            env.memory.as_ref().unwrap(),
            &["Deploy uses pnpm", "Deploy uses docker", "Unrelated"],
        );
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Removing.",
                    vec![call(
                        "c1",
                        "forget_memory",
                        serde_json::json!({"text": "deploy"}),
                    )],
                ),
                outcome("Which one?", vec![]),
            ],
        };
        // No parking happens — the ambiguity error comes back before the
        // modal, so the loop can run inline.
        let mut p = provider;
        run_agent_loop(&mut p, &env, &handle, "forget the deploy note".into());

        let s = handle.lock().unwrap();
        assert!(
            s.pending.is_none(),
            "an ambiguous selector must not park a modal"
        );
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(
            matches!(&card.status, ToolStatus::Error(m)
                if m.contains("2 entries match") && m.contains("id 1") && m.contains("id 2")),
            "status: {:?}",
            card.status
        );
        let count = with_store(env.memory.as_ref().unwrap(), |st| st.entry_count());
        assert_eq!(count, 3, "nothing is deleted on an ambiguous request");
    }

    #[test]
    fn memory_calls_error_cleanly_without_handle() {
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let mut env = env();
        env.memory = None;
        let provider = Scripted {
            turns: vec![
                outcome(
                    "Saving.",
                    vec![call(
                        "c1",
                        "save_memory",
                        serde_json::json!({"text": "a fact"}),
                    )],
                ),
                outcome("Memory is off.", vec![]),
            ],
        };
        let mut p = provider;
        run_agent_loop(&mut p, &env, &handle, "remember this".into());

        let s = handle.lock().unwrap();
        let card = match &s.entries[2] {
            TranscriptEntry::Tool(c) => c,
            other => panic!("expected tool card, got {other:?}"),
        };
        assert!(
            matches!(&card.status, ToolStatus::Error(m) if m.contains("disabled")),
            "status: {:?}",
            card.status
        );
        assert_eq!(s.status, RunStatus::Idle, "a clean error, not a crash");
    }

    /// A transport-level failure (`os error 54`, HTTP 4xx/5xx, missing API
    /// key) is terminal: the state must report not-running — a Failed that
    /// counted as running held the composer locked and made the idle guard
    /// reject every retry forever — and a fresh loop must pass the guard,
    /// run cleanly, and clear the error.
    #[test]
    fn failed_turn_is_terminal_and_next_send_recovers() {
        struct Reset;
        impl TurnProvider for Reset {
            fn turn(
                &mut self,
                _items: &[ChatItem],
                _tools: &[ToolSpec],
                _on_text: &mut dyn FnMut(&str),
            ) -> Result<TurnOutcome, String> {
                Err("request failed: http://localhost:8787/v1/messages: Network Error: Connection reset by peer (os error 54)".to_string())
            }
        }
        let handle: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let e = env();
        run_agent_loop(&mut Reset, &e, &handle, "hi".into());
        {
            let s = handle.lock().unwrap();
            assert!(matches!(s.status, RunStatus::Failed(_)), "{:?}", s.status);
            assert!(!s.is_running(), "a failed turn is over");
            assert!(s.decisions.is_none());
            assert!(s.error.is_some());
        }
        // What the unlocked composer enables: the idle guard lets a fresh
        // loop through, and the loop start resets the failure.
        let mut p = Scripted {
            turns: vec![outcome("recovered.", vec![])],
        };
        run_agent_loop(&mut p, &e, &handle, "again".into());
        let s = handle.lock().unwrap();
        assert_eq!(s.status, RunStatus::Idle);
        assert!(s.error.is_none(), "{:?}", s.error);
    }
}
