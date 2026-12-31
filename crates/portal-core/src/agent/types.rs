//! # Agent domain types
//!
//! Transcript, approval and run-state types shared by the agent runner and
//! the chat drawer UI. Nothing here does I/O or touches egui.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::diff::DiffView;
use super::memory::SecretCategory;
use crate::llm::types::ChatItem;

/// Which filesystem a tool call targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Local,
    Remote,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Remote => "remote",
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Scope::Local),
            "remote" => Some(Scope::Remote),
            _ => None,
        }
    }
}

/// Outcome of one tool invocation, as shown on its transcript card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStatus {
    /// Read-only call completed.
    Ok,
    /// Write/edit applied to disk.
    Applied,
    /// User rejected the proposed write/edit.
    Rejected,
    /// Call failed (parse error, I/O error, drift guard, …).
    Error(String),
}

impl ToolStatus {
    /// The error message when this status is `Error`, for inline display.
    pub fn error_text(&self) -> Option<&String> {
        match self {
            ToolStatus::Error(e) => Some(e),
            _ => None,
        }
    }
}

/// One transcript entry of the agent conversation.
#[derive(Debug, Clone)]
pub enum TranscriptEntry {
    User { text: String },
    Assistant { text: String },
    Tool(ToolCard),
}

/// A tool invocation card in the transcript.
#[derive(Debug, Clone)]
pub struct ToolCard {
    pub name: String,
    /// Filesystem scope; `None` for the session tools (they act on the
    /// window's session list, not a filesystem — the card hides the badge).
    pub scope: Option<Scope>,
    /// Primary target display: the path for file tools, a compact label for
    /// the session tools (`tab 12`, `session 15`, host name, …).
    pub path: String,
    pub status: ToolStatus,
    /// Before/after diff for write/edit calls (set once the change is
    /// proposed; kept on the card so applied edits stay inspectable).
    pub diff: Option<DiffView>,
    /// Secret-scan verdict on the result content (read_file / run_command
    /// only). WARN-ONLY: shown as a badge on the card and echoed as a note
    /// at the head of the model-facing content — nothing is blocked,
    /// redacted, or parked on an approval. `None` when the scan found
    /// nothing (and for every other tool).
    pub warning: Option<SecretCategory>,
}

impl ToolCard {
    /// Builder-style copy so the runner's `card_base` closures keep their
    /// `(ToolStatus, Option<DiffView>) -> ToolCard` signatures.
    pub fn with_warning(mut self, warning: Option<SecretCategory>) -> Self {
        self.warning = warning;
        self
    }
}

/// A tool call awaiting the user's Apply/Reject decision. File changes
/// carry a diff; command and structural actions carry their target
/// description instead.
#[derive(Debug, Clone)]
pub enum PendingApproval {
    /// A file write/edit with its before → after diff. Gated by the
    /// session's `auto_apply` switch.
    File {
        call_id: String,
        name: String,
        scope: Scope,
        path: String,
        before: String,
        after: String,
        diff: DiffView,
    },
    /// A command to type into a terminal session. NEVER bypassed by
    /// `auto_apply` — hard safety rule: the AI must not execute a terminal
    /// command without explicit human confirmation.
    Command {
        call_id: String,
        name: String,
        /// Where it will run (`session 15`, `focused session`).
        target_label: String,
        command: String,
    },
    /// A structural session action (close tab / new tab / connect host /
    /// split pane). Also never bypassed by `auto_apply`.
    Action {
        call_id: String,
        name: String,
        description: String,
    },
}

impl PendingApproval {
    /// The model's call id, shared by every arm (unique window id source).
    pub fn call_id(&self) -> &str {
        match self {
            PendingApproval::File { call_id, .. }
            | PendingApproval::Command { call_id, .. }
            | PendingApproval::Action { call_id, .. } => call_id,
        }
    }
}

/// The user's decision on a [`PendingApproval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Apply,
    Reject,
}

/// Overall runner status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RunStatus {
    #[default]
    Idle,
    Streaming,
    ExecutingTools,
    WaitingApproval,
    Failed(String),
}

/// [`RunStatus`] with the [`RunStatus::Failed`] error payload stripped — the
/// payload-carrying variant makes per-frame status comparison clone the error
/// string, and the job-notification scan only cares about which phase the run
/// is in, never what the error said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentPhase {
    #[default]
    Idle,
    Streaming,
    ExecutingTools,
    WaitingApproval,
    Failed,
}

impl RunStatus {
    /// The payload-free phase of this status (see [`AgentPhase`]).
    pub fn phase(&self) -> AgentPhase {
        match self {
            RunStatus::Idle => AgentPhase::Idle,
            RunStatus::Streaming => AgentPhase::Streaming,
            RunStatus::ExecutingTools => AgentPhase::ExecutingTools,
            RunStatus::WaitingApproval => AgentPhase::WaitingApproval,
            RunStatus::Failed(_) => AgentPhase::Failed,
        }
    }
}

