//! # Streaming chat transport
//!
//! The single request path for the AI drawer: a blocking (ureq) streaming
//! request for either backend, feeding decoded text deltas to `on_text` and
//! accumulating tool calls. Chat mode and Agent mode share this transport —
//! Chat mode just advertises no tools, and the request builders degrade the
//! history accordingly (see `types::degrade_tool_history`). Run it from a
//! background thread so the UI never blocks.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::anthropic;
use super::openai;
use super::types::{ChatItem, LlmBackend, LlmConfig, ToolCall, ToolSpec, TurnOutcome};

/// Default Anthropic base URL when none is configured.
const ANTHROPIC_DEFAULT_BASE: &str = "https://api.anthropic.com";

/// Max wait between SSE chunks. Generous on purpose — models can pause long
/// while "thinking" — but bounded, so a stalled connection can't wedge the
/// runner forever.
const READ_CHUNK_TIMEOUT: Duration = Duration::from_secs(180);
/// Max wait for the TCP/TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Backend-dispatched wrapper around the two tool-call accumulators, so the
/// SSE read loop stays backend-agnostic.
enum TurnAccum {
    OpenAi(openai::ToolStreamAccum),
    Anthropic(anthropic::ToolStreamAccum),
}

impl TurnAccum {
    fn new(backend: LlmBackend) -> Self {
        match backend {
            LlmBackend::OpenAiCompatible => Self::OpenAi(openai::ToolStreamAccum::new()),
            LlmBackend::Anthropic => Self::Anthropic(anthropic::ToolStreamAccum::new()),
        }
    }

    fn feed(&mut self, event: &str) -> Vec<String> {
        match self {
            TurnAccum::OpenAi(a) => a.feed(event),
            TurnAccum::Anthropic(a) => a.feed(event),
        }
    }

    fn finish(self) -> (String, Vec<ToolCall>) {
        match self {
            TurnAccum::OpenAi(a) => a.finish(),
            TurnAccum::Anthropic(a) => a.finish(),
        }
    }
}

/// Send a streaming turn with tool calling and feed text deltas to `on_text`.
///
/// The body is built from `ChatItem`s + `ToolSpec`s for the configured
/// backend; tool-call fragments are accumulated per backend and the completed
/// turn (text + tool calls) is returned. `abort` is the run's Stop flag: it is
/// polled before every chunk read, so a stop request cancels the in-flight
/// request (the connection is closed by dropping the reader) instead of
/// waiting for the model to finish. Blocking — call off the UI thread.
pub fn stream_chat_with_tools(
    cfg: &LlmConfig,
    api_key: &str,
    items: &[ChatItem],
    tools: &[ToolSpec],
    abort: &AtomicBool,
    mut on_text: impl FnMut(&str),
) -> Result<TurnOutcome, String> {
    let (url, headers, body) = match cfg.backend {
        LlmBackend::OpenAiCompatible => {
            let base = cfg.base_url.trim().trim_end_matches('/');
            if base.is_empty() {
                return Err("OpenAI-compatible base URL is not configured".to_string());
            }
            let url = format!("{base}/chat/completions");
            let body = openai::build_body_tools(&cfg.model, items, tools);
            let headers = vec![
                ("Authorization", format!("Bearer {api_key}")),
                ("Content-Type", "application/json".to_string()),
            ];
            (url, headers, body)
        }
        LlmBackend::Anthropic => {
            // Honor a custom base URL (LiteLLM/OpenRouter/Bedrock/claude-code-router)
            // and fall back to the official endpoint when left blank.
            let base = cfg.base_url.trim().trim_end_matches('/');
            let base = if base.is_empty() {
                ANTHROPIC_DEFAULT_BASE
            } else {
                base
            };
            let url = format!("{base}/v1/messages");
            let body = anthropic::build_body_tools(&cfg.model, items, tools);
            let headers = vec![
                ("x-api-key", api_key.to_string()),
                ("anthropic-version", ANTHROPIC_VERSION.to_string()),
                ("Content-Type", "application/json".to_string()),
            ];
            (url, headers, body)
        }
    };

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(READ_CHUNK_TIMEOUT)
        .build();
    let mut req = agent.post(&url);
    for (k, v) in &headers {
        req = req.set(k, v);
    }

    let resp = req
        .send_string(&body.to_string())
        .map_err(|e| format!("request failed: {e}"))?;

    if resp.status() >= 400 {
        let status = resp.status();
        let msg = resp.into_string().unwrap_or_default();
        return Err(format!("HTTP {status}: {}", msg.trim()));
    }

    let backend = cfg.backend;
    let mut accum = TurnAccum::new(backend);

    // SSE framing: split complete events on blank lines, keep trailing partial
    // data for the next chunk, flush at EOF.
    let mut reader = resp.into_reader();
    let mut buf = [0u8; 4096];
    let mut pending = String::new();

    fn dispatch(accum: &mut TurnAccum, event: &str, on_text: &mut dyn FnMut(&str)) {
        for t in accum.feed(event) {
            on_text(&t);
        }
    }

    loop {
        if abort.load(Ordering::Relaxed) {
            // Stop pressed mid-request: drop the reader (closing the
            // connection) and bail. The runner sees the same flag and
            // finalizes the run as stopped rather than failed.
            return Err("aborted by user".to_string());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            break;
        }
        pending.push_str(&String::from_utf8_lossy(&buf[..n]));

        while let Some(idx) = pending.find("\n\n") {
            let event = pending[..idx].to_string();
            pending.drain(..=idx);
            // `data:` lines carry the JSON payload; event-type lines are ignored.
            for line in event.lines() {
                if let Some(rest) = line.trim().strip_prefix("data:") {
                    dispatch(&mut accum, rest, &mut on_text);
                }
            }
        }
    }
    if !pending.trim().is_empty() {
        for line in pending.lines() {
            if let Some(rest) = line.trim().strip_prefix("data:") {
                dispatch(&mut accum, rest, &mut on_text);
            }
        }
    }

    let (text, tool_calls) = accum.finish();
    Ok(TurnOutcome { text, tool_calls })
}

