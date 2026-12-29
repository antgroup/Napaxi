//! Write-side session operations: append, replace turn segment, interrupt
//! flags, inject user message + attachments, remove latest user message,
//! and trace-message persistence.

use uuid::Uuid;

use crate::storage;

use super::store::{now_rfc3339, parse_session_key, read_record, write_record};
use super::types::{SessionAppendMessage, SessionMessage};

pub fn append_message(files_dir: &str, session_key_json: &str, role: &str, content: &str) -> bool {
    append_messages(
        files_dir,
        session_key_json,
        &[SessionAppendMessage {
            role: role.to_string(),
            content: content.to_string(),
            interrupted: false,
            turn_id: None,
        }],
    )
}

/// OpenClaw `#18069804b` — `before_message_write` 的 Napaxi 同态：在写盘前对
/// 非用户原意写入的 transcript 行做 credential 脱敏。`user` role 保留原样
/// （保留用户原意输入，避免把用户主动粘贴的 API key 强制替换为
/// `[REDACTED]` 影响显示与历史回看）；其余 role 走与 compaction preview 一
/// 致的脱敏规则集。`tool_calls` content 是 `{"calls":[{...}]}` JSON，走
/// `redact_sensitive_json` 对遗留 sensitive key 再兜一次底（arguments 已在
/// `ChatEvent::ToolCall` emit 路径脱敏）。静态私有函数，不引入 hook trait
/// 扩展点（单一行为不需要可注入扩展）。
fn redact_for_persistence(role: &str, content: String) -> String {
    // 避免在落盘前静默改写用户原意输入。
    if role == "user" {
        return content;
    }
    if role == "tool_calls" {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
            return serde_json::to_string(&crate::tool_registry::redact_sensitive_json(&value))
                .unwrap_or(content);
        }
        return content;
    }
    // reasoning / assistant / asking_human / turn_aborted —— 通用文本脱敏
    //（与 compaction preview 同源，匹配 Bearer / Anthropic / OpenAI /
    // GitHub / Slack / Google 前缀与 key=value 形态）。
    crate::context::redact_credentials_in_text(&content)
}

pub fn append_messages(
    files_dir: &str,
    session_key_json: &str,
    messages: &[SessionAppendMessage],
) -> bool {
    let Some(key) = parse_session_key(session_key_json) else {
        return false;
    };
    let Some(mut record) = read_record(files_dir, &key.thread_id) else {
        return false;
    };
    let now = now_rfc3339();
    for message in messages {
        let content = redact_for_persistence(&message.role, message.content.clone());
        if message.role == "user" || message.role == "assistant" {
            record.preview = content.chars().take(200).collect();
            if record.title.is_empty() && message.role == "user" {
                record.title = content.chars().take(80).collect();
            }
        }
        record.messages.push(SessionMessage {
            id: Uuid::new_v4().to_string(),
            role: message.role.clone(),
            content,
            created_at: now.clone(),
            interrupted: message.interrupted,
            turn_id: message.turn_id.clone(),
        });
    }
    record.updated_at = now;
    write_record(files_dir, &record)
}

/// Pop any trailing messages whose `turn_id` matches the given id, then append
/// `messages` (each stamped with `turn_id`). Lets callers checkpoint a turn's
/// partial state idempotently across many writes within the same turn.
pub fn replace_turn_segment(
    files_dir: &str,
    session_key_json: &str,
    turn_id: &str,
    messages: &[SessionAppendMessage],
) -> bool {
    let Some(key) = parse_session_key(session_key_json) else {
        return false;
    };
    let Some(mut record) = read_record(files_dir, &key.thread_id) else {
        return false;
    };
    while record
        .messages
        .last()
        .and_then(|message| message.turn_id.as_deref())
        == Some(turn_id)
    {
        record.messages.pop();
    }
    let now = now_rfc3339();
    for message in messages {
        let content = redact_for_persistence(&message.role, message.content.clone());
        if message.role == "user" || message.role == "assistant" {
            record.preview = content.chars().take(200).collect();
            if record.title.is_empty() && message.role == "user" {
                record.title = content.chars().take(80).collect();
            }
        }
        record.messages.push(SessionMessage {
            id: Uuid::new_v4().to_string(),
            role: message.role.clone(),
            content,
            created_at: now.clone(),
            interrupted: message.interrupted,
            turn_id: Some(turn_id.to_string()),
        });
    }
    record.updated_at = now;
    write_record(files_dir, &record)
}

