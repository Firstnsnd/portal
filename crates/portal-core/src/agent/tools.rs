//! # Agent tools
//!
//! The file set (`list_dir`, `read_file`, `write_file`, `edit_file`) plus the
//! session-control set (`list_sessions`, `switch_tab`, `close_tab`,
//! `run_command`, `new_tab`, `connect_host`, `split_pane`), the knowledge
//! set (`save_memory`, `forget_memory`) and the skills set (`run_skill`).
//! This module owns
//! the tool JSON Schemas, strict argument parsing, and the pure
//! planning/verification logic for write-class calls. Execution and approval
//! orchestration live in [`super::runner`].

use crate::llm::types::{ToolCall, ToolSpec};

use super::memory::MAX_ENTRY_CHARS;
use super::session::SplitArg;
use super::store::FileStore;
use super::types::Scope;

/// `read_file` tool results are capped before they go back into the model
/// context (the full file still reaches `edit_file` planning via the store).
pub const MAX_TOOL_RESULT_CHARS: usize = 40_000;
/// Directory listings are capped the same way.
pub const MAX_LIST_ENTRIES: usize = 500;

pub const TOOL_LIST_DIR: &str = "list_dir";
pub const TOOL_READ_FILE: &str = "read_file";
pub const TOOL_WRITE_FILE: &str = "write_file";
pub const TOOL_EDIT_FILE: &str = "edit_file";
pub const TOOL_LIST_SESSIONS: &str = "list_sessions";
pub const TOOL_SWITCH_TAB: &str = "switch_tab";
pub const TOOL_CLOSE_TAB: &str = "close_tab";
pub const TOOL_RUN_COMMAND: &str = "run_command";
pub const TOOL_NEW_TAB: &str = "new_tab";
pub const TOOL_CONNECT_HOST: &str = "connect_host";
pub const TOOL_SPLIT_PANE: &str = "split_pane";
pub const TOOL_RECONNECT_PANE: &str = "reconnect_pane";
pub const TOOL_SAVE_MEMORY: &str = "save_memory";
pub const TOOL_FORGET_MEMORY: &str = "forget_memory";
pub const TOOL_RUN_SKILL: &str = "run_skill";
pub const TOOL_LOAD_SKILL: &str = "load_skill";

/// True for the four filesystem tools. The transcript groups a run of
/// consecutive file operations into one bubble regardless of direction —
/// reads and listings render alongside the writes they fed.
pub fn is_file_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_LIST_DIR | TOOL_READ_FILE | TOOL_WRITE_FILE | TOOL_EDIT_FILE
    )
}

/// True for the cross-conversation knowledge tools. Capabilities filtering
/// uses this to strip the memory tools from prompts when the store is
/// disabled for the turn, and the runner routes them before any
/// filesystem scope/store resolution (they touch neither filesystem).
pub fn is_memory_tool(name: &str) -> bool {
    matches!(name, TOOL_SAVE_MEMORY | TOOL_FORGET_MEMORY)
}

/// True for the skills tool. Capabilities filtering uses this to strip
/// `run_skill` from prompts when the snippet library is disabled for the
/// turn (`AgentContext.skills` empty).
pub fn is_skill_tool(name: &str) -> bool {
    name == TOOL_RUN_SKILL
}

/// True for the file-skills tool. Capabilities filtering strips
/// `load_skill` when `AgentContext.file_skills` is `None` (skills switch
/// off), and the runner strips it again when a scan found no files at all.
pub fn is_file_skill_tool(name: &str) -> bool {
    name == TOOL_LOAD_SKILL
}

/// What kind of user approval a tool call needs before it executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalNeed {
    /// Read-only, or a pure view change: run immediately.
    None,
    /// A file write gated by the session's `auto_apply` switch (default
    /// OFF: every write asks).
    FileAuto,
    /// Always requires the user's explicit modal confirmation, regardless
    /// of `auto_apply` — every session mutation and, above all,
    /// `run_command` (hard safety rule: the AI must never execute a
    /// terminal command without a human confirmation).
    Always,
}

fn scope_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "string",
        "enum": ["local", "remote"],
        "description": "Which filesystem to act on: the local machine or the focused session's \
                        remote host. OPTIONAL — omitted (the default) acts on the focused \
                        session's host; pass a value only to explicitly cross over."
    })
}

fn path_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "string",
        "description": "Absolute path of the target."
    })
}

fn tab_id_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "integer",
        "description": "Stable tab id from list_sessions. Never guess or invent ids."
    })
}

fn session_id_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "integer",
        "description": "Stable session id from list_sessions. Never guess or invent ids."
    })
}

