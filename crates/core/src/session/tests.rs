use super::*;
use crate::types::PlatformLlmConfig;
use chrono::Utc;
use serde_json::Value;

fn temp_files_dir(name: &str) -> String {
    let millis = Utc::now().timestamp_millis();
    std::env::temp_dir()
        .join(format!("napaxi_mobile_session_{name}_{millis}"))
        .display()
        .to_string()
}

fn config() -> PlatformLlmConfig {
    PlatformLlmConfig {
        provider: "openai".to_string(),
        api_key: "test".to_string(),
        base_url: None,
        model: "test-model".to_string(),
        system_prompt: String::new(),
        max_tokens: 1000,
        max_tool_iterations: 0,
        extra_headers: None,
        allowed_models: None,
        image_model: None,
        image_analysis_model: None,
        capability_configs: None,
        scene_prompt_config: None,
        ..PlatformLlmConfig::default()
    }
}

fn engine_handle(files_dir: &str) -> i64 {
    let config_json = serde_json::to_string(&config()).unwrap();
    let context_json = serde_json::json!({
        "platform": "test",
        "files_dir": files_dir,
        "native_library_dir": null,
    })
    .to_string();
    crate::runtime::create_engine_handle(&config_json, &context_json).unwrap()
}

#[test]
fn session_crud_and_history_work() {
    let files_dir = temp_files_dir("crud");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(&files_dir, &key_json, "user", "hello"));
    assert!(append_message(&files_dir, &key_json, "assistant", "hi"));

    let sessions = list_sessions(&files_dir, "agent-a", "user-a");
    assert!(sessions.contains(&key.thread_id));
    assert!(sessions.contains("\"message_count\":2"));

    let history = get_history(&files_dir, &key.thread_id);
    assert!(history.contains("\"role\":\"user\""));
    assert!(history.contains("\"content\":\"hi\""));
    assert_eq!(llm_history(&files_dir, &key.thread_id, 10).len(), 2);

    assert!(clear_session(&files_dir, &key_json));
    assert_eq!(get_history(&files_dir, &key.thread_id), "[]");
    assert!(delete_session(&files_dir, &key_json));
}

#[test]
fn existing_thread_keeps_its_original_identity_and_owner() {
    let files_dir = temp_files_dir("immutable-key");
    let created_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let created: SessionKey = serde_json::from_str(&created_json).unwrap();

    let reopened_json = create_session(
        &files_dir,
        "agent-a",
        "other-channel",
        "user-a",
        Some(&created.thread_id),
    );
    let reopened: SessionKey = serde_json::from_str(&reopened_json).unwrap();
    assert_eq!(reopened, created);

    let wrong_owner = create_session(
        &files_dir,
        "agent-b",
        "app",
        "user-b",
        Some(&created.thread_id),
    );
    assert!(wrong_owner.contains("different owner"));
}

#[test]
fn llm_history_keeps_trailing_user_message_for_current_turn() {
    let files_dir = temp_files_dir("trailing-user");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(
        &files_dir,
        &key_json,
        "user",
        "开发个贪食蛇"
    ));

    let history = llm_history(&files_dir, &key.thread_id, 10);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].role, "user");
    assert_eq!(history[0].content, "开发个贪食蛇");
}

#[test]
fn delete_session_if_empty_removes_ghost_but_keeps_used() {
    let files_dir = temp_files_dir("empty-hygiene");

    let ghost_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let ghost: SessionKey = serde_json::from_str(&ghost_json).unwrap();

    let used_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    assert!(append_message(&files_dir, &used_json, "user", "hello"));

    // Ghost session is removed; used session is kept.
    assert!(delete_session_if_empty(&files_dir, &ghost_json));
    assert!(!delete_session_if_empty(&files_dir, &used_json));

    let sessions = list_sessions(&files_dir, "agent-a", "user-a");
    assert!(!sessions.contains(&ghost.thread_id));

    // A second call on the now-missing ghost is a no-op.
    assert!(!delete_session_if_empty(&files_dir, &ghost_json));
}