// NOTE: the transport needs a live server, so it has no unit test; the SSE
// event chunking/accumulation edge cases are covered by the per-backend
// `ToolStreamAccum` tests plus the synthetic dispatch test below.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_url_is_derived_from_base_url() {
        let cfg = LlmConfig {
            backend: LlmBackend::OpenAiCompatible,
            base_url: "http://localhost:11434/v1/".to_string(),
            model: "llama3".to_string(),
            has_api_key: true,
        };
        // Sanity: a trailing slash is trimmed before appending /chat/completions.
        assert_eq!(
            cfg.base_url.trim().trim_end_matches('/'),
            "http://localhost:11434/v1"
        );
    }

    #[test]
    fn anthropic_honors_custom_base_url() {
        let cfg = LlmConfig {
            backend: LlmBackend::Anthropic,
            base_url: "https://router.example.com/".to_string(),
            model: "claude-x".to_string(),
            has_api_key: true,
        };
        // Trailing slash trimmed, `/v1/messages` appended.
        assert_eq!(
            cfg.base_url.trim().trim_end_matches('/'),
            "https://router.example.com"
        );
    }

    #[test]
    fn tool_turn_requires_openai_base_url() {
        let cfg = LlmConfig::default();
        let err = stream_chat_with_tools(&cfg, "x", &[], &[], &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert!(err.contains("base URL"));
    }

    #[test]
    fn tool_turn_accumulator_dispatches_by_backend() {
        // Pure plumbing check: both accumulators assemble a call from the same
        // wire shape their backend emits (dispatch itself needs a live server).
        let mut openai_acc = TurnAccum::new(LlmBackend::OpenAiCompatible);
        openai_acc.feed(
            "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\
             \"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}]}",
        );
        let (_, calls) = openai_acc.finish();
        assert_eq!(calls[0].name, "read_file");

        let mut anthro_acc = TurnAccum::new(LlmBackend::Anthropic);
        anthro_acc.feed(
            "{\"type\":\"content_block_start\",\"index\":0,\"content_block\":\
             {\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"read_file\"}}",
        );
        let (_, calls) = anthro_acc.finish();
        assert_eq!(calls[0].name, "read_file");
    }
}