/// The advertised tool definitions for the agent.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: TOOL_LIST_DIR.into(),
            description: "List a directory's entries (name, type, size). Use it to discover \
                          files before reading them."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "scope": scope_schema(),
                    "path": path_schema(),
                },
                "required": ["path"],
            }),
        },
        ToolSpec {
            name: TOOL_READ_FILE.into(),
            description: "Read a text file's content (UTF-8; up to a few MB). Read the current \
                          content before proposing any edit."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "scope": scope_schema(),
                    "path": path_schema(),
                },
                "required": ["path"],
            }),
        },
        ToolSpec {
            name: TOOL_WRITE_FILE.into(),
            description: "Create a new file or fully overwrite an existing one with `content`. \
                          The user must approve every write, so prefer edit_file for small \
                          changes to existing files."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "scope": scope_schema(),
                    "path": path_schema(),
                    "content": {"type": "string", "description": "The complete new file content."},
                },
                "required": ["path", "content"],
            }),
        },
        ToolSpec {
            name: TOOL_EDIT_FILE.into(),
            description: "Replace exactly one occurrence of `old_string` in a file with \
                          `new_string`. `old_string` must match the file content exactly and \
                          uniquely (include enough surrounding lines to be unambiguous). \
                          Never leave it empty; use write_file to create files."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "scope": scope_schema(),
                    "path": path_schema(),
                    "old_string": {"type": "string", "description": "Exact text to replace."},
                    "new_string": {"type": "string", "description": "Replacement text ('' deletes)."},
                },
                "required": ["path", "old_string", "new_string"],
            }),
        },
        ToolSpec {
            name: TOOL_LIST_SESSIONS.into(),
            description: "List the terminal tabs and sessions of the current window with their \
                          stable ids, titles, states, hosts and working directories. Call this \
                          whenever you need fresh session ids or suspect your ids are stale."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {},
                "required": [],
            }),
        },
        ToolSpec {
            name: TOOL_SWITCH_TAB.into(),
            description: "Make another tab the active tab of the window (a pure view change; \
                          the user sees it immediately)."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "tab_id": tab_id_schema(),
                },
                "required": ["tab_id"],
            }),
        },
        ToolSpec {
            name: TOOL_CLOSE_TAB.into(),
            description: "Close a terminal tab (its sessions are shut down). The user must \
                          approve this first; the last tab of a window cannot be closed."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "tab_id": tab_id_schema(),
                },
                "required": ["tab_id"],
            }),
        },
        ToolSpec {
            name: TOOL_RUN_COMMAND.into(),
            description: "Type a shell command into a terminal session and capture its output. \
                          The user ALWAYS gets a confirmation dialog showing the target \
                          session and the exact command before it runs — never assume it \
                          executed; act on the result you receive. Targets the focused \
                          session of the active tab when session_id is omitted. Only one \
                          session is targeted, even if the user has broadcast typing on."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string",
                        "description": "The shell command line to run in the session's terminal."},
                    "session_id": session_id_schema(),
                },
                "required": ["command"],
            }),
        },
        ToolSpec {
            name: TOOL_NEW_TAB.into(),
            description: "Open a new local terminal tab, optionally in a given absolute \
                          working directory. The user must approve this first; an \
                          inaccessible directory is refused."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "cwd": {"type": "string",
                        "description": "Optional absolute directory to open the tab in."},
                },
                "required": [],
            }),
        },
        ToolSpec {
            name: TOOL_CONNECT_HOST.into(),
            description: "Open a tab connected to one of the user's configured saved hosts. \
                          `name` must match a configured host entry name EXACTLY — raw \
                          hostnames, IPs or credentials are not accepted. The user must \
                          approve this first; protected hosts additionally ask the owner \
                          to verify before the tab appears."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string",
                        "description": "Exact name of a configured host entry."},
                },
                "required": ["name"],
            }),
        },
        ToolSpec {
            name: TOOL_SPLIT_PANE.into(),
            description: "Split a tab's focused terminal pane in two. The user must approve \
                          this first."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "tab_id": {
                        "type": "integer",
                        "description": "Optional tab id; omit to split the active tab's pane."
                    },
                    "direction": {
                        "type": "string",
                        "enum": ["horizontal", "vertical"],
                        "description": "Split direction; defaults to horizontal."
                    },
                },
                "required": [],
            }),
        },
        ToolSpec {
            name: TOOL_RECONNECT_PANE.into(),
            description: "Re-dial a disconnected remote (SSH) session with its saved host \
                          config — no credentials are collected from the model. File tools \
                          on that host fail until the session reconnects. The user must \
                          approve this first; protected hosts additionally ask the owner \
                          to verify. Refused for sessions that are already connected or \
                          still connecting."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "session_id": session_id_schema(),
                },
                "required": [],
            }),
        },
        ToolSpec {
            name: TOOL_SAVE_MEMORY.into(),
            description: "Save one piece of cross-conversation knowledge the user asked you \
                          to remember (their constraints, project facts — NOT secrets). \
                          Portal refuses obvious credentials, and the user confirms every \
                          save in a dialog, but self-censor too: describe a secret's role \
                          instead of pasting its value. One fact per call, phrased as a \
                          standalone sentence. scope: \"global\" (default) applies in all \
                          sessions; \"host\" or \"dir\" binds the entry to the current \
                          session's host or working directory — pass `value` with your own \
                          host/dir to override the current session's."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string",
                        "description": "The fact, one standalone sentence (max 500 chars)."},
                    "scope": {
                        "type": "string",
                        "enum": ["global", "host", "dir"],
                        "description": "Optional. Defaults to \"global\"."
                    },
                    "value": {"type": "string",
                        "description": "Only for scope host/dir: the host or directory to \
                                        bind to. Omit to use the CURRENT session's host/cwd."},
                },
                "required": ["text"],
            }),
        },
        ToolSpec {
            name: TOOL_FORGET_MEMORY.into(),
            description: "Remove one saved knowledge entry. Identify it EITHER by its id \
                          from the Memory block in your system prompt, OR by a snippet of \
                          its text — never both. With a text snippet, the match must be \
                          unique; if several entries match you get their ids back to pick \
                          from. The user confirms every removal."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer",
                        "description": "Entry id from the Memory block."},
                    "text": {"type": "string",
                        "description": "Unique snippet of the entry text instead of an id."},
                },
                "required": [],
            }),
        },
        ToolSpec {
            name: TOOL_RUN_SKILL.into(),
            description: "Run one of the user's saved skills (snippets) by name from the \
                          Skills block in your system prompt. `name` must match a listed \
                          skill; `params` fills the skill's {{placeholders}}. The user \
                          ALWAYS gets a confirmation dialog showing the fully expanded \
                          command before it runs — never assume it executed; act on the \
                          result you receive. Targets the focused session only, even if \
                          the user has broadcast typing on."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string",
                        "description": "Exact name of a skill from the Skills block."},
                    "params": {"type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Optional. Values for the skill's {{placeholders}}, \
                                        keyed by the parameter names listed in the Skills \
                                        block."},
                },
                "required": ["name"],
            }),
        },
        ToolSpec {
            name: TOOL_LOAD_SKILL.into(),
            description: "Load the full instructions of one file-based skill by name from the \
                          File skills block in your system prompt. `name` must match a listed \
                          skill exactly. The user ALWAYS gets a confirmation dialog before the \
                          instructions are loaded; they arrive as this tool's result — work \
                          through them with the other tools, and every command or file change \
                          inside a skill still asks for its own approval. Loading a skill \
                          executes nothing by itself."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string",
                        "description": "Exact name of a skill from the File skills block."},
                },
                "required": ["name"],
            }),
        },
    ]
}

/// A parsed, validated tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolRequest {
    ListDir {
        scope: Option<Scope>,
        path: String,
    },
    ReadFile {
        scope: Option<Scope>,
        path: String,
    },
    WriteFile {
        scope: Option<Scope>,
        path: String,
        content: String,
    },
    EditFile {
        scope: Option<Scope>,
        path: String,
        old_string: String,
        new_string: String,
    },
    ListSessions,
    SwitchTab {
        tab_id: u64,
    },
    CloseTab {
        tab_id: u64,
    },
    RunCommand {
        session_id: Option<u64>,
        command: String,
    },
    NewTab {
        cwd: Option<String>,
    },
    ConnectHost {
        name: String,
    },
    SplitPane {
        tab_id: Option<u64>,
        direction: Option<SplitArg>,
    },
    ReconnectPane {
        session_id: Option<u64>,
    },
    SaveMemory {
        text: String,
        /// Raw scope word from the call (`global`/`host`/`dir`); `None`
        /// means global. Resolved against the run's host/cwd by the
        /// runner, which can bind "current session" semantics that parsing
        /// cannot know.
        scope: Option<String>,
        /// Explicit host/dir binding when the model did not want the
        /// current session's.
        value: Option<String>,
    },
    ForgetMemory {
        /// Exactly one of `id`/`text` is `Some` (parse enforces it).
        id: Option<u64>,
        text: Option<String>,
    },
    RunSkill {
        name: String,
        /// Values for the skill's `{{placeholders}}`. Skill existence and
        /// parameter coverage are checked by the runner at resolution time
        /// (parsing cannot see the snippet list).
        params: std::collections::BTreeMap<String, String>,
    },
    LoadSkill {
        /// Name from the File-skills roster. Existence is checked by the
        /// runner at resolution time (parsing cannot see the scan).
        name: String,
    },
}