#[test]
fn prune_empty_sessions_clears_only_ghosts() {
    let files_dir = temp_files_dir("prune-empty");

    create_session(&files_dir, "agent-a", "app", "user-a", None);
    create_session(&files_dir, "agent-a", "app", "user-a", None);
    let used_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    assert!(append_message(&files_dir, &used_json, "user", "hi"));

    assert_eq!(prune_empty_sessions(&files_dir, "agent-a", "user-a"), 2);

    let sessions = list_sessions(&files_dir, "agent-a", "user-a");
    assert!(sessions.contains("\"message_count\":1"));
    assert_eq!(prune_empty_sessions(&files_dir, "agent-a", "user-a"), 0);
}

#[test]
fn empty_agent_id_uses_runtime_default_scope() {
    let files_dir = temp_files_dir("default-agent");
    let key_json = create_session(&files_dir, "", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(&files_dir, &key_json, "user", "hello"));
    assert!(
        list_sessions(&files_dir, crate::runtime::DEFAULT_AGENT_ID, "user-a")
            .contains(&key.thread_id)
    );
    assert_eq!(list_sessions(&files_dir, "default", "user-a"), "[]");
}

#[test]
fn previous_default_agent_sessions_are_visible_in_runtime_default_scope() {
    let files_dir = temp_files_dir("previous-default-agent");
    let key_json = create_session(&files_dir, "default", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(
        &files_dir,
        &key_json,
        "user",
        "previous hello"
    ));
    assert!(
        list_sessions(&files_dir, crate::runtime::DEFAULT_AGENT_ID, "user-a")
            .contains(&key.thread_id)
    );
    assert!(get_history(&files_dir, &key.thread_id).contains("previous hello"));
}

#[test]
fn handle_wrappers_delegate_to_session_storage() {
    let dir = tempfile::tempdir().unwrap();
    let files_dir = dir.path().to_str().unwrap();
    let handle = engine_handle(files_dir);

    assert_eq!(
        create_session_handle(0, "agent-a", "app", "user-a", None),
        super::store::INVALID_HANDLE_JSON
    );
    assert_eq!(list_sessions_handle(0, "agent-a", "user-a"), "[]");

    let key_json = create_session_handle(handle, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();
    assert!(inject_user_message_handle(handle, &key_json, "hello", "[]"));

    let sessions = list_sessions_handle(handle, "agent-a", "user-a");
    assert!(sessions.contains(&key.thread_id));
    assert!(get_history_handle(handle, &key.thread_id).contains("\"content\":\"hello\""));
    assert!(get_history_page_handle(handle, &key.thread_id, None, 20).contains("hello"));

    assert!(clear_session_handle(handle, &key_json));
    assert_eq!(get_history_handle(handle, &key.thread_id), "[]");
    assert!(delete_session_handle(handle, &key_json));
    assert!(!delete_session_handle(0, &key_json));

    // SAFETY: `handle` was created in this test and is consumed exactly once here, satisfying `handle_consume`'s contract.
    let _ = unsafe { crate::runtime::handle_consume(handle) };
}

#[test]
fn trace_messages_are_persisted_for_ui_and_replayed_for_llm_context() {
    let files_dir = temp_files_dir("trace");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(&files_dir, &key_json, "user", "list files"));
    assert!(append_trace_messages(
        &files_dir,
        &key_json,
        "I should inspect the workspace.",
        &[serde_json::json!({
            "call_id": "call_1",
            "name": "shell",
            "arguments": "{\"command\":\"ls\"}",
            "result": "README.md"
        })]
    ));
    assert!(append_message(
        &files_dir,
        &key_json,
        "assistant",
        "README.md"
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let roles: Vec<_> = history
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item.get("role").and_then(Value::as_str))
        .collect();
    assert_eq!(roles, vec!["user", "reasoning", "tool_calls", "assistant"]);
    assert_eq!(llm_history(&files_dir, &key.thread_id, 10).len(), 2);
    let context_history = llm_context_history_all(&files_dir, &key.thread_id);
    let context_roles: Vec<_> = context_history
        .iter()
        .map(|message| message.role.as_str())
        .collect();
    assert_eq!(context_roles, vec!["user", "tool_calls", "assistant"]);
    let raw = crate::llm::openai_messages_from_mobile_history(&context_history);
    assert_eq!(raw[0]["role"].as_str(), Some("user"));
    assert_eq!(raw[1]["role"].as_str(), Some("assistant"));
    assert_eq!(
        raw[1]["reasoning_content"].as_str(),
        Some("I should inspect the workspace.")
    );
    assert_eq!(raw[1]["tool_calls"][0]["id"].as_str(), Some("call_1"));
    assert_eq!(
        raw[1]["tool_calls"][0]["function"]["name"].as_str(),
        Some("shell")
    );
    assert_eq!(raw[2]["role"].as_str(), Some("tool"));
    assert_eq!(raw[2]["tool_call_id"].as_str(), Some("call_1"));
    assert_eq!(raw[2]["content"].as_str(), Some("README.md"));
    assert_eq!(raw[3]["role"].as_str(), Some("assistant"));
}

#[test]
fn llm_context_does_not_attach_reasoning_across_turn_boundaries() {
    let files_dir = temp_files_dir("trace_turn_boundary");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_messages(
        &files_dir,
        &key_json,
        &[
            SessionAppendMessage {
                role: "reasoning".to_string(),
                content: "unrelated reasoning".to_string(),
                interrupted: false,
                turn_id: Some("turn-a".to_string()),
            },
            SessionAppendMessage {
                role: "tool_calls".to_string(),
                content: serde_json::json!({
                    "calls": [{
                        "call_id": "call_1",
                        "name": "shell",
                        "arguments": "{}",
                        "result": "ok"
                    }]
                })
                .to_string(),
                interrupted: false,
                turn_id: Some("turn-b".to_string()),
            },
        ]
    ));

    let context_history = llm_context_history_all(&files_dir, &key.thread_id);
    let raw = crate::llm::openai_messages_from_mobile_history(&context_history);
    assert!(raw[0].get("reasoning_content").is_none());
}

