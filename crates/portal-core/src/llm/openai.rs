//! # OpenAI-compatible backend
//!
//! Builds `POST /chat/completions` request bodies and parses `text/event-stream`
//! (`data: …` lines) responses. Pure functions — no I/O — so they are fully
//! unit-testable.

use std::collections::BTreeMap;

use super::types::{degrade_tool_history, ChatItem, ChatMessage, ToolCall, ToolSpec};
use serde_json::{json, Value};

/// Assemble a plain OpenAI chat-completion request body with `stream: true`.
///
/// This is the no-tools request shape; [`build_body_tools`] routes through it
/// when it degrades a tool-carrying history for a request that advertises no
/// tools. `messages` may include `System` / `User` / `Assistant` entries; all
/// are sent verbatim in the `messages` array in order.
pub fn build_body(model: &str, messages: &[ChatMessage]) -> Value {
    let msgs: Vec<Value> = messages
        .iter()
        .map(|m| json!({ "role": m.role.as_str(), "content": m.content }))
        .collect();
    json!({
        "model": model,
        "messages": msgs,
        "stream": true,
    })
}

/// Assemble an OpenAI chat-completion request body with tools (agent path).
///
/// Mapping of [`ChatItem`] to the `messages` array:
/// - `Text` → verbatim `{role, content}`;
/// - `AssistantToolUse` → `{role: "assistant", content, tool_calls: [...]}` (a
///   text-only turn keeps its content string; an empty one becomes `null`);
/// - `ToolResults` → one `{role: "tool", tool_call_id, content}` entry per
///   result, in order, directly after the assistant turn they answer.
///
/// With an empty `tools` list the history is flattened via
/// [`degrade_tool_history`] and the plain body is emitted instead: tool items
/// in a request without a `tools` param are inconsistent (some
/// OpenAI-compatible servers reject `role:"tool"` messages outright).
pub fn build_body_tools(model: &str, items: &[ChatItem], tools: &[ToolSpec]) -> Value {
    if tools.is_empty() {
        return build_body(model, &degrade_tool_history(items));
    }
    let mut msgs: Vec<Value> = Vec::new();
    for item in items {
        match item {
            ChatItem::Text(m) => {
                msgs.push(json!({ "role": m.role.as_str(), "content": m.content }));
            }
            ChatItem::AssistantToolUse { text, tool_calls } => {
                let calls: Vec<Value> = tool_calls
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "type": "function",
                            "function": {
                                "name": c.name,
                                "arguments": c.arguments_json,
                            },
                        })
                    })
                    .collect();
                msgs.push(json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { json!(text) },
                    "tool_calls": calls,
                }));
            }
            ChatItem::ToolResults { results } => {
                for r in results {
                    msgs.push(json!({
                        "role": "tool",
                        "tool_call_id": r.call_id,
                        "content": r.content,
                    }));
                }
            }
        }
    }
    let tools_json: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                },
            })
        })
        .collect();
    let mut body = json!({
        "model": model,
        "messages": msgs,
        "stream": true,
    });
    if !tools_json.is_empty() {
        body["tools"] = tools_json.into();
    }
    body
}

