//! # Agent domain types
//!
//! Transcript, approval and run-state types shared by the agent runner and
//! the chat drawer UI. Nothing here does I/O or touches egui.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use super::diff::DiffView;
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
}

/// Shared handle used by both the runner thread and the UI.
pub type AgentRunHandle = Arc<Mutex<AgentRunState>>;

impl AgentRunState {
    pub fn is_running(&self) -> bool {
        !matches!(self.status, RunStatus::Idle)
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
    }
}