#[test]
fn llm_context_replay_skips_hidden_tools_and_repairs_invalid_trace() {
    let history = vec![SessionMessage {
        id: "m1".to_string(),
        role: "tool_calls".to_string(),
        content: serde_json::json!({
            "calls": [
                {
                    "call_id": "hidden",
                    "name": crate::skills::SKILL_LOAD_TOOL_NAME,
                    "arguments": "{}",
                    "result": "private implementation"
                },
                {
                    "call_id": "call_1",
                    "name": "web_search",
                    "arguments": "{\"q\":\"napaxi\"}",
                    "result": "result one"
                },
                {
                    "call_id": "call_1",
                    "name": "web_search",
                    "arguments": "{\"q\":\"duplicate\"}",
                    "result": "duplicate result"
                },
                {
                    "call_id": "call_2",
                    "name": "read_file",
                    "arguments": "{\"path\":\"README.md\"}"
                },
                {
                    "call_id": "delegation:agent",
                    "name": "delegate · agent",
                    "arguments": "please inspect",
                    "result": "delegated answer"
                }
            ]
        })
        .to_string(),
        created_at: Utc::now().to_rfc3339(),
        interrupted: false,
        turn_id: None,
    }];

    let raw = crate::llm::openai_messages_from_mobile_history(&history);

    assert_eq!(raw.len(), 4);
    assert_eq!(raw[0]["role"].as_str(), Some("assistant"));
    let tool_calls = raw[0]["tool_calls"].as_array().unwrap();
    assert_eq!(tool_calls.len(), 2);
    assert_eq!(tool_calls[0]["id"].as_str(), Some("call_1"));
    assert_eq!(tool_calls[1]["id"].as_str(), Some("call_2"));
    assert_eq!(raw[1]["role"].as_str(), Some("tool"));
    assert_eq!(raw[1]["content"].as_str(), Some("result one"));
    assert_eq!(raw[2]["role"].as_str(), Some("tool"));
    assert!(
        raw[2]["content"]
            .as_str()
            .unwrap()
            .contains("missing from persisted transcript")
    );
    assert_eq!(raw[3]["role"].as_str(), Some("assistant"));
    assert!(
        raw[3]["content"]
            .as_str()
            .unwrap()
            .contains("Prior tool observation")
    );
    let raw_text = serde_json::to_string(&raw).unwrap();
    assert!(!raw_text.contains("private implementation"));
    assert!(!raw_text.contains("duplicate result"));
}

