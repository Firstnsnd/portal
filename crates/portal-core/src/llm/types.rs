//! # LLM domain types
//!
//! Protocol-agnostic types shared by the OpenAI-compatible and Anthropic
//! backends and by the UI (chat drawer). Nothing here does I/O.

use serde::{Deserialize, Serialize};

/// Which LLM backend/protocol to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmBackend {
    /// Any OpenAI-compatible `/chat/completions` endpoint (OpenAI, Groq,
    /// DeepSeek, Ollama, LM Studio, …).
    OpenAiCompatible,
    /// Anthropic Messages API (`/v1/messages`).
    Anthropic,
}

/// Non-secret LLM configuration. The API key itself is never stored here —
/// it lives in the system keychain (see `crate::config` keychain helpers).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    pub backend: LlmBackend,
    /// Base URL. For OpenAI-compatible backends this is required (e.g.
    /// `https://api.openai.com/v1`, `http://localhost:11434/v1`). For Anthropic
    /// it's optional — blank falls back to `https://api.anthropic.com`, but a
    /// custom host (LiteLLM/OpenRouter/Bedrock) may be supplied.
    pub base_url: String,
    pub model: String,
    /// Whether an API key has been stored in the keychain for this backend.
    pub has_api_key: bool,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            backend: LlmBackend::OpenAiCompatible,
            base_url: String::new(),
            model: String::new(),
            has_api_key: false,
        }
    }
}

/// A single chat message in the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

impl ChatRole {
    /// The wire name used by OpenAI/Anthropic for this role.
    pub fn as_str(self) -> &'static str {
        match self {
            ChatRole::System => "system",
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
        }
    }
}

/// A description of the execution environment a proposed command will run in,
/// injected into the system prompt so the assistant generates platform- and
/// shell-appropriate commands. For local sessions this mirrors the host; for
/// SSH sessions it reflects the remote host (host label + probed os/arch/shell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionEnvironment {
    /// OS name: `macOS`, `Linux`, `Windows`, or a remote `uname -s` result.
    pub os: String,
    /// Architecture: `aarch64`, `x86_64`, or a remote `uname -m` result.
    pub arch: String,
    /// Shell: `zsh`, `bash`, or a remote `$SHELL` basename.
    pub shell: String,
    /// Current working directory (may be empty/`?` when unknown).
    pub cwd: String,
    /// Remote target label `user@host`; `None` for a local session.
    pub host: Option<String>,
}

/// Human-readable OS label for the current platform.
pub fn os_label() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// Human-readable shell name (basename of the platform default shell).
pub fn shell_label() -> String {
    let base = shell_basename(&crate::terminal::default_shell_path());
    match base.trim_end_matches(".exe").to_ascii_lowercase().as_str() {
        "powershell" => "PowerShell".to_string(),
        other => other.to_string(),
    }
}

/// Return the basename of a shell path (e.g. `/bin/zsh` → `zsh`).
fn shell_basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

impl ExecutionEnvironment {
    /// Local-host environment (the portal process itself).
    pub fn local() -> Self {
        ExecutionEnvironment {
            os: os_label().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            shell: shell_label(),
            cwd: std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "?".to_string()),
            host: None,
        }
    }
}

/// A tool advertised to the model (function-calling definition).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema object describing the tool's parameters.
    pub parameters: serde_json::Value,
}

/// One tool invocation requested by the model in an assistant turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// Provider-assigned call id (OpenAI `call_…` / Anthropic `toolu_…`).
    pub id: String,
    pub name: String,
    /// Raw JSON arguments string; parsed by the caller (the agent loop).
    pub arguments_json: String,
}

/// The result of executing one requested tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub call_id: String,
    pub content: String,
}

/// A conversation item in the tool-enabled (agent) wire format.
///
/// This is the single wire history shape for the AI drawer: Chat mode and
/// Agent mode share one `Vec<ChatItem>` and differ only in the tools
/// advertised (none in Chat mode) and the system prompt. When a request goes
/// out with no tools advertised, [`degrade_tool_history`] flattens any tool
/// items into plain text echoes first.
#[derive(Debug, Clone)]
pub enum ChatItem {
    Text(ChatMessage),
    /// Assistant turn carrying tool invocations alongside (or instead of) text.
    AssistantToolUse {
        text: String,
        tool_calls: Vec<ToolCall>,
    },
    /// Results for the tool calls of the immediately preceding assistant turn.
    ToolResults {
        results: Vec<ToolResult>,
    },
}

/// Cap per echoed argument payload when degrading (write/edit arguments can
/// carry whole file bodies — the echo must stay a summary, not a re-upload).
pub const MAX_DEGRADE_ARGS_CHARS: usize = 300;
/// Cap per echoed tool result when degrading.
pub const MAX_DEGRADE_RESULT_CHARS: usize = 2000;

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}… [truncated]")
}

