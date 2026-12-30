//! # Anthropic Messages backend
//!
//! Builds `POST /v1/messages` request bodies and parses the streamed
//! `content_block_delta` / `content_block_start` events. Pure functions.

use std::collections::BTreeMap;

use super::types::{degrade_tool_history, ChatItem, ChatMessage, ChatRole, ToolCall, ToolSpec};
use serde_json::{json, Value};

/// Assemble a plain Anthropic Messages request body with `stream: true`.
///
/// `System` messages are lifted into the top-level `system` prompt string;
/// only `User` / `Assistant` messages go into the `messages` array. This is
/// the no-tools request shape; [`build_body_tools`] routes through it when it
/// degrades a tool-carrying history for a request that advertises no tools.
pub fn build_body(model: &str, messages: &[ChatMessage], max_tokens: u32) -> Value {
    let mut system: Vec<&str> = Vec::new();
    let msgs: Vec<Value> = messages
        .iter()
        .filter_map(|m| match m.role {
            ChatRole::System => {
                system.push(&m.content);
                None
            }
            _ => Some(json!({ "role": m.role.as_str(), "content": m.content })),
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": msgs,
        "max_tokens": max_tokens,
        "stream": true,
    });
    if !system.is_empty() {
        body["system"] = Value::String(system.join("\n"));
    }
    body
}

/// Tool turns can carry whole file contents in tool_use arguments, so the
/// output budget is raised well above the plain-chat default (4096).
const DEFAULT_TOOL_MAX_TOKENS: u32 = 16384;

/// Assemble an Anthropic Messages request body with tools (agent path).
///
/// Mapping of [`ChatItem`]:
/// - `Text(System)` → lifted into the top-level `system` string (joined `\n`);
/// - `Text(User/Assistant)` → `{role, content: "<text>"}`;
/// - `AssistantToolUse` → assistant message whose `content` is a block array
///   `[{type:"text"}?, {type:"tool_use", id, name, input}...]`; `input` must
///   be a JSON *object* per the API, so `arguments_json` is parsed here and a
///   malformed payload degrades to `{}` (the agent loop still surfaces the
///   parse failure as the tool's own error result);
/// - `ToolResults` → ONE user message with a `tool_result` block per result.
///
/// With an empty `tools` list the history is flattened via
/// [`degrade_tool_history`] and the plain body is emitted instead: Anthropic
/// rejects `tool_use`/`tool_result` blocks outright without a `tools` param.
pub fn build_body_tools(model: &str, items: &[ChatItem], tools: &[ToolSpec]) -> Value {
    if tools.is_empty() {
        return build_body(model, &degrade_tool_history(items), DEFAULT_TOOL_MAX_TOKENS);
    }
    let mut system: Vec<&str> = Vec::new();
    let mut msgs: Vec<Value> = Vec::new();
    for item in items {
        match item {
            ChatItem::Text(m) => match m.role {
                ChatRole::System => system.push(&m.content),
                _ => msgs.push(json!({
                    "role": m.role.as_str(),
                    "content": m.content,
                })),
            },
            ChatItem::AssistantToolUse { text, tool_calls } => {
                let mut blocks: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for c in tool_calls {
                    let input = serde_json::from_str::<Value>(&c.arguments_json)
                        .unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": c.id,
                        "name": c.name,
                        "input": input,
                    }));
                }
                msgs.push(json!({ "role": "assistant", "content": blocks }));
            }
            ChatItem::ToolResults { results } => {
                let blocks: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": r.call_id,
                            "content": r.content,
                        })
                    })
                    .collect();
                msgs.push(json!({ "role": "user", "content": blocks }));
            }
        }
    }

    let tools_json: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": msgs,
        "max_tokens": DEFAULT_TOOL_MAX_TOKENS,
        "stream": true,
    });
    if !system.is_empty() {
        body["system"] = Value::String(system.join("\n"));
    }
    if !tools_json.is_empty() {
        body["tools"] = tools_json.into();
    }
    body
}