impl ToolRequest {
    pub fn name(&self) -> &'static str {
        match self {
            ToolRequest::ListDir { .. } => TOOL_LIST_DIR,
            ToolRequest::ReadFile { .. } => TOOL_READ_FILE,
            ToolRequest::WriteFile { .. } => TOOL_WRITE_FILE,
            ToolRequest::EditFile { .. } => TOOL_EDIT_FILE,
            ToolRequest::ListSessions => TOOL_LIST_SESSIONS,
            ToolRequest::SwitchTab { .. } => TOOL_SWITCH_TAB,
            ToolRequest::CloseTab { .. } => TOOL_CLOSE_TAB,
            ToolRequest::RunCommand { .. } => TOOL_RUN_COMMAND,
            ToolRequest::NewTab { .. } => TOOL_NEW_TAB,
            ToolRequest::ConnectHost { .. } => TOOL_CONNECT_HOST,
            ToolRequest::SplitPane { .. } => TOOL_SPLIT_PANE,
            ToolRequest::ReconnectPane { .. } => TOOL_RECONNECT_PANE,
            ToolRequest::SaveMemory { .. } => TOOL_SAVE_MEMORY,
            ToolRequest::ForgetMemory { .. } => TOOL_FORGET_MEMORY,
            ToolRequest::RunSkill { .. } => TOOL_RUN_SKILL,
            ToolRequest::LoadSkill { .. } => TOOL_LOAD_SKILL,
        }
    }

    /// Filesystem scope for transcript cards — `None` when the model
    /// omitted it (the run's default scope resolves it for execution and
    /// cards show the RESOLVED scope, see the runner) or for the session
    /// tools, which act on the window's session list, not a filesystem.
    pub fn scope(&self) -> Option<Scope> {
        match self {
            ToolRequest::ListDir { scope, .. }
            | ToolRequest::ReadFile { scope, .. }
            | ToolRequest::WriteFile { scope, .. }
            | ToolRequest::EditFile { scope, .. } => *scope,
            _ => None,
        }
    }

    /// Primary target display for transcript cards: the path for file
    /// tools, a compact human-readable target for the session tools.
    pub fn target_label(&self) -> String {
        match self {
            ToolRequest::ListDir { path, .. }
            | ToolRequest::ReadFile { path, .. }
            | ToolRequest::WriteFile { path, .. }
            | ToolRequest::EditFile { path, .. } => path.clone(),
            ToolRequest::ListSessions => "this window's sessions".to_string(),
            ToolRequest::SwitchTab { tab_id } | ToolRequest::CloseTab { tab_id } => {
                format!("tab {tab_id}")
            }
            ToolRequest::RunCommand { session_id, .. } => match session_id {
                Some(id) => format!("session {id}"),
                None => "focused session".to_string(),
            },
            ToolRequest::NewTab { cwd: Some(c) } => c.clone(),
            ToolRequest::NewTab { .. } => "new tab".to_string(),
            ToolRequest::ConnectHost { name } => name.clone(),
            ToolRequest::SplitPane { tab_id, direction } => format!(
                "{} pane{}",
                match tab_id {
                    Some(t) => format!("tab {t}"),
                    None => "active tab".to_string(),
                },
                match direction {
                    Some(SplitArg::Vertical) => ", vertical",
                    _ => ", horizontal",
                },
            ),
            ToolRequest::ReconnectPane { session_id } => match session_id {
                Some(id) => format!("session {id}"),
                None => "focused session".to_string(),
            },
            ToolRequest::SaveMemory { .. } | ToolRequest::ForgetMemory { .. } => {
                "memory".to_string()
            }
            ToolRequest::RunSkill { name, .. } | ToolRequest::LoadSkill { name } => {
                format!("skill \"{name}\"")
            }
        }
    }

    /// True when the call changes the filesystem and needs approval.
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            ToolRequest::WriteFile { .. } | ToolRequest::EditFile { .. }
        )
    }

    /// What kind of approval this call needs (see [`ApprovalNeed`]). The
    /// runner routes on this; `auto_apply` only ever skips [`ApprovalNeed::
    /// FileAuto`] gates, never [`ApprovalNeed::Always`] ones.
    pub fn approval(&self) -> ApprovalNeed {
        match self {
            ToolRequest::ListDir { .. }
            | ToolRequest::ReadFile { .. }
            | ToolRequest::ListSessions
            | ToolRequest::SwitchTab { .. } => ApprovalNeed::None,
            ToolRequest::WriteFile { .. } | ToolRequest::EditFile { .. } => ApprovalNeed::FileAuto,
            ToolRequest::CloseTab { .. }
            | ToolRequest::RunCommand { .. }
            | ToolRequest::NewTab { .. }
            | ToolRequest::ConnectHost { .. }
            | ToolRequest::SplitPane { .. }
            | ToolRequest::ReconnectPane { .. }
            | ToolRequest::SaveMemory { .. }
            | ToolRequest::ForgetMemory { .. }
            | ToolRequest::RunSkill { .. }
            | ToolRequest::LoadSkill { .. } => ApprovalNeed::Always,
        }
    }
}