#[test]
fn replace_turn_segment_overwrites_only_trailing_same_turn() {
    let files_dir = temp_files_dir("turn_replace");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(&files_dir, &key_json, "user", "do work"));
    assert!(replace_turn_segment(
        &files_dir,
        &key_json,
        "turn-a",
        &[SessionAppendMessage {
            role: "reasoning".to_string(),
            content: "partial".to_string(),
            interrupted: true,
            turn_id: None,
        }],
    ));
    assert!(replace_turn_segment(
        &files_dir,
        &key_json,
        "turn-a",
        &[
            SessionAppendMessage {
                role: "reasoning".to_string(),
                content: "final reasoning".to_string(),
                interrupted: false,
                turn_id: None,
            },
            SessionAppendMessage {
                role: "assistant".to_string(),
                content: "done".to_string(),
                interrupted: false,
                turn_id: None,
            },
        ],
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let items = history.as_array().unwrap();
    let roles: Vec<_> = items
        .iter()
        .filter_map(|item| item.get("role").and_then(Value::as_str))
        .collect();
    assert_eq!(roles, vec!["user", "reasoning", "assistant"]);
    assert_eq!(items[1]["content"].as_str(), Some("final reasoning"));
    assert!(items[1].get("interrupted").is_none());
}

#[test]
fn interrupted_tool_calls_message_projects_per_call_interrupted_flag() {
    let files_dir = temp_files_dir("tool_calls_interrupt");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_messages(
        &files_dir,
        &key_json,
        &[SessionAppendMessage {
            role: "tool_calls".to_string(),
            content: serde_json::json!({
                "calls": [
                    { "call_id": "c1", "name": "shell", "arguments": "{}", "result": "ok" },
                    { "call_id": "c2", "name": "shell", "arguments": "{}" }
                ]
            })
            .to_string(),
            interrupted: true,
            turn_id: Some("turn-x".to_string()),
        }],
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let item = &history.as_array().unwrap()[0];
    let payload: Value = serde_json::from_str(item["content"].as_str().unwrap()).unwrap();
    let calls = payload["calls"].as_array().unwrap();
    assert_eq!(calls[0]["call_id"], "c1");
    assert!(calls[0].get("interrupted").is_none());
    assert_eq!(calls[1]["call_id"], "c2");
    assert_eq!(calls[1]["interrupted"], Value::Bool(true));
}

#[test]
fn history_page_compacts_large_tool_results() {
    let files_dir = temp_files_dir("history_page_compact_tool_results");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();
    let large_result = "x".repeat(2000);

    assert!(append_messages(
        &files_dir,
        &key_json,
        &[
            SessionAppendMessage {
                role: "tool_calls".to_string(),
                content: serde_json::json!({
                    "calls": [
                        {
                            "call_id": "c1",
                            "name": "browser_snapshot",
                            "arguments": "{}",
                            "result": large_result,
                        }
                    ]
                })
                .to_string(),
                interrupted: false,
                turn_id: Some("turn-x".to_string()),
            },
            SessionAppendMessage {
                role: "assistant".to_string(),
                content: "done".to_string(),
                interrupted: false,
                turn_id: Some("turn-x".to_string()),
            },
        ],
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let full_payload: Value =
        serde_json::from_str(history[0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        full_payload["calls"][0]["result"].as_str().unwrap().len(),
        2000
    );

    let page: Value =
        serde_json::from_str(&get_history_page(&files_dir, &key.thread_id, None, 10)).unwrap();
    let item = &page["messages"].as_array().unwrap()[0];
    let payload: Value = serde_json::from_str(item["content"].as_str().unwrap()).unwrap();
    let call = &payload["calls"][0];
    assert_eq!(call["call_id"], "c1");
    assert_eq!(call["result_truncated"], Value::Bool(true));
    assert_eq!(call["result_chars"], serde_json::json!(2000));
    assert!(call["result"].as_str().unwrap().len() < 2000);
}

/// Build a JSON object whose only path has the requested Object/Array nesting
/// `depth` (root object counts as depth 1). Used to exercise the depth cap.
fn build_nested_object(depth: usize) -> serde_json::Value {
    let mut value = serde_json::json!({"leaf": "deep"});
    for _ in 1..depth {
        value = serde_json::json!({ "nested": value });
    }
    value
}

#[test]
fn cap_tool_result_string_replaces_deeply_nested_subtrees() {
    let input = build_nested_object(300);
    let raw = input.to_string();
    let capped = crate::session::cap_tool_result_string(&raw);
    let parsed: Value = serde_json::from_str(&capped).unwrap();
    let total_depth = measure_depth(&parsed);
    assert!(
        total_depth <= 256,
        "output depth must stay within the cap, got {total_depth}"
    );
    // The deepest kept subtree must be replaced with a marker carrying the
    // original subtree's local depth.
    let mut found = false;
    walk_values(&parsed, &mut |value| {
        if value.get("result_depth_truncated").and_then(Value::as_bool) == Some(true) {
            found = true;
            let original_depth = value
                .get("original_depth")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            assert!(
                original_depth > 0,
                "marker must record a positive original depth, got {original_depth}"
            );
        }
    });
    assert!(found, "expected at least one result_depth_truncated marker");
}

#[test]
fn cap_tool_result_string_preserves_shallow_and_non_json_strings() {
    // A flat plaintext string is left unchanged.
    let plain = "x".repeat(2000);
    assert_eq!(crate::session::cap_tool_result_string(&plain), plain);

    // A shallow JSON object (depth 1) round-trips with no replacement.
    let shallow = serde_json::json!({"a": "b"}).to_string();
    assert_eq!(crate::session::cap_tool_result_string(&shallow), shallow);

    // A structure whose depth is within the cap is preserved untouched. The
    // cap is set just below serde_json's default parse-time recursion limit
    // (see `TOOL_RESULT_MAX_DEPTH`); this `within_cap` value is one less than
    // the cap so the in-memory depth cap does not trip and the input round-
    // trips byte-for-byte.
    let within_cap = build_nested_object(125).to_string();
    assert_eq!(
        crate::session::cap_tool_result_string(&within_cap),
        within_cap
    );
}

#[test]
fn append_trace_messages_caps_deeply_nested_tool_results() {
    let files_dir = temp_files_dir("trace_caps_depth");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let deep_result = build_nested_object(300).to_string();
    let deep_arguments = build_nested_object(280).to_string();
    assert!(append_trace_messages(
        &files_dir,
        &key_json,
        "I should inspect the workspace.",
        &[serde_json::json!({
            "call_id": "call_1",
            "name": "shell",
            "arguments": deep_arguments,
            "result": deep_result,
        })]
    ));
    // Follow the trace with an assistant message so the trailing-tool_calls /
    // reasoning trimming in `get_history` does not drop the trace entry. This
    // mirrors `history_page_compacts_large_tool_results`, which appends a
    // sentinel `assistant` turn after the tool_calls segment.
    assert!(append_message(&files_dir, &key_json, "assistant", "done"));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let calls_entry = history
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["role"] == "tool_calls")
        .unwrap();
    let payload: Value = serde_json::from_str(calls_entry["content"].as_str().unwrap()).unwrap();
    let calls = payload["calls"].as_array().unwrap();
    let result_value: Value = serde_json::from_str(calls[0]["result"].as_str().unwrap()).unwrap();
    let args_value: Value = serde_json::from_str(calls[0]["arguments"].as_str().unwrap()).unwrap();
    assert!(
        measure_depth(&result_value) <= 256,
        "capped result depth must not exceed the cap"
    );
    assert!(
        measure_depth(&args_value) <= 256,
        "capped arguments depth must not exceed the cap"
    );
    // The depth cap replaces the deepest over-cap subtree with the marker
    // object; the outer structure is preserved, so the marker sits at the
    // replaced depth rather than the root. Walk the tree to confirm it is
    // present (mirrors the check in `cap_tool_result_string_replaces_deeply_nested_subtrees`).
    let assert_has_marker = |value: &Value, label: &str| {
        let mut found = false;
        walk_values(value, &mut |v| {
            if v.get("result_depth_truncated").and_then(Value::as_bool) == Some(true) {
                found = true;
            }
        });
        assert!(
            found,
            "{label} should contain a result_depth_truncated marker"
        );
    };
    assert_has_marker(&result_value, "capped result");
    assert_has_marker(&args_value, "capped arguments");
}

#[test]
fn history_page_truncates_deeply_nested_tool_results() {
    let files_dir = temp_files_dir("history_page_truncates_deep_tool_results");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let deep_result = build_nested_object(300).to_string();
    assert!(append_messages(
        &files_dir,
        &key_json,
        &[
            SessionAppendMessage {
                role: "tool_calls".to_string(),
                content: serde_json::json!({
                    "calls": [{
                        "call_id": "c1",
                        "name": "shell",
                        "arguments": "{}",
                        "result": deep_result,
                    }]
                })
                .to_string(),
                interrupted: false,
                turn_id: Some("turn-x".to_string()),
            },
            // Sentinel assistant turn so the trailing-tool_calls trim in
            // `get_history` keeps the tool_calls segment (mirrors
            // `history_page_compacts_large_tool_results`).
            SessionAppendMessage {
                role: "assistant".to_string(),
                content: "done".to_string(),
                interrupted: false,
                turn_id: Some("turn-x".to_string()),
            },
        ],
    ));

    // The full history view (non-page) goes through project_tool_calls_for_history_page,
    // which now applies the depth cap before the text compaction step.
    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let item = &history.as_array().unwrap()[0];
    let payload: Value = serde_json::from_str(item["content"].as_str().unwrap()).unwrap();
    let call = &payload["calls"][0];
    let result_string = call["result"].as_str().unwrap();
    let result_value: Value = serde_json::from_str(result_string).unwrap();
    assert!(
        measure_depth(&result_value) <= 256,
        "page result depth must not exceed the cap"
    );
    // The depth cap replaces the deepest over-cap subtree with the marker
    // object; the outer structure is preserved, so the marker sits at the
    // replaced depth rather than the root. Walk the tree to confirm.
    let mut found = false;
    walk_values(&result_value, &mut |v| {
        if v.get("result_depth_truncated").and_then(Value::as_bool) == Some(true) {
            found = true;
        }
    });
    assert!(
        found,
        "page result should contain a result_depth_truncated marker"
    );

    // The page projection additionally applies the result_truncated preview
    // cap on top of the depth-capped string. The depth cap leaves the marker
    // at the deepest (final) level of the result JSON, which the
    // preview-length compaction then truncates out of the leading preview —
    // so we assert the projection recorded the truncation flag rather than
    // expecting the marker text to surface in the leading characters.
    let page: Value =
        serde_json::from_str(&get_history_page(&files_dir, &key.thread_id, None, 10)).unwrap();
    let page_item = &page["messages"].as_array().unwrap()[0];
    let page_payload: Value = serde_json::from_str(page_item["content"].as_str().unwrap()).unwrap();
    let page_call = &page_payload["calls"].as_array().unwrap()[0];
    assert_eq!(
        page_call["result_truncated"],
        Value::Bool(true),
        "page projection should flag the depth-capped result as truncated"
    );
    let page_result = page_call["result"].as_str().unwrap();
    assert!(
        page_result.len() < result_string.len(),
        "page result preview ({}) should be shorter than the depth-capped result ({})",
        page_result.len(),
        result_string.len()
    );
}

fn measure_depth(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            let max = map.values().map(measure_depth).max().unwrap_or(0);
            max + 1
        }
        Value::Array(items) => {
            let max = items.iter().map(measure_depth).max().unwrap_or(0);
            max + 1
        }
        _ => 0,
    }
}

fn walk_values<F: FnMut(&Value)>(value: &Value, visit: &mut F) {
    visit(value);
    match value {
        Value::Object(map) => {
            for (_, child) in map {
                walk_values(child, visit);
            }
        }
        Value::Array(items) => {
            for child in items {
                walk_values(child, visit);
            }
        }
        _ => {}
    }
}

#[test]
fn inject_user_message_persists_message_and_attachments() {
    let files_dir = temp_files_dir("inject");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(inject_user_message(&files_dir, &key_json, "first", "[]"));
    assert!(inject_user_message(
        &files_dir,
        &key_json,
        "second",
        r#"[{"name":"notes.txt","path":"/workspace/notes.txt"}]"#
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let messages = history.as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].get("attachments").is_none());
    assert_eq!(
        messages[1]["attachments"][0]["filename"].as_str(),
        Some("notes.txt")
    );
    assert_eq!(
        messages[1]["attachments"][0]["sandbox_path"].as_str(),
        Some("/workspace/notes.txt")
    );
}

#[test]
fn history_page_uses_before_cursor() {
    let files_dir = temp_files_dir("page");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();
    for idx in 0..5 {
        assert!(append_message(
            &files_dir,
            &key_json,
            "user",
            &format!("message-{idx}")
        ));
    }

    let page: Value =
        serde_json::from_str(&get_history_page(&files_dir, &key.thread_id, None, 2)).unwrap();
    assert_eq!(page["has_more"], true);
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);

    let before = page["next_before"].as_str().unwrap();
    let older: Value = serde_json::from_str(&get_history_page(
        &files_dir,
        &key.thread_id,
        Some(before),
        2,
    ))
    .unwrap();
    assert_eq!(older["messages"].as_array().unwrap().len(), 2);
}

// ---------------------------------------------------------------------------
// `before_message_write` redaction (idea ref: OpenClaw #18069804b).
//
// Non-`user` transcript lines persisted through `append_messages` /
// `replace_turn_segment` are run through `redact_for_persistence` before the
// on-disk `record.messages.push(...)` so credentials never survive the
// write. `user` role content is preserved verbatim (B1).
// ---------------------------------------------------------------------------

/// Pull a specific message's `content` (string) out of `get_history` JSON.
fn history_content_at(history: &Value, role: &str) -> String {
    let item = history
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item.get("role").and_then(Value::as_str) == Some(role))
        .unwrap_or_else(|| panic!("no message with role `{role}` in history"));
    item["content"].as_str().unwrap().to_string()
}