/// Default cap on agent loop iterations (one model turn each).
pub const MAX_AGENT_TURNS: usize = 15;

/// State of one tab's agent run, shared between the runner thread and the UI
/// as `Arc<Mutex<..>>`. The runner appends transcript entries and streams
/// text; the UI renders them and sends approval decisions / aborts.
#[derive(Debug, Clone, Default)]
pub struct AgentRunState {
    /// Display transcript (mirrors `history`, plus per-tool status).
    pub entries: Vec<TranscriptEntry>,
    /// Wire-format conversation history for the LLM.
    pub history: Vec<ChatItem>,
    /// In-flight assistant turn text being streamed.
    pub streaming_text: Option<String>,
    /// A tool call awaiting the user's decision (UI shows the modal).
    pub pending: Option<PendingApproval>,
    pub status: RunStatus,
    /// Session-scoped auto-apply switch (default OFF: every write asks).
    pub auto_apply: bool,
    /// Set by the UI's Stop button; honored at turn/tool boundaries.
    pub abort: Arc<AtomicBool>,
    /// Channel the UI uses to answer the current [`PendingApproval`].
    pub decisions: Option<Sender<ApprovalDecision>>,
    /// Last error surfaced by the runner (transport, key, max turns…).
    pub error: Option<String>,
    /// When the current run started (set once per run, at the first turn's
    /// spawn). The job-notification scan reports how long the run took.
    pub started_at: Option<Instant>,
    /// The runner reached a terminal state because the user pressed Stop —
    /// as opposed to the run finishing or failing on its own. A completion
    /// the user caused themselves is not worth a notification.
    pub stopped_by_user: bool,
}

/// Shared handle used by both the runner thread and the UI.
pub type AgentRunHandle = Arc<Mutex<AgentRunState>>;

impl AgentRunState {
    /// A run is live only while it is working: streaming, executing tools,
    /// or parked for approval. `Failed` is terminal like `Idle` — the
    /// runner thread has returned and nothing will ever flip the status
    /// back, so counting it as running held the composer locked, spun the
    /// thinking bubble, stalled the feedback watcher's idle wait, and made
    /// the runner's idle guard reject every retry forever after any
    /// transport error (connection reset, HTTP 4xx/5xx, missing API key).
    /// The next send resets the state in `run_agent_loop`.
    pub fn is_running(&self) -> bool {
        matches!(
            self.status,
            RunStatus::Streaming | RunStatus::ExecutingTools | RunStatus::WaitingApproval
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_roundtrips() {
        assert_eq!(Scope::parse("local"), Some(Scope::Local));
        assert_eq!(Scope::parse("REMOTE"), Some(Scope::Remote));
        assert_eq!(Scope::parse(" remote "), Some(Scope::Remote));
        assert_eq!(Scope::parse("elsewhere"), None);
        assert_eq!(Scope::Local.as_str(), "local");
        assert_eq!(Scope::Remote.as_str(), "remote");
    }

    #[test]
    fn default_state_is_idle_without_pending() {
        let s = AgentRunState::default();
        assert_eq!(s.status, RunStatus::Idle);
        assert!(!s.is_running());
        assert!(s.pending.is_none());
        assert!(s.decisions.is_none());
        assert!(!s.auto_apply);
        assert!(s.started_at.is_none());
        assert!(!s.stopped_by_user);
    }

    /// Only live work counts as running; `Failed` is terminal — the runner
    /// thread has returned, so it must not hold the composer locked or trip
    /// the idle guard (see [`AgentRunState::is_running`]).
    #[test]
    fn failed_status_is_terminal_not_running() {
        for status in [
            RunStatus::Streaming,
            RunStatus::ExecutingTools,
            RunStatus::WaitingApproval,
        ] {
            let s = AgentRunState {
                status: status.clone(),
                ..AgentRunState::default()
            };
            assert!(s.is_running(), "{status:?} must count as running");
        }
        let s = AgentRunState {
            status: RunStatus::Failed("request failed: os error 54".into()),
            ..AgentRunState::default()
        };
        assert!(!s.is_running(), "a failed turn is over");
    }

    #[test]
    fn phase_strips_the_error_payload() {
        // Every phase maps 1:1; Failed drops its error string so per-frame
        // comparisons never clone.
        assert_eq!(RunStatus::Idle.phase(), AgentPhase::Idle);
        assert_eq!(RunStatus::Streaming.phase(), AgentPhase::Streaming);
        assert_eq!(
            RunStatus::ExecutingTools.phase(),
            AgentPhase::ExecutingTools
        );
        assert_eq!(
            RunStatus::WaitingApproval.phase(),
            AgentPhase::WaitingApproval
        );
        assert_eq!(
            RunStatus::Failed("boom".to_string()).phase(),
            AgentPhase::Failed
        );
        // Default is Idle: a never-run state must not look like a phase change.
        assert_eq!(AgentPhase::default(), AgentPhase::Idle);
    }
}