/// Strictly parse a model-issued tool call into a [`ToolRequest`].
///
/// Every deviation (bad JSON, missing/wrong-typed field, unknown scope,
/// empty `old_string`/`command`) becomes an `Err` that the loop feeds back
/// as the tool's error result so the model can correct itself.
pub fn parse_tool_call(call: &ToolCall) -> Result<ToolRequest, String> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments_json)
        .map_err(|e| format!("invalid arguments JSON: {e}"))?;
    let obj = args
        .as_object()
        .ok_or_else(|| "arguments must be a JSON object".to_string())?;

    // Session tools first: no filesystem scope, different argument shapes.
    match call.name.as_str() {
        TOOL_LIST_SESSIONS => return Ok(ToolRequest::ListSessions),
        TOOL_SWITCH_TAB => {
            return Ok(ToolRequest::SwitchTab {
                tab_id: u64_arg(obj, "tab_id")?,
            })
        }
        TOOL_CLOSE_TAB => {
            return Ok(ToolRequest::CloseTab {
                tab_id: u64_arg(obj, "tab_id")?,
            })
        }
        TOOL_RUN_COMMAND => {
            let command = string_arg(obj, "command")?;
            if command.trim().is_empty() {
                return Err("command must not be empty".to_string());
            }
            return Ok(ToolRequest::RunCommand {
                session_id: opt_u64_arg(obj, "session_id")?,
                command,
            });
        }
        TOOL_RUN_SKILL => {
            let name = string_arg(obj, "name")?;
            if name.trim().is_empty() {
                return Err(
                    "name must not be empty; it must match a skill from the Skills block"
                        .to_string(),
                );
            }
            let mut params = std::collections::BTreeMap::<String, String>::new();
            match obj.get("params") {
                None | Some(serde_json::Value::Null) => {}
                Some(serde_json::Value::Object(entries)) => {
                    for (key, value) in entries {
                        match value {
                            // An explicit null is treated as "no value".
                            serde_json::Value::Null => {}
                            serde_json::Value::String(s) => {
                                params.insert(key.clone(), s.clone());
                            }
                            other => {
                                return Err(format!("params.{key:?} must be a string, got {other}"))
                            }
                        }
                    }
                }
                Some(other) => {
                    return Err(format!(
                        "argument \"params\" must be an object, got {other}"
                    ))
                }
            }
            return Ok(ToolRequest::RunSkill { name, params });
        }
        TOOL_LOAD_SKILL => {
            let name = string_arg(obj, "name")?;
            if name.trim().is_empty() {
                return Err(
                    "name must not be empty; it must match a skill from the File \
                            skills block"
                        .to_string(),
                );
            }
            return Ok(ToolRequest::LoadSkill { name });
        }
        TOOL_NEW_TAB => {
            return Ok(ToolRequest::NewTab {
                cwd: opt_string_arg(obj, "cwd")?,
            })
        }
        TOOL_CONNECT_HOST => {
            let name = string_arg(obj, "name")?;
            if name.trim().is_empty() {
                return Err(
                    "name must not be empty; it must match a configured host entry exactly"
                        .to_string(),
                );
            }
            return Ok(ToolRequest::ConnectHost { name });
        }
        TOOL_SPLIT_PANE => {
            let direction = match opt_string_arg(obj, "direction")? {
                None => None,
                Some(d) => match d.trim().to_ascii_lowercase().as_str() {
                    "h" | "hor" | "horizontal" => Some(SplitArg::Horizontal),
                    "v" | "ver" | "vert" | "vertical" => Some(SplitArg::Vertical),
                    other => {
                        return Err(format!(
                            "unknown direction {other:?} (expected \"horizontal\" or \"vertical\")"
                        ))
                    }
                },
            };
            return Ok(ToolRequest::SplitPane {
                tab_id: opt_u64_arg(obj, "tab_id")?,
                direction,
            });
        }
        TOOL_RECONNECT_PANE => {
            return Ok(ToolRequest::ReconnectPane {
                session_id: opt_u64_arg(obj, "session_id")?,
            })
        }
        TOOL_SAVE_MEMORY => {
            let text = string_arg(obj, "text")?;
            if text.trim().is_empty() {
                return Err("text must not be empty".to_string());
            }
            if text.chars().count() > MAX_ENTRY_CHARS {
                return Err(format!("text must be at most {MAX_ENTRY_CHARS} characters"));
            }
            let scope = match opt_string_arg(obj, "scope")? {
                None => None,
                Some(s) => {
                    let lowered = s.trim().to_ascii_lowercase();
                    if lowered != "global" && lowered != "host" && lowered != "dir" {
                        return Err(format!(
                            "unknown scope {s:?} (expected \"global\", \"host\" or \"dir\")"
                        ));
                    }
                    Some(lowered)
                }
            };
            let value = opt_string_arg(obj, "value")?;
            if matches!(scope.as_deref(), None | Some("global")) && value.is_some() {
                return Err(
                    "value is only valid with scope \"host\" or \"dir\"; global entries apply \
                     everywhere"
                        .to_string(),
                );
            }
            return Ok(ToolRequest::SaveMemory { text, scope, value });
        }
        TOOL_FORGET_MEMORY => {
            let id = opt_u64_arg(obj, "id")?;
            let text = opt_string_arg(obj, "text")?;
            if id.is_none() && text.is_none() {
                return Err(
                    "pass either an entry id or a snippet of its text to forget — never neither"
                        .to_string(),
                );
            }
            if id.is_some() && text.is_some() {
                return Err(
                    "pass either an entry id or a snippet of its text — never both; pick one"
                        .to_string(),
                );
            }
            return Ok(ToolRequest::ForgetMemory { id, text });
        }
        // File tools fall through to the scope/path parsing below.
        TOOL_LIST_DIR | TOOL_READ_FILE | TOOL_WRITE_FILE | TOOL_EDIT_FILE => {}
        other => return Err(format!("unknown tool {other:?}")),
    }

    // scope is OPTIONAL: omitted means "the focused session's host" and the
    // runner resolves it against the run's default scope. A present-but-
    // invalid value still fails loudly.
    let scope = match obj.get("scope") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(Scope::parse(s).ok_or_else(|| {
            format!(
                "unknown scope {s:?} (expected {:?} or {:?})",
                Scope::Local.as_str(),
                Scope::Remote.as_str()
            )
        })?),
        Some(other) => return Err(format!("argument \"scope\" must be a string, got {other}")),
    };
    let path = string_arg(obj, "path")?;

    match call.name.as_str() {
        TOOL_LIST_DIR => Ok(ToolRequest::ListDir { scope, path }),
        TOOL_READ_FILE => Ok(ToolRequest::ReadFile { scope, path }),
        TOOL_WRITE_FILE => Ok(ToolRequest::WriteFile {
            scope,
            path,
            content: string_arg(obj, "content")?,
        }),
        TOOL_EDIT_FILE => {
            let old_string = string_arg(obj, "old_string")?;
            if old_string.is_empty() {
                return Err(
                    "old_string must not be empty; use write_file to create files".to_string(),
                );
            }
            Ok(ToolRequest::EditFile {
                scope,
                path,
                old_string,
                new_string: string_arg(obj, "new_string")?,
            })
        }
        _ => unreachable!("name matched above"),
    }
}

fn string_arg(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<String, String> {
    match obj.get(key) {
        Some(serde_json::Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(format!("argument {key:?} must be a string, got {other}")),
        None => Err(format!("missing required argument {key:?}")),
    }
}

/// Optional string argument: absent or JSON null → `None`.
fn opt_string_arg(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(format!("argument {key:?} must be a string, got {other}")),
    }
}

/// Optional integer argument: absent or JSON null → `None`; JSON number or
/// numeric string (models often quote ids) → `Some`.
fn opt_u64_arg(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("argument {key:?} must be a non-negative integer, got {n}")),
        Some(serde_json::Value::String(s)) => s
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("argument {key:?} must be an integer, got {s:?}")),
        Some(other) => Err(format!("argument {key:?} must be an integer, got {other}")),
    }
}

/// Required integer argument.
fn u64_arg(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<u64, String> {
    match opt_u64_arg(obj, key)? {
        Some(v) => Ok(v),
        None => Err(format!("missing required argument {key:?}")),
    }
}

/// A planned filesystem change: verified before → after content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedChange {
    pub path: String,
    pub before: String,
    pub after: String,
}