#[test]
fn append_messages_redacts_reasoning_role() {
    // B-AC1: a credential leaked into a `reasoning` line is redacted on write
    // (compaction-preview semantics), so the persisted transcript carries the
    // `[REDACTED]` placeholder instead of the raw bearer token.
    let files_dir = temp_files_dir("redact_reasoning");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_message(
        &files_dir,
        &key_json,
        "reasoning",
        "I will use Authorization: Bearer abc12345xyz to call the upstream API.",
    ));

    // `get_history()` runs `trim_incomplete_tail`, which drops trailing
    // `reasoning` rows, so the redacted content is only observable on the
    // on-disk record directly.
    let record = super::store::read_record(&files_dir, &key.thread_id).expect("record");
    let reasoning = record
        .messages
        .iter()
        .find(|message| message.role == "reasoning")
        .expect("reasoning persisted");
    let content = &reasoning.content;
    assert!(
        content.contains("Bearer [REDACTED]"),
        "reasoning content redacted: {content}"
    );
    assert!(
        !content.contains("abc12345xyz"),
        "raw bearer token must not survive write_redact: {content}"
    );
}

#[test]
fn append_messages_redacts_assistant_role() {
    // B-AC2 (via `append_messages`): a GitHub PAT pattern in an `assistant`
    // message is replaced with `ghp_[REDACTED]` on the persisted record.
    let files_dir = temp_files_dir("redact_assistant");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let token = format!("ghp_{}", "a".repeat(16));
    assert!(append_message(
        &files_dir,
        &key_json,
        "assistant",
        &format!("Storing token {token} for later use."),
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let content = history_content_at(&history, "assistant");
    assert!(
        content.contains("ghp_[REDACTED]"),
        "assistant content redacted: {content}"
    );
    assert!(
        !content.contains(&token),
        "raw github PAT must not survive write_redact: {content}"
    );
}

#[test]
fn append_messages_redacts_asking_human_and_turn_aborted_roles() {
    // Same semantics for `asking_human` and `turn_aborted` (general text
    // redaction path, B1).
    let files_dir = temp_files_dir("redact_asking_human_turn_aborted");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    assert!(append_messages(
        &files_dir,
        &key_json,
        &[
            SessionAppendMessage {
                role: "asking_human".to_string(),
                content: "Please confirm key=sk-ant-realsuk1234567890123 for the run.".to_string(),
                interrupted: false,
                turn_id: None,
            },
            SessionAppendMessage {
                role: "turn_aborted".to_string(),
                content: "Aborted after leaking Bearer 1234567890abcdef in trace.".to_string(),
                interrupted: false,
                turn_id: None,
            },
        ]
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let asking = history_content_at(&history, "asking_human");
    assert!(
        asking.contains("sk-ant-[REDACTED]"),
        "asking_human content redacted: {asking}"
    );
    assert!(
        !asking.contains("sk-ant-realsuk1234567890123"),
        "asking_human must not leak the key: {asking}"
    );
    // `turn_aborted` is filtered out of `get_history` (only a subset of roles
    // is emitted there) — verify it on the on-disk record directly.
    let record = super::store::read_record(&files_dir, &key.thread_id).expect("record");
    let aborted = record
        .messages
        .iter()
        .find(|message| message.role == "turn_aborted")
        .expect("turn_aborted persisted");
    assert!(
        aborted.content.contains("Bearer [REDACTED]"),
        "turn_aborted redacted: {}",
        aborted.content
    );
    assert!(
        !aborted.content.contains("1234567890abcdef"),
        "turn_aborted must not leak the bearer: {}",
        aborted.content
    );
}

#[test]
fn replace_turn_segment_redacts_assistant_role() {
    // B-AC2 via `replace_turn_segment`: turn-segmented writes also feed
    // through `redact_for_persistence` at the common write loop.
    let files_dir = temp_files_dir("redact_replace_turn");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let token = format!("ghp_{}", "b".repeat(16));
    assert!(replace_turn_segment(
        &files_dir,
        &key_json,
        "turn-a",
        &[SessionAppendMessage {
            role: "assistant".to_string(),
            content: format!("Persisted credential: {token}"),
            interrupted: false,
            turn_id: None,
        }],
    ));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let content = history_content_at(&history, "assistant");
    assert!(
        content.contains("ghp_[REDACTED]"),
        "replace_turn_segment assistant content redacted: {content}"
    );
    assert!(
        !content.contains(&token),
        "replace_turn_segment must not leak the raw PAT: {content}"
    );
}

#[test]
fn append_messages_preserves_user_role_verbatim() {
    // B-AC3: user-supplied content is NOT redacted on write (B1 keeps user
    // intent verbatim even if the user pasted a credential into the prompt).
    let files_dir = temp_files_dir("preserve_user");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let original = "Authorization: Bearer xyzabc12345 from the user";
    assert!(append_message(&files_dir, &key_json, "user", original));

    let history: Value = serde_json::from_str(&get_history(&files_dir, &key.thread_id)).unwrap();
    let content = history_content_at(&history, "user");
    assert_eq!(
        content, original,
        "user role must persist verbatim, got: {content}"
    );
}

#[test]
fn append_message_redacts_tool_calls_sensitive_keys() {
    // B-AC4: `tool_calls` transcript JSON is passed through
    // `redact_sensitive_json` so any sensitive key still present at the
    // outer object tree is replaced with `[REDACTED]`. `arguments` is
    // already redacted by the `ChatEvent::ToolCall` emit path
    // (`redact_tool_arguments_json`), so this belt-and-suspenders pass focuses
    // on the outer call dict: e.g. a stray `api_key` field on a call entry is
    // redacted by `redact_sensitive_json`'s recursive key match.
    let files_dir = temp_files_dir("redact_tool_calls");
    let key_json = create_session(&files_dir, "agent-a", "app", "user-a", None);
    let key: SessionKey = serde_json::from_str(&key_json).unwrap();

    let payload = serde_json::json!({
        "calls": [{
            "call_id": "c1",
            "name": "shell",
            "arguments": "{}",
            "api_key": "sk-realsuk123456789012345678901"
        }]
    })
    .to_string();
    assert!(append_message(
        &files_dir,
        &key_json,
        "tool_calls",
        &payload
    ));

    // `get_history()` runs `trim_incomplete_tail`, which drops trailing
    // `tool_calls` rows, so parse the redacted content off the on-disk record
    // directly rather than the trimmed history view.
    let record = super::store::read_record(&files_dir, &key.thread_id).expect("record");
    let tool_calls = record
        .messages
        .iter()
        .find(|message| message.role == "tool_calls")
        .expect("tool_calls persisted");
    let parsed: Value = serde_json::from_str(&tool_calls.content).unwrap();
    let call = &parsed["calls"][0];
    assert_eq!(
        call["api_key"].as_str(),
        Some("[REDACTED]"),
        "api_key field on tool_calls call entry must be redacted: {call}"
    );
    assert!(
        !call["api_key"].as_str().unwrap().contains("sk-realsuk"),
        "raw sk- key body must not survive: {call}"
    );
    assert_eq!(
        call["arguments"].as_str(),
        Some("{}"),
        "non-sensitive arguments field is preserved untouched"
    );
}