/// Stateful accumulator for OpenAI streamed turns that may contain tool calls.
///
/// Tool calls arrive fragmented across `delta.tool_calls` entries keyed by
/// `index` (id/name usually land in the first fragment, `function.arguments`
/// strings append across many events). Feed each complete SSE event payload
/// (the JSON after `data:`); text deltas come back per feed, tool calls are
/// assembled and returned by [`ToolStreamAccum::finish`].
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
        if line == "[DONE]" || line.is_empty() {
            return tokens;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return tokens;
        };
        if let Some(content) = v
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
        {
            self.text.push_str(content);
            tokens.push(content.to_string());
        }
        if let Some(calls) = v
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for call in calls {
                let Some(idx) = call.get("index").and_then(Value::as_u64) else {
                    continue;
                };
                let slot = self.slots.entry(idx as usize).or_insert_with(|| ToolCall {
                    id: String::new(),
                    name: String::new(),
                    arguments_json: String::new(),
                });
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    slot.id.push_str(id);
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    slot.name.push_str(name);
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    slot.arguments_json.push_str(args);
                }
            }
        }
        tokens
    }

    /// Assemble the final turn: full text plus complete tool calls in index
    /// order. Calls arriving without a provider id get a stable synthesized
    /// one (`portal_call_<index>`) so downstream bookkeeping always has a key.
    pub fn finish(self) -> (String, Vec<ToolCall>) {
        let calls = self
            .slots
            .into_iter()
            .map(|(idx, mut c)| {
                if c.id.is_empty() {
                    c.id = format!("portal_call_{idx}");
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
    fn build_body_emits_stream_and_roles() {
        let msgs = vec![
            ChatMessage::system("You are a shell assistant."),
            ChatMessage::user("hi"),
        ];
        let body = build_body("gpt-4o", &msgs);
        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["stream"], true);
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["role"], "system");
        assert_eq!(arr[1]["role"], "user");
        assert_eq!(arr[1]["content"], "hi");
    }

    fn sample_tools() -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }]
    }

    #[test]
    fn build_body_tools_emits_function_specs_and_stream() {
        let body = build_body_tools(
            "gpt-4o",
            &[ChatItem::Text(ChatMessage::user("hi"))],
            &sample_tools(),
        );
        assert_eq!(body["stream"], true);
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "read_file");
        assert_eq!(tools[0]["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn build_body_tools_omits_tools_when_empty() {
        let body = build_body_tools("gpt-4o", &[ChatItem::Text(ChatMessage::user("hi"))], &[]);
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn build_body_tools_empty_tools_degrades_tool_history() {
        use crate::llm::types::ToolResult;
        let items = vec![
            ChatItem::Text(ChatMessage::user("fix it")),
            ChatItem::AssistantToolUse {
                text: "checking".to_string(),
                tool_calls: vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    arguments_json: "{\"path\":\"/a\"}".to_string(),
                }],
            },
            ChatItem::ToolResults {
                results: vec![ToolResult {
                    call_id: "call_1".to_string(),
                    content: "file body".to_string(),
                }],
            },
        ];
        let body = build_body_tools("gpt-4o", &items, &[]);
        // Degraded: plain messages only — no tools key, no tool role anywhere.
        assert!(body.get("tools").is_none());
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        for m in arr {
            assert_ne!(m["role"], "tool");
            assert!(m.get("tool_calls").is_none());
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
    fn build_body_tools_maps_all_chat_item_kinds() {
        let items = vec![
            ChatItem::Text(ChatMessage::system("be terse")),
            ChatItem::Text(ChatMessage::user("fix it")),
            ChatItem::AssistantToolUse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    arguments_json: "{\"path\":\"/a\"}".to_string(),
                }],
            },
            ChatItem::ToolResults {
                results: vec![ToolResult {
                    call_id: "call_1".to_string(),
                    content: "file body".to_string(),
                }],
            },
            ChatItem::AssistantToolUse {
                text: "done".to_string(),
                tool_calls: Vec::new(),
            },
        ];
        let body = build_body_tools("m", &items, &sample_tools());
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0]["role"], "system");
        assert_eq!(arr[2]["content"], Value::Null);
        assert_eq!(arr[2]["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(arr[3]["role"], "tool");
        assert_eq!(arr[3]["tool_call_id"], "call_1");
        assert_eq!(arr[4]["content"], "done");
        assert_eq!(arr[4]["tool_calls"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn accum_merges_fragmented_single_tool_call() {
        let mut acc = ToolStreamAccum::new();
        let t1 = acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_x\",\
             \"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]}}]}",
        );
        assert!(t1.is_empty());
        let t2 = acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\
             \"function\":{\"arguments\":\"{\\\"pa\"}}]}}]}",
        );
        assert!(t2.is_empty());
        acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\
             \"function\":{\"arguments\":\"th\\\":\\\"/a\\\"}\"}}]}}]}",
        );
        acc.feed("{\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{}}]}");
        acc.feed("[DONE]");
        let (text, calls) = acc.finish();
        assert_eq!(text, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_x");
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments_json, "{\"path\":\"/a\"}");
    }

    #[test]
    fn accum_keeps_parallel_calls_in_index_order_and_streams_text() {
        let mut acc = ToolStreamAccum::new();
        let mut tokens = Vec::new();
        tokens.extend(acc.feed("{\"choices\":[{\"delta\":{\"content\":\"let me check\"}}]}"));
        tokens.extend(acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\
             \"function\":{\"name\":\"list_dir\",\"arguments\":\"{}\"}}]}}]}",
        ));
        tokens.extend(acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\
             \"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}]}",
        ));
        assert_eq!(tokens, vec!["let me check"]);
        let (_, calls) = acc.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_a"); // index 0 first regardless of arrival order
        assert_eq!(calls[1].id, "call_b");
    }

    #[test]
    fn accum_synthesizes_missing_call_ids() {
        let mut acc = ToolStreamAccum::new();
        acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\
             \"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}]}",
        );
        let (_, calls) = acc.finish();
        assert_eq!(calls[0].id, "portal_call_0");
    }

    #[test]
    fn accum_ignores_malformed_events() {
        let mut acc = ToolStreamAccum::new();
        assert!(acc.feed("not-json").is_empty());
        assert!(acc.feed("").is_empty());
        assert!(acc.feed("[DONE]").is_empty());
        let (text, calls) = acc.finish();
        assert_eq!(text, "");
        assert!(calls.is_empty());
    }
}