/// Verify that `old` matches the current content exactly once and return the
/// replaced result. The error messages are phrased so the model can recover
/// from them (re-read, widen context, …).
pub fn plan_edit(current: &str, old: &str, new: &str) -> Result<String, String> {
    let count = current.matches(old).count();
    match count {
        0 => Err(
            "old_string was not found in the file. Re-read the file and retry with its exact \
             current content."
                .to_string(),
        ),
        1 => Ok(current.replacen(old, new, 1)),
        n => Err(format!(
            "old_string matched {n} locations in the file; it must match exactly one. Add more \
             surrounding lines to make it unique."
        )),
    }
}

/// Compute the before → after change a write-class call would make, against
/// the file's CURRENT content (fresh read, not what the model last saw).
pub fn prepare_change(store: &dyn FileStore, req: &ToolRequest) -> Result<PlannedChange, String> {
    match req {
        ToolRequest::WriteFile { path, content, .. } => {
            let before = store.read(path).unwrap_or_default();
            Ok(PlannedChange {
                path: path.clone(),
                before,
                after: content.clone(),
            })
        }
        ToolRequest::EditFile {
            path,
            old_string,
            new_string,
            ..
        } => {
            let before = store.read(path)?;
            let after = plan_edit(&before, old_string, new_string)?;
            Ok(PlannedChange {
                path: path.clone(),
                before,
                after,
            })
        }
        _ => Err("not a write-class tool call".to_string()),
    }
}

/// Format a directory listing as compact, model-readable text.
pub fn format_listing(entries: &[super::store::ListingEntry], path: &str) -> String {
    if entries.is_empty() {
        return format!("(empty directory: {path})");
    }
    let mut out = String::new();
    let shown = entries.len().min(MAX_LIST_ENTRIES);
    for e in &entries[..shown] {
        if e.is_dir {
            out.push_str(&format!("- {}/  (dir)\n", e.name));
        } else {
            let size = e.size.map(|s| format!(" ({s} bytes)")).unwrap_or_default();
            out.push_str(&format!("- {}{}\n", e.name, size));
        }
    }
    if entries.len() > shown {
        out.push_str(&format!(
            "[{} more entries not shown]\n",
            entries.len() - shown
        ));
    }
    out
}

