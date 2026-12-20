use futures::StreamExt;
use reqwest::Response;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::watch;

use crate::adapters::DEFAULT_SSE_CHUNK_IDLE_TIMEOUT;
use crate::stream::LlmError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Incremental decoder for `text/event-stream` lines matching `SseDecoder.kt`.
#[derive(Debug, Default)]
pub struct SseDecoder {
    data_values: Vec<String>,
    event_name: Option<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, line: &str) -> Option<SseEvent> {
        let normalized = line.strip_suffix('\r').unwrap_or(line);
        if normalized.is_empty() {
            return self.dispatch();
        }
        if normalized.starts_with(':') {
            return None;
        }
        let (field, raw_value) = match normalized.find(':') {
            None => (normalized, ""),
            Some(idx) => (&normalized[..idx], &normalized[idx + 1..]),
        };
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "data" => self.data_values.push(value.to_string()),
            "event" => self.event_name = Some(value.to_string()),
            _ => {}
        }
        None
    }

    pub fn flush(&mut self) -> Option<SseEvent> {
        self.dispatch()
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = if self.data_values.is_empty() {
            None
        } else {
            Some(SseEvent {
                event: self.event_name.take(),
                data: self.data_values.join("\n"),
            })
        };
        self.data_values.clear();
        self.event_name = None;
        event
    }
}

/// Outcome of reading a streaming or non-streaming HTTP response body.
pub enum SseOrBody {
    Streamed,
    WholeBody(String),
}

/// Streams a `reqwest::Response`, handling multi-byte UTF-8 boundaries safely across TCP chunks
/// and enforcing a 150s per-chunk idle timeout so stalled streams fail cleanly without shortening
/// the initial TTFB window.
/// If the server did not return `text/event-stream`, buffers the whole body and returns `SseOrBody::WholeBody`.
pub async fn read_response_sse<F>(response: Response, on_event: F) -> Result<SseOrBody, LlmError>
where
    F: FnMut(SseEvent) -> Result<(), LlmError>,
{
    read_response_sse_with_idle_timeout_cancellable(
        response,
        DEFAULT_SSE_CHUNK_IDLE_TIMEOUT,
        None,
        on_event,
    )
    .await
}

/// Like [`read_response_sse`], aborting promptly when `cancel_rx` signals `true`.
pub async fn read_response_sse_cancellable<F>(
    response: Response,
    cancel_rx: Option<&watch::Receiver<bool>>,
    on_event: F,
) -> Result<SseOrBody, LlmError>
where
    F: FnMut(SseEvent) -> Result<(), LlmError>,
{
    read_response_sse_with_idle_timeout_cancellable(
        response,
        DEFAULT_SSE_CHUNK_IDLE_TIMEOUT,
        cancel_rx,
        on_event,
    )
    .await
}

/// Like [`read_response_sse`] with a configurable per-chunk idle timeout.
pub async fn read_response_sse_with_idle_timeout<F>(
    response: Response,
    chunk_idle_timeout: Duration,
    on_event: F,
) -> Result<SseOrBody, LlmError>
where
    F: FnMut(SseEvent) -> Result<(), LlmError>,
{
    read_response_sse_with_idle_timeout_cancellable(response, chunk_idle_timeout, None, on_event)
        .await
}

async fn wait_for_cancel(cancel_rx: Option<&watch::Receiver<bool>>) {
    match cancel_rx {
        Some(rx) => {
            if *rx.borrow() {
                return;
            }
            let mut cloned = rx.clone();
            let _ = cloned.wait_for(|v| *v).await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Like [`read_response_sse_with_idle_timeout`] with cooperative cancellation via `cancel_rx`.
pub async fn read_response_sse_with_idle_timeout_cancellable<F>(
    response: Response,
    chunk_idle_timeout: Duration,
    cancel_rx: Option<&watch::Receiver<bool>>,
    mut on_event: F,
) -> Result<SseOrBody, LlmError>
where
    F: FnMut(SseEvent) -> Result<(), LlmError>,
{
    if cancel_rx.is_some_and(|c| *c.borrow()) {
        return Err(LlmError::Cancelled);
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !content_type.contains("text/event-stream") {
        let text = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => return Err(LlmError::Cancelled),
            res = tokio::time::timeout(chunk_idle_timeout, response.text()) => match res {
                Ok(res) => res?,
                Err(_) => {
                    return Err(LlmError::Connection(format!(
                        "Stream stalled: response body idle for {}s",
                        chunk_idle_timeout.as_secs()
                    )));
                }
            }
        };
        return Ok(SseOrBody::WholeBody(text));
    }

    let mut byte_stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::with_capacity(4096);
    let mut decoder = SseDecoder::new();

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => return Err(LlmError::Cancelled),
            res = tokio::time::timeout(chunk_idle_timeout, byte_stream.next()) => match res {
                Ok(item) => item,
                Err(_) => {
                    return Err(LlmError::Connection(format!(
                        "Stream stalled: no data received for {}s",
                        chunk_idle_timeout.as_secs()
                    )));
                }
            }
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = chunk_res?;
        buffer.extend_from_slice(&chunk);

        let mut consumed = 0usize;
        while let Some(rel_nl) = buffer[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let line = String::from_utf8_lossy(&buffer[consumed..line_end]);
            consumed = line_end + 1;
            if let Some(ev) = decoder.feed(&line) {
                on_event(ev)?;
            }
        }
        if consumed > 0 {
            buffer.drain(..consumed);
        }
    }

    if !buffer.is_empty() {
        let tail = String::from_utf8_lossy(&buffer);
        if let Some(ev) = decoder.feed(&tail) {
            on_event(ev)?;
        }
    }
    if let Some(ev) = decoder.flush() {
        on_event(ev)?;
    }

    Ok(SseOrBody::Streamed)
}

#[derive(Debug, Default)]
pub struct ResponsesStreamState {
    pub response_id: Option<String>,
    reasoning_items: Vec<(String, serde_json::Map<String, serde_json::Value>)>,
    first_call_index: Option<usize>,
    published_count: usize,
    argument_indices: HashSet<usize>,
}

impl ResponsesStreamState {
    pub fn record_response_id(&mut self, id: String) {
        if !id.is_empty() {
            self.response_id = Some(id);
        }
    }

    pub fn note_call_index(&mut self, index: usize, has_whole_args: bool) {
        if self.first_call_index.is_none() {
            self.first_call_index = Some(index);
        }
        if has_whole_args {
            self.argument_indices.insert(index);
        }
    }

    pub fn note_args_delta(&mut self, index: usize) {
        self.argument_indices.insert(index);
    }

    pub fn try_claim_whole_args(&mut self, index: usize) -> bool {
        self.argument_indices.insert(index)
    }

    pub fn insert_reasoning_item(
        &mut self,
        key: String,
        item: serde_json::Map<String, serde_json::Value>,
    ) {
        if let Some(existing) = self.reasoning_items.iter_mut().find(|(k, _)| k == &key) {
            existing.1 = item;
        } else {
            self.reasoning_items.push((key, item));
        }
    }

    pub fn take_unpublished_reasoning(
        &mut self,
    ) -> Option<(usize, Vec<serde_json::Map<String, serde_json::Value>>)> {
        let index = self.first_call_index?;
        if self.reasoning_items.is_empty() || self.reasoning_items.len() == self.published_count {
            return None;
        }
        self.published_count = self.reasoning_items.len();
        Some((
            index,
            self.reasoning_items
                .iter()
                .map(|(_, v)| v.clone())
                .collect(),
        ))
    }
}