/// Stateful accumulator for Anthropic streamed turns that may contain tools.
///
/// A `tool_use` block opens with `content_block_start` (carrying id + name),
/// its JSON arguments stream in as `input_json_delta.partial_json` fragments
/// keyed by the block `index`; text arrives as `text_delta` on other indexes.
#[derive(Debug, Default)]
pub struct ToolStreamAccum {
    slots: BTreeMap<usize, ToolCall>,
    text: String,
}

impl ToolStreamAccum {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one SSE event payload; returns the text deltas found in it.
    pub fn feed(&mut self, data: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let line = data.trim();
        if line.is_empty() {
            return tokens;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return tokens;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if v.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use") {
                    self.slots.entry(idx).or_insert_with(|| ToolCall {
                        id: v
                            .pointer("/content_block/id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        name: v
                            .pointer("/content_block/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        arguments_json: String::new(),
                    });
                }
            }
            Some("content_block_delta") => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                match v.pointer("/delta/type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = v.pointer("/delta/text").and_then(Value::as_str) {
                            self.text.push_str(text);
                            tokens.push(text.to_string());
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(json) = v.pointer("/delta/partial_json").and_then(Value::as_str)
                        {
                            if let Some(slot) = self.slots.get_mut(&idx) {
                                slot.arguments_json.push_str(json);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        tokens
    }

    /// Assemble the final turn: full text plus complete tool calls in block
    /// order. Blocks missing a provider id get a stable synthesized one.
    pub fn finish(self) -> (String, Vec<ToolCall>) {
        let calls = self
            .slots
            .into_iter()
            .map(|(idx, mut c)| {
                if c.id.is_empty() {
                    c.id = format!("portal_block_{idx}");
                }
                c
            })
            .collect();
        (self.text, calls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::types::ToolResult;

    #[test]
    fn build_body_lifts_system_and_sets_stream() {
        let msgs = vec![ChatMessage::user("hello"), ChatMessage::assistant("hi")];
        let body = build_body("claude-sonnet", &msgs, 4096);
        assert_eq!(body["model"], "claude-sonnet");
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["stream"], true);
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        // no system key when none present
        assert!(body.get("system").is_none());
    }

    #[test]
    fn build_body_moves_system_out_of_messages() {
        let msgs = vec![ChatMessage::system("be terse"), ChatMessage::user("ls")];
        let body = build_body("claude", &msgs, 1024);
        assert_eq!(body["system"], "be terse");
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["role"], "user");
    }

    fn sample_tools() -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "edit_file".to_string(),
            description: "Edit a file".to_string(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }]
    }

    #[test]
    fn build_body_tools_emits_input_schema_and_budget() {
        let body = build_body_tools(
            "claude-x",
            &[ChatItem::Text(ChatMessage::user("hi"))],
            &sample_tools(),
        );
        assert_eq!(body["max_tokens"], 16384);
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "edit_file");
        assert_eq!(tools[0]["input_schema"]["type"], "object");
    }

    #[test]
    fn build_body_tools_maps_tool_turns() {
        let items = vec![
            ChatItem::Text(ChatMessage::system("be terse")),
            ChatItem::Text(ChatMessage::user("fix it")),
            ChatItem::AssistantToolUse {
                text: "reading".to_string(),
                tool_calls: vec![ToolCall {
                    id: "toolu_1".to_string(),
                    name: "edit_file".to_string(),
                    arguments_json: "{\"path\":\"/a\"}".to_string(),
                }],
            },
            ChatItem::ToolResults {
                results: vec![
                    ToolResult {
                        call_id: "toolu_1".to_string(),
                        content: "ok".to_string(),
                    },
                    ToolResult {
                        call_id: "toolu_2".to_string(),
                        content: "nope".to_string(),
                    },
                ],
            },
            ChatItem::AssistantToolUse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "toolu_3".to_string(),
                    name: "edit_file".to_string(),
                    arguments_json: "not json".to_string(), // malformed → input {}
                }],
            },
        ];
        let arr = build_body_tools("claude-x", &items, &sample_tools())["messages"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(arr.len(), 4); // user, assistant, user(tool_result), assistant
        assert_eq!(arr[0]["role"], "user");
        let blocks = arr[1]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "tool_use");
        assert_eq!(blocks[1]["input"]["path"], "/a");
        let results = arr[2]["content"].as_array().unwrap();
        assert_eq!(arr[2]["role"], "user");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["type"], "tool_result");
        assert_eq!(results[0]["tool_use_id"], "toolu_1");
        assert_eq!(arr[3]["content"][0]["type"], "tool_use");
        assert_eq!(arr[3]["content"][0]["input"], json!({}));
    }

    #[test]
    fn build_body_tools_empty_tools_degrades_tool_history() {
        let items = vec![
            ChatItem::Text(ChatMessage::user("fix it")),
            ChatItem::AssistantToolUse {
                text: "checking".to_string(),
                tool_calls: vec![ToolCall {
                    id: "toolu_1".to_string(),
                    name: "read_file".to_string(),
                    arguments_json: "{\"path\":\"/a\"}".to_string(),
                }],
            },
            ChatItem::ToolResults {
                results: vec![ToolResult {
                    call_id: "toolu_1".to_string(),
                    content: "file body".to_string(),
                }],
            },
        ];
        let body = build_body_tools("claude-x", &items, &[]);
        // Degraded: plain messages only — no tools key, no tool_use/tool_result
        // blocks anywhere (Anthropic rejects those without a tools param).
        assert!(body.get("tools").is_none());
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        for m in arr {
            assert!(m["content"].is_string(), "expected plain text content");
        }
        assert_eq!(arr[1]["role"], "assistant");
        assert!(arr[1]["content"]
            .as_str()
            .unwrap()
            .contains("[tool call] read_file"));
        assert_eq!(arr[2]["role"], "user");
        assert!(arr[2]["content"].as_str().unwrap().contains("file body"));
    }

    #[test]
    fn accum_assembles_tool_use_from_start_and_json_deltas() {
        let mut acc = ToolStreamAccum::new();
        let t = acc.feed(
            "{\"type\":\"content_block_start\",\"index\":1,\"content_block\":\
             {\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"edit_file\"}}",
        );
        assert!(t.is_empty());
        let t = acc.feed(
            "{\"type\":\"content_block_delta\",\"index\":1,\"delta\":\
             {\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"pa\"}}",
        );
        assert!(t.is_empty());
        acc.feed(
            "{\"type\":\"content_block_delta\",\"index\":1,\"delta\":\
             {\"type\":\"input_json_delta\",\"partial_json\":\"th\\\":\\\"/a\\\"}\"}}",
        );
        acc.feed(
            "{\"type\":\"content_block_delta\",\"index\":0,\"delta\":\
             {\"type\":\"text_delta\",\"text\":\"edited it\"}}",
        );
        let (text, calls) = acc.finish();
        assert_eq!(text, "edited it");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].name, "edit_file");
        assert_eq!(calls[0].arguments_json, "{\"path\":\"/a\"}");
    }

    #[test]
    fn accum_orders_blocks_by_index_and_synthesizes_ids() {
        let mut acc = ToolStreamAccum::new();
        acc.feed(
            "{\"type\":\"content_block_start\",\"index\":0,\"content_block\":\
             {\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"read_file\"}}",
        );
        acc.feed(
            "{\"type\":\"content_block_start\",\"index\":1,\"content_block\":\
             {\"type\":\"tool_use\",\"name\":\"list_dir\"}}",
        );
        acc.feed(
            "{\"type\":\"content_block_delta\",\"index\":1,\"delta\":\
             {\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}",
        );
        let (_, calls) = acc.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "toolu_a");
        assert_eq!(calls[1].id, "portal_block_1");
        assert_eq!(calls[1].arguments_json, "{}");
    }

    #[test]
    fn accum_ignores_malformed_and_non_tool_events() {
        let mut acc = ToolStreamAccum::new();
        assert!(acc.feed("not-json").is_empty());
        assert!(acc.feed("").is_empty());
        acc.feed("{\"type\":\"message_stop\"}");
        acc.feed(
            "{\"type\":\"content_block_start\",\"index\":0,\"content_block\":\
             {\"type\":\"text\",\"text\":\"\"}}",
        );
        let (text, calls) = acc.finish();
        assert_eq!(text, "");
        assert!(calls.is_empty());
    }
}
