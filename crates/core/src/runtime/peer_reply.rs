//! Execution boundary for inbound A2A work. A peer gets a single model reply.
//! Never enter the owner turn pipeline here: even a turn with zero registered
//! tools can load workspace prompts, run an agent engine or update memory.

use base64::Engine as _;
use serde_json::{Value, json};

use super::{Engine, handle::parse_config};
use crate::a2a::types::A2ATaskRequest;
use crate::channel::ChannelMedia;
use crate::llm::{self, LlmStreamEvent};
use crate::session::{self, SessionAppendMessage};
use crate::types::ChatEvent;

pub(crate) enum PeerRequest<'a> {
    Task(&'a A2ATaskRequest),
    Channel {
        config_json: &'a str,
        message: &'a str,
        display_text: &'a str,
        media: &'a [ChannelMedia],
    },
}

// Only take content carried in the message. Never resolve URIs or path-like
// metadata on the receiving device, even if the peer is paired and signed.
struct InlineAttachment<'a> {
    mime: Option<&'a str>,
    text: Option<&'a str>,
    data: Option<&'a str>,
}

fn field<'a>(raw: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| raw.get(key)?.as_str())
        .map(str::trim)
}

impl PeerRequest<'_> {
    fn content(&self) -> Value {
        match self {
            Self::Task(task) => peer_content(
                &task.message,
                task.artifacts.iter().map(|artifact| InlineAttachment {
                    mime: Some(artifact.mime_type.trim()),
                    text: artifact.text.as_deref(),
                    data: field(&artifact.metadata, &["dataBase64", "data_base64"]),
                }),
            ),
            Self::Channel { message, media, .. } => peer_content(
                message,
                media.iter().map(|item| {
                    let raw = item.raw.as_ref().unwrap_or(&Value::Null);
                    InlineAttachment {
                        mime: item.mime_type.as_deref().map(str::trim),
                        text: field(raw, &["extractedText", "extracted_text", "text"]),
                        data: field(raw, &["dataBase64", "data_base64"]),
                    }
                }),
            ),
        }
    }
}

const MAX_INLINE_BYTES: usize = 12 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 20;

fn peer_content<'a>(
    message: &str,
    attachments: impl Iterator<Item = InlineAttachment<'a>>,
) -> Value {
    let mut text = message.to_owned();
    let mut images = Vec::new();
    // Apply the inline budget to the whole turn, before allocating decoded data.
    let mut remaining = MAX_INLINE_BYTES;
    for attachment in attachments.take(MAX_ATTACHMENTS) {
        if let Some(body) = attachment
            .text
            .filter(|s| !s.trim().is_empty() && s.len() <= remaining)
        {
            remaining -= body.len();
            text.push_str("\n\n");
            text.push_str(body);
        }
        let (Some(mime), Some(data)) = (attachment.mime, attachment.data) else {
            continue;
        };
        if !matches!(
            mime,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) || data.is_empty()
            || data.len() > remaining
            || base64::engine::general_purpose::STANDARD
                .decode(data)
                .is_err()
        {
            continue;
        }
        remaining -= data.len();
        images.push(json!({
            "type": "image_url",
            "image_url": {"url": format!("data:{mime};base64,{data}")},
        }));
    }
    if images.is_empty() {
        return Value::String(text);
    }
    images.insert(0, json!({"type": "text", "text": text}));
    Value::Array(images)
}

pub(crate) async fn run_peer_reply(
    engine: &Engine,
    session_key: &str,
    request: PeerRequest<'_>,
    mut emit: impl FnMut(ChatEvent),
) -> Result<String, String> {
    let (config, display, stream) = match &request {
        PeerRequest::Task(task) => (engine.config(), task.message.as_str(), false),
        PeerRequest::Channel {
            config_json,
            display_text,
            ..
        } => (
            parse_config(config_json).map_err(|_| "invalid A2A model configuration")?,
            *display_text,
            true,
        ),
    };
    let mut config = engine.config_with_capabilities(config);
    config.system_prompt = "Reply to the peer using only the supplied message and inline content. \
        You have no tools or access to the owner's data. Return only the reply text."
        .into();
    let messages = [json!({"role": "user", "content": request.content()})];
    let turn = engine.begin_session_turn(session_key);
    let cancelled = || engine.is_turn_cancelled(&turn);
    // An empty tool schema AND no dispatcher. Keep normal provider admission
    // and cancellation, but never send session history or provider errors back.
    let reply = crate::capabilities::with_admission_sink(engine.admission_sink(), async {
        if stream {
            llm::stream_turn_with_raw_messages(
                &config,
                &messages,
                &[],
                |event| match event {
                    LlmStreamEvent::ResponseDelta(content) => {
                        emit(ChatEvent::ResponseDelta { content })
                    }
                    LlmStreamEvent::StreamReset { reason } => {
                        emit(ChatEvent::StreamReset { reason })
                    }
                    _ => {}
                },
                cancelled,
            )
            .await
        } else {
            llm::complete_turn_with_raw_messages(&config, &messages, &[]).await
        }
    })
    .await
    .map_err(|_| "A2A model request failed")?;
    if cancelled() {
        return Err("A2A task cancelled".into());
    }
    if !reply.tool_calls.is_empty() {
        return Err("A2A peer tasks cannot invoke tools".into());
    }
    // Session state is a display transcript, never model input.
    if !session::append_messages(
        engine.files_dir(),
        session_key,
        &[
            SessionAppendMessage {
                role: "user".into(),
                content: display.into(),
                ..Default::default()
            },
            SessionAppendMessage {
                role: "assistant".into(),
                content: reply.content.clone(),
                ..Default::default()
            },
        ],
    ) {
        return Err("failed to save A2A transcript".into());
    }
    Ok(reply.content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_content_ignores_invalid_images_and_limits_inline_input() {
        let image = |mime, data| InlineAttachment {
            mime: Some(mime),
            data: Some(data),
            text: None,
        };
        let oversized = "A".repeat(MAX_INLINE_BYTES + 4);
        let invalid = [
            image("image/svg+xml", "AQID"),
            image("image/png", "not base64"),
            image("image/jpeg", &oversized),
        ];
        assert_eq!(peer_content("hello", invalid.into_iter()), json!("hello"));
        let notes = (0..=MAX_ATTACHMENTS).map(|_| InlineAttachment {
            mime: None,
            data: None,
            text: Some("note"),
        });
        assert_eq!(
            peer_content("hello", notes),
            json!(format!("hello{}", "\n\nnote".repeat(MAX_ATTACHMENTS)))
        );
    }
}
