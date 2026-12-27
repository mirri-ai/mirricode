//! Shared stream plumbing for the provider adapters.
//!
//! [`spawn_provider_chat`] is the bridge between the two chat APIs:
//! [`ChatProvider::chat`](mirri_kosong::ChatProvider::chat) is an `async fn`
//! returning a concrete [`SseStream`], while
//! [`Llm::chat`](mirri_core::Llm::chat) is a sync `fn` returning a boxed
//! [`LlmEventStream`]. The async HTTP call is driven on a spawned task that
//! pumps normalized [`StreamEvent`]s through an mpsc channel into the stream
//! the caller consumes.
//!
//! This module owns the `SseStream` → `LlmEvent` translation; the per-provider
//! modules own the request-JSON translation.

use std::sync::Arc;

use mirri_core::cancel::CancelToken;
use mirri_core::llm::{LlmEvent, LlmEventStream};
use mirri_core::message::{ContentPart, ThinkCredentialKind, ThinkCredentials};
use mirri_kosong::provider::{ChatProvider, StreamEvent, ThinkCredentialWireKind};
use mirri_kosong::streaming::SseStream;
use serde_json::Value;
use tokio::sync::mpsc;

/// Capacity of the mpsc channel between the pump task and the returned
/// [`LlmEventStream`]. Backpressure is provider-side: when the consumer stops
/// draining, the pump stalls on `send` and the HTTP body stops being read.
const STREAM_CHANNEL_CAPACITY: usize = 128;

