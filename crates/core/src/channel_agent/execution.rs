//! Select the execution policy before resolving media or preparing a session.

use super::{
    InboundRunContext, LOCAL_A2A_CHANNEL, json_string, media::attachments_json_from_channel_media,
};
use crate::runtime::{PeerRequest, run_peer_reply};
use crate::types::ChatEvent;

pub(super) fn is_peer_channel(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(LOCAL_A2A_CHANNEL)
}

pub(super) async fn stream_inbound(
    handle: i64,
    config_json: &str,
    context: &InboundRunContext,
    max_iterations: i32,
    mut emit: impl FnMut(String),
) {
    if is_peer_channel(&context.inbound.channel_name) {
        let result = match crate::a2a::peer_task_engine(handle) {
            Ok(engine) => {
                run_peer_reply(
                    &engine,
                    &context.session_key_json,
                    PeerRequest::Channel {
                        config_json,
                        message: &context.resolved.agent_input,
                        display_text: &context.resolved.display_text,
                        media: &context.inbound.media,
                    },
                    |event| emit(json_string(&event, "{}")),
                )
                .await
            }
            Err(_) => Err("local A2A execution is disabled".into()),
        };
        let event = match result {
            Ok(content) => ChatEvent::Response { content },
            Err(message) => ChatEvent::Error { message },
        };
        emit(json_string(&event, "{}"));
        return;
    }
    let attachments_json = attachments_json_from_channel_media(&context.inbound.media);
    crate::runtime::stream_to_session_with_display_handle(
        handle,
        config_json,
        &context.resolved.agent_id,
        &context.session_key_json,
        &context.resolved.agent_input,
        Some(&context.resolved.display_text),
        &attachments_json,
        max_iterations,
        emit,
    )
    .await;
}