/// Cap a tool result before it re-enters the model context.
pub fn cap_tool_result(content: String) -> String {
    if content.chars().count() <= MAX_TOOL_RESULT_CHARS {
        return content;
    }
    let head: String = content.chars().take(MAX_TOOL_RESULT_CHARS).collect();
    format!("{head}\n[... truncated: content exceeded {MAX_TOOL_RESULT_CHARS} characters ...]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::LocalStore;

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "t1".into(),
            name: name.into(),
            arguments_json: args.to_string(),
        }
    }

    #[test]
    fn schemas_are_well_formed() {
        let specs = tool_specs();
        assert_eq!(specs.len(), 16);
        for s in &specs {
            assert_eq!(s.parameters["type"], "object");
            assert!(s.parameters["required"].is_array());
            assert!(!s.description.is_empty());
        }
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "list_dir",
                "read_file",
                "write_file",
                "edit_file",
                "list_sessions",
                "switch_tab",
                "close_tab",
                "run_command",
                "new_tab",
                "connect_host",
                "split_pane",
                "reconnect_pane",
                "save_memory",
                "forget_memory",
                "run_skill",
                "load_skill",
            ]
        );
        // The session tools must tell the model that run_command always
        // needs a user confirmation — the model should never be surprised
        // by the modal.
        let run = specs.iter().find(|s| s.name == TOOL_RUN_COMMAND).unwrap();
        assert!(run.description.contains("confirmation"));
        // The memory tools must teach the model the gate exists so it
        // self-censors (describing a secret's role instead of its value).
        let save = specs.iter().find(|s| s.name == TOOL_SAVE_MEMORY).unwrap();
        assert!(save.description.contains("refuses"));
        // run_skill must teach the model the confirmation dialog exists and
        // that params come from the Skills block.
        let skill = specs.iter().find(|s| s.name == TOOL_RUN_SKILL).unwrap();
        assert!(skill.description.contains("confirmation"));
        assert!(skill.description.contains("Skills block"));
        // load_skill must teach the model the confirmation dialog exists,
        // where names come from, and that loading executes nothing.
        let load = specs.iter().find(|s| s.name == TOOL_LOAD_SKILL).unwrap();
        assert!(load.description.contains("confirmation"));
        assert!(load.description.contains("File skills block"));
        assert!(load.description.contains("executes nothing"));
    }

    #[test]
    fn parses_all_four_tools() {
        let r = parse_tool_call(&call(
            TOOL_LIST_DIR,
            serde_json::json!({"scope":"remote","path":"/etc"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::ListDir {
                scope: Some(Scope::Remote),
                path: "/etc".into()
            }
        );
        assert_eq!(r.name(), "list_dir");
        assert!(!r.is_write());

        let r = parse_tool_call(&call(
            TOOL_READ_FILE,
            serde_json::json!({"scope":"local","path":"/tmp/a"}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "/tmp/a");

        let r = parse_tool_call(&call(
            TOOL_WRITE_FILE,
            serde_json::json!({"scope":"local","path":"/tmp/a","content":"hi"}),
        ))
        .unwrap();
        assert!(r.is_write());

        let r = parse_tool_call(&call(
            TOOL_EDIT_FILE,
            serde_json::json!({"scope":"local","path":"/tmp/a","old_string":"hi","new_string":"ho"}),
        ))
        .unwrap();
        assert!(matches!(r, ToolRequest::EditFile { .. }));
    }

    #[test]
    fn scope_is_optional_and_defaults_to_none() {
        // Omitted scope means "the focused session's host" — the runner
        // resolves it against the run's default scope. Parsing must accept
        // the absence and a null alike, and still reject garbage.
        let r = parse_tool_call(&call(
            TOOL_WRITE_FILE,
            serde_json::json!({"path":"/tmp/a","content":"hi"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::WriteFile {
                scope: None,
                path: "/tmp/a".into(),
                content: "hi".into()
            }
        );
        assert_eq!(r.scope(), None);

        let r = parse_tool_call(&call(
            TOOL_LIST_DIR,
            serde_json::json!({"scope": serde_json::Value::Null, "path": "/etc"}),
        ))
        .unwrap();
        assert_eq!(r.scope(), None);

        let err = parse_tool_call(&call(
            TOOL_LIST_DIR,
            serde_json::json!({"scope":"cloud","path":"/etc"}),
        ))
        .unwrap_err();
        assert!(err.contains("unknown scope"), "got: {err}");
    }

    #[test]
    fn parses_the_session_tools() {
        let r = parse_tool_call(&call(TOOL_LIST_SESSIONS, serde_json::json!({}))).unwrap();
        assert_eq!(r, ToolRequest::ListSessions);
        assert_eq!(r.scope(), None, "session tools carry no filesystem scope");
        assert_eq!(r.approval(), ApprovalNeed::None);

        let r = parse_tool_call(&call(TOOL_SWITCH_TAB, serde_json::json!({"tab_id": 12}))).unwrap();
        assert_eq!(r, ToolRequest::SwitchTab { tab_id: 12 });
        // Models often emit ids as strings — accepted.
        let r =
            parse_tool_call(&call(TOOL_SWITCH_TAB, serde_json::json!({"tab_id": "34"}))).unwrap();
        assert_eq!(r, ToolRequest::SwitchTab { tab_id: 34 });

        let r = parse_tool_call(&call(TOOL_CLOSE_TAB, serde_json::json!({"tab_id": 5}))).unwrap();
        assert_eq!(r, ToolRequest::CloseTab { tab_id: 5 });

        let r = parse_tool_call(&call(
            TOOL_RUN_COMMAND,
            serde_json::json!({"command": "df -h", "session_id": 9}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::RunCommand {
                session_id: Some(9),
                command: "df -h".into()
            }
        );
        let r = parse_tool_call(&call(
            TOOL_RUN_COMMAND,
            serde_json::json!({"command": "df -h"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::RunCommand {
                session_id: None,
                command: "df -h".into()
            },
            "session_id omitted → focused session"
        );

        let r =
            parse_tool_call(&call(TOOL_NEW_TAB, serde_json::json!({"cwd": "/tmp/work"}))).unwrap();
        assert_eq!(
            r,
            ToolRequest::NewTab {
                cwd: Some("/tmp/work".into())
            }
        );
        let r = parse_tool_call(&call(TOOL_NEW_TAB, serde_json::json!({}))).unwrap();
        assert_eq!(r, ToolRequest::NewTab { cwd: None });

        let r = parse_tool_call(&call(
            TOOL_CONNECT_HOST,
            serde_json::json!({"name": "prod-01"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::ConnectHost {
                name: "prod-01".into()
            }
        );

        let r = parse_tool_call(&call(
            TOOL_SPLIT_PANE,
            serde_json::json!({"tab_id": 3, "direction": "vertical"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::SplitPane {
                tab_id: Some(3),
                direction: Some(SplitArg::Vertical)
            }
        );
        let r = parse_tool_call(&call(TOOL_SPLIT_PANE, serde_json::json!({}))).unwrap();
        assert_eq!(
            r,
            ToolRequest::SplitPane {
                tab_id: None,
                direction: None
            },
            "defaults: active tab, horizontal"
        );
    }

    #[test]
    fn session_tool_parse_errors_are_recoverable() {
        // Required ids.
        let e = parse_tool_call(&call(TOOL_SWITCH_TAB, serde_json::json!({}))).unwrap_err();
        assert!(e.contains("tab_id"), "got: {e}");
        // Wrong id type.
        let e = parse_tool_call(&call(TOOL_SWITCH_TAB, serde_json::json!({"tab_id": "abc"})))
            .unwrap_err();
        assert!(e.contains("tab_id"), "got: {e}");
        // Empty command.
        let e = parse_tool_call(&call(
            TOOL_RUN_COMMAND,
            serde_json::json!({"command": "   "}),
        ))
        .unwrap_err();
        assert!(e.contains("empty"), "got: {e}");
        // Missing command.
        let e = parse_tool_call(&call(TOOL_RUN_COMMAND, serde_json::json!({}))).unwrap_err();
        assert!(e.contains("command"), "got: {e}");
        // Missing host name / empty host name.
        let e = parse_tool_call(&call(TOOL_CONNECT_HOST, serde_json::json!({}))).unwrap_err();
        assert!(e.contains("name"), "got: {e}");
        let e = parse_tool_call(&call(TOOL_CONNECT_HOST, serde_json::json!({"name": " "})))
            .unwrap_err();
        assert!(e.contains("configured host"), "got: {e}");
        // Bad split direction.
        let e = parse_tool_call(&call(
            TOOL_SPLIT_PANE,
            serde_json::json!({"direction": "diagonal"}),
        ))
        .unwrap_err();
        assert!(e.contains("direction"), "got: {e}");
    }

    #[test]
    fn reconnect_pane_parses_with_and_without_session_id() {
        // Omitted id targets the focused session.
        let r = parse_tool_call(&call(TOOL_RECONNECT_PANE, serde_json::json!({}))).unwrap();
        assert_eq!(r, ToolRequest::ReconnectPane { session_id: None });
        assert_eq!(r.target_label(), "focused session");

        let r = parse_tool_call(&call(
            TOOL_RECONNECT_PANE,
            serde_json::json!({"session_id": 7}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::ReconnectPane {
                session_id: Some(7)
            }
        );
        assert_eq!(r.target_label(), "session 7");

        // Wrong id type fails loudly.
        let e = parse_tool_call(&call(
            TOOL_RECONNECT_PANE,
            serde_json::json!({"session_id": "abc"}),
        ))
        .unwrap_err();
        assert!(e.contains("session_id"), "got: {e}");
    }

    #[test]
    fn parse_save_memory_scope_variants() {
        // Omitted scope → None (runner treats it as global).
        let r = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "this project uses pnpm"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::SaveMemory {
                text: "this project uses pnpm".into(),
                scope: None,
                value: None,
            }
        );
        assert!(!r.is_write());
        assert_eq!(r.approval(), ApprovalNeed::Always);

        // Explicit global, case-insensitive.
        let r = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "fact", "scope": "GLOBAL"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::SaveMemory {
                text: "fact".into(),
                scope: Some("global".into()),
                value: None,
            }
        );

        // host/dir with an explicit binding value.
        let r = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "fact", "scope": "host", "value": "prod-01"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::SaveMemory {
                text: "fact".into(),
                scope: Some("host".into()),
                value: Some("prod-01".into()),
            }
        );

        // host/dir WITHOUT value is the documented "current session" form.
        let r = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "fact", "scope": "dir"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::SaveMemory {
                text: "fact".into(),
                scope: Some("dir".into()),
                value: None,
            }
        );

        // Unknown scope.
        let e = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "fact", "scope": "machine"}),
        ))
        .unwrap_err();
        assert!(e.contains("unknown scope"), "got: {e}");

        // A value with global scope is a caller error, not silently ignored.
        let e = parse_tool_call(&call(
            TOOL_SAVE_MEMORY,
            serde_json::json!({"text": "fact", "value": "prod-01"}),
        ))
        .unwrap_err();
        assert!(
            e.contains("host\" or \"dir") || e.contains("host"),
            "got: {e}"
        );

        // Empty text fails at parse (the gate + cap run later, under lock).
        let e = parse_tool_call(&call(TOOL_SAVE_MEMORY, serde_json::json!({"text": "  "})))
            .unwrap_err();
        assert!(e.contains("empty"), "got: {e}");
        let long = "x".repeat(MAX_ENTRY_CHARS + 1);
        let e = parse_tool_call(&call(TOOL_SAVE_MEMORY, serde_json::json!({"text": long})))
            .unwrap_err();
        assert!(e.contains("characters"), "got: {e}");
    }

    #[test]
    fn parse_forget_memory_requires_exactly_one_selector() {
        // id only.
        let r = parse_tool_call(&call(TOOL_FORGET_MEMORY, serde_json::json!({"id": 7}))).unwrap();
        assert_eq!(
            r,
            ToolRequest::ForgetMemory {
                id: Some(7),
                text: None,
            }
        );
        assert_eq!(r.approval(), ApprovalNeed::Always);

        // text snippet only.
        let r = parse_tool_call(&call(
            TOOL_FORGET_MEMORY,
            serde_json::json!({"text": "pnpm"}),
        ))
        .unwrap();
        assert_eq!(
            r,
            ToolRequest::ForgetMemory {
                id: None,
                text: Some("pnpm".into()),
            }
        );

        // Neither selector.
        let e = parse_tool_call(&call(TOOL_FORGET_MEMORY, serde_json::json!({}))).unwrap_err();
        assert!(e.contains("either"), "got: {e}");

        // Both selectors.
        let e = parse_tool_call(&call(
            TOOL_FORGET_MEMORY,
            serde_json::json!({"id": 7, "text": "pnpm"}),
        ))
        .unwrap_err();
        assert!(e.contains("both"), "got: {e}");
    }

    #[test]
    fn parses_run_skill_with_string_params() {
        let r = parse_tool_call(&call(
            TOOL_RUN_SKILL,
            serde_json::json!({"name": "deploy", "params": {"host": "web-01", "tag": "v2"}}),
        ))
        .unwrap();
        assert_eq!(r.name(), "run_skill");
        assert_eq!(r.approval(), ApprovalNeed::Always);
        assert_eq!(r.scope(), None);
        match r {
            ToolRequest::RunSkill { name, params } => {
                assert_eq!(name, "deploy");
                assert_eq!(params.get("host").map(String::as_str), Some("web-01"));
                assert_eq!(params.get("tag").map(String::as_str), Some("v2"));
            }
            other => panic!("expected RunSkill, got {other:?}"),
        }
    }

    #[test]
    fn parses_run_skill_without_params_yields_empty_map() {
        let r =
            parse_tool_call(&call(TOOL_RUN_SKILL, serde_json::json!({"name": "status"}))).unwrap();
        match r {
            ToolRequest::RunSkill { name, params } => {
                assert_eq!(name, "status");
                assert!(params.is_empty());
            }
            other => panic!("expected RunSkill, got {other:?}"),
        }
        // An explicit null params behaves the same as absent.
        let r = parse_tool_call(&call(
            TOOL_RUN_SKILL,
            serde_json::json!({"name": "status", "params": null}),
        ))
        .unwrap();
        match r {
            ToolRequest::RunSkill { params, .. } => assert!(params.is_empty()),
            other => panic!("expected RunSkill, got {other:?}"),
        }
    }

    #[test]
    fn run_skill_rejects_empty_name() {
        let e =
            parse_tool_call(&call(TOOL_RUN_SKILL, serde_json::json!({"name": "  "}))).unwrap_err();
        assert!(e.contains("name must not be empty"), "got: {e}");
    }

    #[test]
    fn run_skill_rejects_non_string_param_value() {
        let e = parse_tool_call(&call(
            TOOL_RUN_SKILL,
            serde_json::json!({"name": "deploy", "params": {"count": 3}}),
        ))
        .unwrap_err();
        assert!(e.contains("must be a string"), "got: {e}");
    }

    #[test]
    fn run_skill_rejects_non_object_params() {
        let e = parse_tool_call(&call(
            TOOL_RUN_SKILL,
            serde_json::json!({"name": "deploy", "params": ["host"]}),
        ))
        .unwrap_err();
        assert!(e.contains("must be an object"), "got: {e}");
    }

    #[test]
    fn is_skill_tool_matches_only_run_skill() {
        assert!(is_skill_tool(TOOL_RUN_SKILL));
        assert!(!is_skill_tool(TOOL_RUN_COMMAND));
        assert!(!is_skill_tool(TOOL_SAVE_MEMORY));
        // The snippet-skills classifier must not swallow the file-skills
        // tool — they gate and route independently.
        assert!(!is_skill_tool(TOOL_LOAD_SKILL));
    }

    #[test]
    fn is_file_skill_tool_matches_only_load_skill() {
        assert!(is_file_skill_tool(TOOL_LOAD_SKILL));
        assert!(!is_file_skill_tool(TOOL_RUN_SKILL));
        assert!(!is_file_skill_tool(TOOL_RUN_COMMAND));
        assert!(!is_file_skill_tool(TOOL_SAVE_MEMORY));
    }

    #[test]
    fn parses_load_skill() {
        let r = parse_tool_call(&call(
            TOOL_LOAD_SKILL,
            serde_json::json!({"name": "deploy"}),
        ))
        .unwrap();
        assert_eq!(r.name(), "load_skill");
        assert_eq!(r.approval(), ApprovalNeed::Always);
        assert_eq!(r.scope(), None);
        assert!(!r.is_write());
        assert_eq!(r.target_label(), "skill \"deploy\"");
        match r {
            ToolRequest::LoadSkill { name } => assert_eq!(name, "deploy"),
            other => panic!("expected LoadSkill, got {other:?}"),
        }
    }

    #[test]
    fn load_skill_rejects_empty_name() {
        let e =
            parse_tool_call(&call(TOOL_LOAD_SKILL, serde_json::json!({"name": " "}))).unwrap_err();
        assert!(e.contains("name must not be empty"), "got: {e}");
        // Extra properties are ignored (strict but not rejecting).
        let r = parse_tool_call(&call(
            TOOL_LOAD_SKILL,
            serde_json::json!({"name": "deploy", "extra": 1}),
        ))
        .unwrap();
        assert_eq!(r.name(), "load_skill");
    }

    #[test]
    fn approval_matrix_routes_correctly() {
        // Immediate: reads and the pure view change.
        assert_eq!(ToolRequest::ListSessions.approval(), ApprovalNeed::None);
        assert_eq!(
            ToolRequest::SwitchTab { tab_id: 1 }.approval(),
            ApprovalNeed::None
        );
        assert_eq!(
            ToolRequest::ListDir {
                scope: Some(Scope::Local),
                path: "/".into()
            }
            .approval(),
            ApprovalNeed::None
        );
        // File writes: gated by auto_apply.
        assert_eq!(
            ToolRequest::WriteFile {
                scope: Some(Scope::Local),
                path: "/a".into(),
                content: "x".into()
            }
            .approval(),
            ApprovalNeed::FileAuto
        );
        // Structural session actions + command execution: ALWAYS ask, and
        // auto_apply must never bypass them (the run_command arm is the
        // hard safety rule; the runner enforces it in code and a dedicated
        // test proves it end-to-end).
        for r in [
            ToolRequest::CloseTab { tab_id: 1 },
            ToolRequest::RunCommand {
                session_id: None,
                command: "ls".into(),
            },
            ToolRequest::NewTab { cwd: None },
            ToolRequest::ConnectHost { name: "h".into() },
            ToolRequest::SplitPane {
                tab_id: None,
                direction: None,
            },
            ToolRequest::SaveMemory {
                text: "x".into(),
                scope: None,
                value: None,
            },
            ToolRequest::ForgetMemory {
                id: Some(1),
                text: None,
            },
            ToolRequest::RunSkill {
                name: "deploy".into(),
                params: std::collections::BTreeMap::new(),
            },
            ToolRequest::LoadSkill {
                name: "deploy".into(),
            },
        ] {
            assert_eq!(r.approval(), ApprovalNeed::Always, "{}", r.name());
        }
        // is_write stays file-write-only so auto_apply logic keeps a single
        // file-only meaning.
        assert!(!ToolRequest::RunCommand {
            session_id: None,
            command: "ls".into()
        }
        .is_write());
        assert!(!ToolRequest::RunSkill {
            name: "deploy".into(),
            params: std::collections::BTreeMap::new(),
        }
        .is_write());
    }

    #[test]
    fn target_labels_are_compact_and_human_readable() {
        let r = parse_tool_call(&call(
            TOOL_RUN_COMMAND,
            serde_json::json!({"command": "ls", "session_id": 15}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "session 15");
        let r = parse_tool_call(&call(
            TOOL_RUN_COMMAND,
            serde_json::json!({"command": "ls"}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "focused session");
        let r = parse_tool_call(&call(
            TOOL_SPLIT_PANE,
            serde_json::json!({"direction": "vertical"}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "active tab pane, vertical");
        let r = parse_tool_call(&call(TOOL_CLOSE_TAB, serde_json::json!({"tab_id": 12}))).unwrap();
        assert_eq!(r.target_label(), "tab 12");
        // File tools keep the path as the label.
        let r = parse_tool_call(&call(
            TOOL_READ_FILE,
            serde_json::json!({"scope": "local", "path": "/tmp/a"}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "/tmp/a");
        // run_skill names the skill.
        let r =
            parse_tool_call(&call(TOOL_RUN_SKILL, serde_json::json!({"name": "deploy"}))).unwrap();
        assert_eq!(r.target_label(), "skill \"deploy\"");
        // load_skill names the skill the same way.
        let r = parse_tool_call(&call(
            TOOL_LOAD_SKILL,
            serde_json::json!({"name": "deploy"}),
        ))
        .unwrap();
        assert_eq!(r.target_label(), "skill \"deploy\"");
    }

    #[test]
    fn parse_errors_are_recoverable_messages() {
        // bad JSON
        let bad = ToolCall {
            id: "t".into(),
            name: TOOL_READ_FILE.into(),
            arguments_json: "{".into(),
        };
        assert!(parse_tool_call(&bad)
            .unwrap_err()
            .contains("invalid arguments"));
        // unknown tool
        let unknown = call("rm_rf", serde_json::json!({}));
        assert!(parse_tool_call(&unknown)
            .unwrap_err()
            .contains("unknown tool"));
        // missing field
        let miss = call(TOOL_READ_FILE, serde_json::json!({"scope":"local"}));
        assert!(parse_tool_call(&miss).unwrap_err().contains("path"));
        // bad scope type
        let wrong = call(TOOL_READ_FILE, serde_json::json!({"scope": 3, "path": "/"}));
        assert!(parse_tool_call(&wrong).unwrap_err().contains("scope"));
        // empty old_string
        let empty = call(
            TOOL_EDIT_FILE,
            serde_json::json!({"scope":"local","path":"/a","old_string":"","new_string":"x"}),
        );
        assert!(parse_tool_call(&empty).unwrap_err().contains("write_file"));
    }

    #[test]
    fn plan_edit_verifies_uniqueness() {
        let current = "alpha\nbeta\nalpha\n";
        // zero matches
        assert!(plan_edit(current, "gamma", "x").is_err());
        // ambiguous
        let err = plan_edit(current, "alpha", "x").unwrap_err();
        assert!(err.contains("2 locations"), "got: {err}");
        // unique with more context — replaces the first (only) occurrence
        let planned = plan_edit(current, "beta\nalpha", "beta\ndelta").unwrap();
        assert_eq!(planned, "alpha\nbeta\ndelta\n");
    }

    #[test]
    fn prepare_change_reads_current_not_stale_content() {
        let dir = std::env::temp_dir().join(format!("portal_agent_tools_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = format!("{}/f.txt", dir.display());
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let store = LocalStore;

        let req = ToolRequest::EditFile {
            scope: Some(Scope::Local),
            path: path.clone(),
            old_string: "two".into(),
            new_string: "TWO".into(),
        };
        let change = prepare_change(&store, &req).unwrap();
        assert_eq!(change.before, "one\ntwo\n");
        assert_eq!(change.after, "one\nTWO\n");

        // WriteFile against a missing file plans a create.
        let req = ToolRequest::WriteFile {
            scope: Some(Scope::Local),
            path: format!("{}/new.txt", dir.display()),
            content: "created".into(),
        };
        let change = prepare_change(&store, &req).unwrap();
        assert_eq!(change.before, "");
        assert_eq!(change.after, "created");
    }

    #[test]
    fn listing_is_capped_and_formatted() {
        let entries: Vec<crate::agent::store::ListingEntry> = (0..600)
            .map(|i| crate::agent::store::ListingEntry {
                name: format!("f{i}.txt"),
                is_dir: false,
                size: Some(i),
            })
            .collect();
        let text = format_listing(&entries, "/data");
        assert!(text.contains("[100 more entries not shown]"));
        assert!(text.contains("- f0.txt (0 bytes)"));

        let empty = format_listing(&[], "/empty");
        assert!(empty.contains("empty directory"));
    }

    #[test]
    fn tool_results_are_char_capped_not_byte_capped() {
        let small = "短".repeat(10);
        assert_eq!(cap_tool_result(small.clone()), small);
        let big = "x".repeat(MAX_TOOL_RESULT_CHARS + 5);
        let capped = cap_tool_result(big);
        assert!(capped.contains("truncated"));
        // CJK content truncates on a char boundary (no panics, no mojibake).
        let cjk_big = "界".repeat(MAX_TOOL_RESULT_CHARS + 5);
        assert!(cap_tool_result(cjk_big).starts_with("界"));
    }
}