/// Drive `provider.chat(request)` on a spawned task and return the resulting
/// [`LlmEventStream`].
///
/// A non-`2xx` status or transport failure surfaces as a single
/// [`LlmEvent::Error`] (the provider converts the response before any
/// streaming begins); a successful response is pumped event-by-event by
/// [`pump_sse_to_llm_events`].
///
/// `model` is the adapter's configured model id — the model the request is
/// sent as, and therefore the source model stamped on every thinking-replay
/// credential the response yields (the isolation key its own replay compares
/// against).
///
/// `ChatProvider` is not object-safe (its `chat` returns `impl Future`), so
/// this is generic over the concrete provider type `P`.
pub(crate) fn spawn_provider_chat<P>(
    provider: Arc<P>,
    request: Value,
    model: String,
    cancel: CancelToken,
) -> LlmEventStream
where
    P: ChatProvider + 'static,
{
    let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        match provider.chat(request).await {
            Ok(sse) => pump_sse_to_llm_events(sse, model, cancel, tx).await,
            Err(err) => {
                let _ = tx
                    .send(LlmEvent::Error {
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    });
    Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
}

/// Pump normalized provider [`StreamEvent`]s into the consumer channel as
/// [`LlmEvent`]s, stopping when the stream ends (EOF), the token is cancelled,
/// or a terminal event (`Done`/`Error`) has been seen and the provider closes
/// the stream.
///
/// Text and thinking deltas are forwarded incrementally *and* accumulated;
/// the accumulated block-level parts are flushed before a `ToolCall` and
/// before `Done`, so the consumer sees deltas for live rendering followed by
/// ordered block-level parts.
///
/// Thinking is tracked at BLOCK granularity (ADR-006): the open block's text
/// and its credential close together at the block's `ThinkBlockEnd` — even
/// when the block's text is empty, so a credential never outlives the block
/// it was minted for — and a block still open at the end of the stream (a
/// `ToolCall`, `Done`, cancellation, or EOF without its boundary) closes at
/// the flush that ends it. Consecutive blocks therefore never merge, and a
/// credential never drifts onto a neighbouring block.
///
/// After a terminal event the pump keeps reading to EOF instead of returning
/// immediately: OpenAI (with `stream_options.include_usage`) sends the usage
/// chunk in a separate trailing SSE event *after* the `finish_reason` chunk,
/// and the engine's stream consumer drains to `None` rather than stopping at
/// `Done`, so abandoning the read at `Done` would drop OpenAI's usage
/// accounting. Duplicate terminal events are suppressed.
async fn pump_sse_to_llm_events(
    mut sse: SseStream,
    model: String,
    cancel: CancelToken,
    tx: mpsc::Sender<LlmEvent>,
) {
    let mut text_buffer = String::new();
    // The thinking block that is currently OPEN, and the credential it was
    // issued with. A credential belongs to the block it was minted for, so it
    // rides this slot — never a free-floating "next part wins" queue: a cut
    // between a block's credential and its own boundary must not hand the
    // credential to the block the cut exposed.
    let mut think_block = PendingThinkBlock::default();
    let mut terminated = false;

    while let Some(result) = sse.next_event().await {
        if cancel.is_cancelled() {
            // Cancelled mid-stream (方式 B 取消闭合): flush the accumulated
            // partial text/thinking as block-level parts before breaking, so
            // the engine's stream consumer sees exactly the prefix that was
            // delivered to the user and can close the turn append-only. The
            // stream ends without a `Done` event, which the consumer reads
            // as "interrupted". An open block is closed by the flush — a cut
            // never leaves delivered thinking text behind an open block.
            flush_text_parts(&mut text_buffer, &mut think_block, &tx).await;
            break;
        }
        match result {
            Ok(StreamEvent::MessageStart { .. }) => { /* informational; skipped */ }
            Ok(StreamEvent::TextDelta { text }) => {
                // Text output means thinking is over; text cannot ride inside
                // a thinking block. This is not a block END (no
                // `ThinkBlockEnd` arrived), so the open block's credential is
                // NOT closed here — it stays with the block it was minted for
                // and closes when that block's boundary finally arrives.
                text_buffer.push_str(&text);
                if tx.send(LlmEvent::TextDelta { text }).await.is_err() {
                    break;
                }
            }
            Ok(StreamEvent::ThinkDelta { text }) => {
                think_block.text.push_str(&text);
                if tx.send(LlmEvent::ThinkDelta { text }).await.is_err() {
                    break;
                }
            }
            Ok(StreamEvent::ThinkCredential { kind, source_model }) => {
                let credentials = assemble_think_credential(kind, &model, &source_model);
                think_block.credential = Some(credentials.clone());
                if tx
                    .send(LlmEvent::ThinkCredential { credentials })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(StreamEvent::ThinkBlockEnd) => {
                // Block boundary: the block closes here, with its own text and
                // its own credential — including a credential-only block
                // whose text is empty (redacted / signature-only thinking). A
                // credential that belongs to a CLOSED block must never linger
                // past the boundary, or a later part would adopt it.
                if tx
                    .send(LlmEvent::ThinkPart {
                        text: std::mem::take(&mut think_block.text),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                think_block.credential = None;
            }
            Ok(StreamEvent::ToolCallPart {
                index,
                arguments_part,
                call_id,
                tool_name,
            }) => {
                if tx
                    .send(LlmEvent::ToolCallPart {
                        index,
                        arguments_part,
                        call_id,
                        tool_name,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(StreamEvent::ToolCall {
                tool,
                args,
                call_id,
            }) => {
                flush_text_parts(&mut text_buffer, &mut think_block, &tx).await;
                if tx
                    .send(LlmEvent::ToolCall {
                        tool,
                        args,
                        call_id,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(StreamEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
            }) => {
                // May arrive before Done (Anthropic `message_start` /
                // `message_delta`) or after Done (OpenAI trailing usage
                // chunk) — always forward it.
                if tx
                    .send(LlmEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_creation_tokens,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(StreamEvent::Done { stop_reason }) => {
                if terminated {
                    continue;
                }
                flush_text_parts(&mut text_buffer, &mut think_block, &tx).await;
                if tx.send(LlmEvent::Done { stop_reason }).await.is_err() {
                    break;
                }
                terminated = true;
            }
            Ok(StreamEvent::Error { message }) => {
                if terminated {
                    continue;
                }
                if tx.send(LlmEvent::Error { message }).await.is_err() {
                    break;
                }
                terminated = true;
            }
            Err(err) => {
                if tx
                    .send(LlmEvent::Error {
                        message: err.to_string(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                break;
            }
        }
    }

    // Trailing flush (stream truncation): a provider that closes the SSE
    // stream without its terminal events — no `Done`, and for a thinking
    // block no `content_block_stop` — still delivered the text/thinking
    // deltas above. Emit their block-level parts before the pump ends so the
    // engine's collector does not lose content the user already saw — and an
    // open block is closed HERE, carrying its own credential, instead of
    // waiting for the step-end fold (which has no access to block order).
    // After a terminal event the buffers are already empty (flushed at
    // `Done`), so this is a no-op on the normal path.
    if !terminated {
        flush_text_parts(&mut text_buffer, &mut think_block, &tx).await;
    }
}

/// Assemble a core [`ThinkCredentials`] from a provider-emitted credential.
///
/// `source_model` is the model this adapter SENT the request as — by
/// definition the model that served the response, and the same string the
/// adapter compares a stored credential against when it decides whether to
/// replay it (thinking-replay C.2 cross-model isolation). A vendor that
/// echoes a differently-spelled model name (a dated snapshot suffix, a
/// proxy alias) must therefore not decide isolation: binding the credential
/// to the request model makes a self-issued credential string-identical to
/// the check by construction.
///
/// `stream_model` is diagnostics only — kept in the flow so an adapter's
/// reported name can be logged when it disagrees, never as the stored key.
pub(crate) fn assemble_think_credential(
    kind: ThinkCredentialWireKind,
    request_model: &str,
    stream_model: &str,
) -> ThinkCredentials {
    if !stream_model.is_empty() && stream_model != request_model {
        tracing::debug!(
            target: "mirri::llm",
            request_model,
            stream_model,
            "stream names a different model than the request; credentials bind to the request model"
        );
    }
    let kind = match kind {
        ThinkCredentialWireKind::Signature(signature) => ThinkCredentialKind::Signature(signature),
        ThinkCredentialWireKind::EncryptedContent(content) => {
            ThinkCredentialKind::EncryptedContent(content)
        }
        ThinkCredentialWireKind::RedactedData(data) => ThinkCredentialKind::RedactedData(data),
        ThinkCredentialWireKind::ThoughtSignature(signature) => {
            ThinkCredentialKind::ThoughtSignature(signature)
        }
    };
    ThinkCredentials {
        source_model: request_model.to_string(),
        kind,
    }
}

/// The thinking block currently open in the pump.
///
/// One thinking block = one `ThinkPart` on the engine side (thinking-replay
/// ADR-006), so the pump accumulates the block's text and holds the
/// credential the block was issued with until the block closes. Keeping the
/// credential here — rather than as a free-floating queue — is what makes a
/// credential's owner unambiguous when a stream cuts between blocks.
#[derive(Default)]
struct PendingThinkBlock {
    /// The open block's thinking text so far.
    text: String,
    /// The credential this block was issued with, if any.
    credential: Option<ThinkCredentials>,
}

/// Forward the accumulated text part and the open thinking block, in that
/// order, clearing both. The caller is responsible for ordering: the
/// block-level transcript interleaves `TextPart`/`ThinkPart`/`ToolCall` in
/// emission order, matching the provider's content-block order.
///
/// The thinking block is emitted when it has text OR a credential: a
/// credential-only block must land as its own `ThinkPart` (the engine pairs
/// the credential with it) or the credential would outlive the block it
/// belongs to.
async fn flush_text_parts(
    text_buffer: &mut String,
    think_block: &mut PendingThinkBlock,
    tx: &mpsc::Sender<LlmEvent>,
) {
    if !text_buffer.is_empty()
        && tx
            .send(LlmEvent::TextPart {
                text: std::mem::take(text_buffer),
            })
            .await
            .is_err()
    {
        return;
    }
    if !think_block.is_empty()
        && tx
            .send(LlmEvent::ThinkPart {
                text: std::mem::take(&mut think_block.text),
            })
            .await
            .is_err()
    {
        // Consumer dropped — nothing more to flush; the caller's next send
        // will detect the error and break the pump loop.
        return;
    }
    think_block.credential = None;
}

impl PendingThinkBlock {
    /// Whether the open block carries anything that must reach the engine as
    /// a block-level part.
    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.credential.is_none()
    }
}

// ---------------------------------------------------------------------------
// File-attachment inlining
// ---------------------------------------------------------------------------

/// Make user-message file attachments model-visible: the chat-completions
/// family of wire formats has no file part, so a `File` content part would
/// otherwise be silently dropped by every adapter's conversion.
///
/// Text attachments (`text/*` and the textual `application/*` types) are
/// inlined as an enveloped text part carrying the decoded content; binary
/// attachments become a descriptor placeholder naming what was attached (the
/// model can still acknowledge it and read it through file tools).
pub(crate) fn inline_file_attachments(parts: &[ContentPart]) -> Vec<ContentPart> {
    parts
        .iter()
        .map(|part| match part {
            ContentPart::File {
                data,
                name,
                media_type,
                size,
                ..
            } => ContentPart::Text {
                text: file_attachment_text(
                    data.as_deref(),
                    name.as_deref(),
                    media_type.as_deref(),
                    *size,
                ),
            },
            other => other.clone(),
        })
        .collect()
}

/// Render the model-visible text for one file attachment.
fn file_attachment_text(
    data: Option<&str>,
    name: Option<&str>,
    media_type: Option<&str>,
    size: Option<u64>,
) -> String {
    let name_attr = name
        .map(|name| format!(" name=\"{name}\""))
        .unwrap_or_default();
    let textual = media_type.is_none_or(is_textual_media_type);
    match data.filter(|_| textual).and_then(decode_data_url) {
        Some(decoded) => {
            let media_attr = media_type
                .map(|media| format!(" media-type=\"{media}\""))
                .unwrap_or_default();
            format!("<attachment{name_attr}{media_attr}>\n{decoded}\n</attachment>")
        }
        None if data.is_some() => format!(
            "[attachment{name_attr}: binary content ({}, {} bytes) not inlined]",
            media_type.unwrap_or("unknown media type"),
            size.unwrap_or(0)
        ),
        None => format!("[attachment{name_attr}: content unavailable]"),
    }
}

/// Whether a media type carries textual content the model can read inline.
fn is_textual_media_type(media_type: &str) -> bool {
    let media = media_type.trim().to_ascii_lowercase();
    media.starts_with("text/")
        || media.ends_with("+json")
        || media.ends_with("+xml")
        || matches!(
            media.as_str(),
            "application/json"
                | "application/xml"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
                | "application/javascript"
                | "application/typescript"
                | "application/x-sh"
                | "application/sql"
        )
}

/// Decode a `data:<mime>;base64,<payload>` URL to its UTF-8 content.
fn decode_data_url(data_url: &str) -> Option<String> {
    let (_, payload) = data_url.split_once(',')?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use mirri_core::message::ThinkCredentialKind;
    use mirri_kosong::provider::ThinkCredentialWireKind;

    use super::assemble_think_credential;

    #[test]
    fn should_bind_credentials_to_the_request_model_when_the_stream_omits_one() {
        let kind = ThinkCredentialWireKind::Signature("sig-1".into());
        let creds = assemble_think_credential(kind, "claude-sonnet-4-5", "");
        assert_eq!(creds.source_model, "claude-sonnet-4-5");
        assert_eq!(creds.kind, ThinkCredentialKind::Signature("sig-1".into()));
    }

    #[test]
    fn should_bind_credentials_to_the_request_model_when_the_stream_names_a_different_one() {
        // Given a vendor stream that reports the served model under a
        // different spelling than the request (a dated snapshot suffix, a
        // proxy alias)
        let kind = ThinkCredentialWireKind::EncryptedContent("enc-1".into());
        let creds = assemble_think_credential(kind, "gpt-5", "gpt-5-2026-01-01");

        // Then the credential's isolation key is the model WE asked for, the
        // one the replay-time isolation check compares against — a
        // self-issued credential can never be dropped for a spelling skew
        assert_eq!(creds.source_model, "gpt-5");
    }
}