/// Flatten tool-carrying history into plain messages for a request that
/// advertises NO tools.
///
/// Both backends route their empty-tools bodies through here: Anthropic
/// rejects `tool_use`/`tool_result` blocks outright without a `tools` param,
/// and OpenAI-compatible servers vary in how they handle `role:"tool"`
/// messages with no advertised tools. `AssistantToolUse` becomes an assistant
/// text echo listing each call (`[tool call] name(arguments)`), `ToolResults`
/// becomes a user text echo of the results; adjacent same-role messages are
/// coalesced with a blank line so strict alternation validators stay happy. A
/// history without tool items passes through unchanged (modulo that
/// coalescing).
pub fn degrade_tool_history(items: &[ChatItem]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    let push = |m: ChatMessage, out: &mut Vec<ChatMessage>| {
        if let Some(last) = out.last_mut() {
            if last.role == m.role {
                last.content.push_str("\n\n");
                last.content.push_str(&m.content);
                return;
            }
        }
        out.push(m);
    };
    for item in items {
        match item {
            ChatItem::Text(m) => push(m.clone(), &mut out),
            ChatItem::AssistantToolUse { text, tool_calls } => {
                let mut content = text.clone();
                for c in tool_calls {
                    let args = truncate_chars(&c.arguments_json, MAX_DEGRADE_ARGS_CHARS);
                    let line = format!("[tool call] {}({})", c.name, args);
                    if content.is_empty() {
                        content = line;
                    } else {
                        content.push('\n');
                        content.push_str(&line);
                    }
                }
                if content.is_empty() {
                    content = "[assistant turn]".to_string();
                }
                push(ChatMessage::assistant(content), &mut out);
            }
            ChatItem::ToolResults { results } => {
                let mut content = String::from("[tool results]");
                for r in results {
                    let body = truncate_chars(&r.content, MAX_DEGRADE_RESULT_CHARS);
                    content.push_str(&format!("\n- {}: {}", r.call_id, body));
                }
                push(ChatMessage::user(content), &mut out);
            }
        }
    }
    out
}

/// Cap on the wire history sent with one request. When the history grows
/// past it, whole turn groups are dropped from the head — never splitting an
/// `AssistantToolUse` from its following `ToolResults` (both backends require
/// the pair to stay intact). The display transcript (`AgentRunState.entries`)
/// is unaffected and keeps everything.
pub const MAX_HISTORY_ITEMS: usize = 160;

/// Trim wire history to at most `max` items by dropping complete turn groups
/// from the head. A group is either a standalone text message or an
/// `AssistantToolUse` together with its `ToolResults`; the cut point is
/// advanced past any `ToolResults` that would otherwise be orphaned.
pub fn trim_history(items: &[ChatItem], max: usize) -> Vec<ChatItem> {
    if items.len() <= max {
        return items.to_vec();
    }
    let mut keep_from = items.len() - max;
    while keep_from < items.len() && matches!(items[keep_from], ChatItem::ToolResults { .. }) {
        keep_from += 1;
    }
    items[keep_from..].to_vec()
}

/// What one streamed agent turn produced.
#[derive(Debug, Clone, Default)]
pub struct TurnOutcome {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_config_default_is_openai_no_key() {
        let c = LlmConfig::default();
        assert_eq!(c.backend, LlmBackend::OpenAiCompatible);
        assert!(c.base_url.is_empty());
        assert!(c.model.is_empty());
        assert!(!c.has_api_key);
    }

    #[test]
    fn backend_serde_roundtrips() {
        for b in [LlmBackend::OpenAiCompatible, LlmBackend::Anthropic] {
            let json = serde_json::to_string(&b).unwrap();
            let back: LlmBackend = serde_json::from_str(&json).unwrap();
            assert_eq!(back, b);
        }
    }