/// Mark the last `asking_human` message whose `request_id` matches as
/// interrupted. Used when an in-flight ask_human is cancelled by session
/// shutdown so reloaded history renders the bubble as Cancelled, not Pending.
pub fn mark_asking_human_interrupted(
    files_dir: &str,
    session_key_json: &str,
    request_id: &str,
) -> bool {
    let Some(key) = parse_session_key(session_key_json) else {
        return false;
    };
    let Some(mut record) = read_record(files_dir, &key.thread_id) else {
        return false;
    };
    let Some(index) = record.messages.iter().rposition(|message| {
        if message.role != "asking_human" {
            return false;
        }
        serde_json::from_str::<serde_json::Value>(&message.content)
            .ok()
            .and_then(|value| {
                value
                    .get("request_id")
                    .and_then(|id| id.as_str().map(str::to_string))
            })
            .as_deref()
            == Some(request_id)
    }) else {
        return false;
    };
    record.messages[index].interrupted = true;
    record.updated_at = now_rfc3339();
    write_record(files_dir, &record)
}

pub fn inject_user_message(
    files_dir: &str,
    session_key_json: &str,
    message: &str,
    attachments_json: &str,
) -> bool {
    let Some(key) = parse_session_key(session_key_json) else {
        return false;
    };
    let Some(mut record) = read_record(files_dir, &key.thread_id) else {
        return false;
    };

    let user_index = record
        .messages
        .iter()
        .filter(|message| message.role == "user")
        .count() as i32;
    let now = now_rfc3339();
    record.messages.push(SessionMessage {
        id: Uuid::new_v4().to_string(),
        role: "user".to_string(),
        content: message.to_string(),
        created_at: now.clone(),
        interrupted: false,
        turn_id: None,
    });
    record.preview = message.chars().take(200).collect();
    if record.title.is_empty() {
        record.title = message.chars().take(80).collect();
    }
    record.updated_at = now;
    if !write_record(files_dir, &record) {
        return false;
    }

    let attachments_json = attachments_json.trim();
    if attachments_json.is_empty() || attachments_json == "[]" {
        return true;
    }
    storage::save_message_attachments(files_dir, &key.thread_id, user_index, attachments_json)
}

pub fn remove_latest_user_message(files_dir: &str, session_key_json: &str, message: &str) -> bool {
    let Some(key) = parse_session_key(session_key_json) else {
        return false;
    };
    let Some(mut record) = read_record(files_dir, &key.thread_id) else {
        return false;
    };
    let Some(index) = record
        .messages
        .iter()
        .rposition(|item| item.role == "user" && item.content == message)
    else {
        return false;
    };
    record.messages.remove(index);
    record.preview = record
        .messages
        .iter()
        .rev()
        .find(|item| item.role == "user" || item.role == "assistant")
        .map(|item| item.content.chars().take(200).collect())
        .unwrap_or_default();
    record.updated_at = now_rfc3339();
    write_record(files_dir, &record)
}

pub fn inject_user_message_handle(
    handle: i64,
    session_key_json: &str,
    message: &str,
    attachments_json: &str,
) -> bool {
    let Some(files_dir) = crate::runtime::files_dir_from_handle(handle) else {
        return false;
    };
    inject_user_message(&files_dir, session_key_json, message, attachments_json)
}

#[allow(dead_code)] // Reserved trace-append entry point for future session tooling.
pub fn append_trace_messages(
    files_dir: &str,
    session_key_json: &str,
    reasoning: &str,
    tool_calls: &[serde_json::Value],
) -> bool {
    let mut ok = true;
    if !reasoning.trim().is_empty() {
        ok &= append_message(files_dir, session_key_json, "reasoning", reasoning);
    }
    if !tool_calls.is_empty() {
        let mut payload = serde_json::json!({ "calls": tool_calls });
        super::cap_calls_payload(&mut payload);
        let content = payload.to_string();
        ok &= append_message(files_dir, session_key_json, "tool_calls", &content);
    }
    ok
}