    #[test]
    fn llm_config_serde_ignores_missing_fields() {
        // Old settings.json without llm → default.
        let cfg: LlmConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.backend, LlmBackend::OpenAiCompatible);
        assert!(!cfg.has_api_key);
    }

    fn call(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments_json: args.to_string(),
        }
    }

    #[test]
    fn trim_history_keeps_short_history_verbatim() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("hi")),
            ChatItem::Text(ChatMessage::assistant("hello")),
        ];
        let out = trim_history(&items, MAX_HISTORY_ITEMS);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn trim_history_drops_whole_groups_from_the_head() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("old1")),
            ChatItem::Text(ChatMessage::assistant("old2")),
            ChatItem::Text(ChatMessage::user("old3")),
            ChatItem::Text(ChatMessage::assistant("keep1")),
            ChatItem::Text(ChatMessage::user("keep2")),
        ];
        let out = trim_history(&items, 2);
        assert_eq!(out.len(), 2);
        let texts: Vec<String> = out
            .iter()
            .map(|i| match i {
                ChatItem::Text(m) => m.content.clone(),
                _ => panic!("plain history must stay plain"),
            })
            .collect();
        assert_eq!(texts, ["keep1", "keep2"], "head must go, tail must stay");
    }

    #[test]
    fn trim_history_never_orphans_a_tool_result() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("first")),
            ChatItem::AssistantToolUse {
                text: "checking".into(),
                tool_calls: vec![call("c1", "read_file", "{}")],
            },
            ChatItem::ToolResults {
                results: vec![ToolResult {
                    call_id: "c1".into(),
                    content: "body".into(),
                }],
            },
            ChatItem::Text(ChatMessage::assistant("done")),
        ];
        // A naive cut at index 2 would keep the ToolResults without its
        // AssistantToolUse; the cut must advance past the pair instead.
        let out = trim_history(&items, 2);
        assert!(out.len() <= 2);
        assert!(
            !matches!(out[0], ChatItem::ToolResults { .. }),
            "trimmed history must never open with an orphan ToolResults"
        );
        // The tail message is what survived.
        let last = out.last().unwrap();
        assert!(matches!(last, ChatItem::Text(_)));
    }

    #[test]
    fn trim_history_at_exact_cap_is_unchanged() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("a")),
            ChatItem::AssistantToolUse {
                text: String::new(),
                tool_calls: vec![],
            },
            ChatItem::ToolResults { results: vec![] },
            ChatItem::Text(ChatMessage::assistant("b")),
        ];
        assert_eq!(trim_history(&items, 4).len(), 4);
    }

    #[test]
    fn degrade_passes_plain_history_through() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("hi")),
            ChatItem::Text(ChatMessage::assistant("hello")),
        ];
        let out = degrade_tool_history(&items);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], ChatMessage::user("hi"));
        assert_eq!(out[1], ChatMessage::assistant("hello"));
    }

    #[test]
    fn degrade_echoes_tool_turns_as_text() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("read it")),
            ChatItem::AssistantToolUse {
                text: "checking".to_string(),
                tool_calls: vec![call("c1", "read_file", "{\"path\":\"/a\"}")],
            },
            ChatItem::ToolResults {
                results: vec![crate::llm::types::ToolResult {
                    call_id: "c1".to_string(),
                    content: "file body".to_string(),
                }],
            },
            ChatItem::AssistantToolUse {
                text: String::new(),
                tool_calls: vec![call("c2", "list_dir", "{}")],
            },
        ];
        let out = degrade_tool_history(&items);
        assert_eq!(out.len(), 4);
        assert_eq!(out[1].role, ChatRole::Assistant);
        assert!(out[1].content.starts_with("checking"));
        assert!(out[1]
            .content
            .contains("[tool call] read_file({\"path\":\"/a\"})"));
        assert_eq!(out[2].role, ChatRole::User);
        assert!(out[2].content.starts_with("[tool results]"));
        assert!(out[2].content.contains("- c1: file body"));
        assert_eq!(out[3].role, ChatRole::Assistant);
        assert_eq!(out[3].content, "[tool call] list_dir({})");
    }

    #[test]
    fn degrade_caps_argument_and_result_payloads() {
        let big_args = "x".repeat(1000);
        let big_result = "y".repeat(5000);
        let items = vec![
            ChatItem::AssistantToolUse {
                text: String::new(),
                tool_calls: vec![call("c1", "write_file", &big_args)],
            },
            ChatItem::ToolResults {
                results: vec![crate::llm::types::ToolResult {
                    call_id: "c1".to_string(),
                    content: big_result,
                }],
            },
        ];
        let out = degrade_tool_history(&items);
        let args_echo = &out[0].content;
        let result_echo = &out[1].content;
        assert!(
            args_echo.chars().count() < MAX_DEGRADE_ARGS_CHARS + 40,
            "argument echo not capped: {} chars",
            args_echo.chars().count()
        );
        assert!(args_echo.contains("[truncated]"));
        assert!(
            result_echo.chars().count() < MAX_DEGRADE_RESULT_CHARS + 40,
            "result echo not capped: {} chars",
            result_echo.chars().count()
        );
        assert!(result_echo.contains("[truncated]"));
    }

    #[test]
    fn degrade_coalesces_adjacent_same_role_messages() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("one")),
            ChatItem::ToolResults {
                results: vec![crate::llm::types::ToolResult {
                    call_id: "c1".to_string(),
                    content: "ok".to_string(),
                }],
            },
        ];
        let out = degrade_tool_history(&items);
        // user + user(tool-results echo) → one merged user message.
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].role, ChatRole::User);
        assert!(out[0].content.starts_with("one\n\n[tool results]"));
    }
}
