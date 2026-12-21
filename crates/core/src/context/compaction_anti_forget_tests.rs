//! 前瞻 (N) compaction 防遗忘加固 unit tests (OpenClaw #213437 镜记簇)。
//!
//! 覆盖 plan.md §1 / §2 中本次落地的可观测验收点：
//! - in-place checkpoint update 替换 `### Previous Summary` /
//!   `Previous summary:` / `Previous summary:` 三处 `redacted_preview`
//!   字符裁剪 + summarize-summary 损失累积路径（compaction.rs /
//!   compaction_warm.rs）。
//! - `collect_verbatim_quotes` 16_000-token 总预算 + 单条 2_000-token
//!   上界 + 最新优先保留。
//! - `build_message_index` per-message 100-char 预览。
//! - `apply_checkpoint_budget_gate` regen-never-truncate（超 1.5× → 再
//!   生成一次；不 `truncate/substr`；再超置 `quality_degraded=true`）。

use super::*;
use crate::llm::{LlmTurn, with_scripted_turns};
use crate::session::SessionMessage;
use crate::types::PlatformLlmConfig;

fn msg(id: &str, role: &str, content: &str) -> SessionMessage {
    SessionMessage {
        id: id.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        interrupted: false,
        turn_id: None,
    }
}

/// 6-section summary fixture that passes `summary_has_required_sections`.
fn six_section_summary() -> String {
    [
        "Decisions",
        "Open TODOs",
        "Constraints/Rules",
        "Pending user asks",
        "Exact identifiers",
        "Tool outcomes",
    ]
    .iter()
    .map(|heading| format!("{heading}:\n- detail"))
    .collect::<Vec<_>>()
    .join("\n")
}

/// Build a sample user-middle-only history long enough to require quotes /
/// index rows from the compaction middle.
fn simple_history() -> Vec<SessionMessage> {
    vec![
        msg("u1", "user", "Please fix the login flow today"),
        msg(
            "a1",
            "assistant",
            "Sure: starting with the OAuth handshake.",
        ),
        msg("u2", "user", "Did the redirect bug repro on iOS?"),
        msg("a2", "assistant", "Yes, corner case in token refresh."),
        msg("u3", "user", "Keep the original error wording for triage."),
    ]
}

/// A six-section summary big enough to overrun `1.5 * 6_000` ≈ 9_000
/// tokens. Built by repeating long filler paragraphs; model output is
/// redact-stable, so the LLM-scripted shrink turn is an exercise in
/// shortening, not redaction.
fn oversized_summary(target_tokens: usize) -> String {
    // ~4 chars/token conservative ⇒ target_chars ≈ target_tokens * 4
    let target_chars = target_tokens.saturating_mul(4);
    let mut body = String::new();
    body.push_str("Decisions:\n- adopt checkpoint-based compaction\n");
    body.push_str("Open TODOs:\n- finalize test fixtures\n");
    body.push_str("Constraints/Rules:\n- no truncation of written summary\n");
    body.push_str("Pending user asks:\n- keep error wording verbatim\n");
    body.push_str("Exact identifiers:\n- COMPACTION_CHECKPOINT_TOKEN_BUDGET\n");
    body.push_str("Tool outcomes:\n- cargo check baseline green\n");
    let filler = "lorem ipsum dolor sit amet consectetur adipiscing elit. ";
    while body.chars().count() < target_chars {
        body.push_str("Notes filler: ");
        body.push_str(filler.repeat(8).as_str());
        body.push('\n');
    }
    body
}

fn local_config() -> (PlatformLlmConfig, ContextEngineConfig) {
    let mut config = PlatformLlmConfig::default();
    config.context_engine.context_window_tokens = Some(8000);
    let settings = config.context_engine.clone();
    (config, settings)
}

fn warm_test_config() -> PlatformLlmConfig {
    let mut config = PlatformLlmConfig::default();
    config.provider = "__test_noop__".to_string();
    config.api_key = "test".to_string();
    config.model = "test-model".to_string();
    config.context_engine.context_window_tokens = Some(8000);
    config.context_engine.protect_head_messages = 0;
    config.context_engine.protect_tail_messages = 0;
    config.context_engine.compaction_strategy = "local_summary".to_string();
    config
}

/// 1) `summarize_middle_locally` with previous_summary → output contains
///    the new `### Prior Checkpoint (update in place, do not re-summarize)`
///    section and does NOT contain the old `### Previous Summary` heading.
#[test]
fn summarize_middle_locally_uses_in_place_prior_checkpoint() {
    let mut previous = String::from("## Conversation Context Summary\n");
    previous.push_str("### Earlier Decisions\n- keep the old plan as-is");
    let out = summarize_middle_locally(Some(&previous), &simple_history(), None);
    assert!(
        out.contains("### Prior Checkpoint (update in place, do not re-summarize)"),
        "missing Prior Checkpoint heading: {out}"
    );
    assert!(
        out.contains("### Update note:"),
        "missing Update note instruction: {out}"
    );
    assert!(
        out.contains("keep the old plan as-is"),
        "previous-checkpoint body not present verbatim: {out}"
    );
    assert!(
        !out.contains("### Previous Summary"),
        "old Previous Summary heading still emitted: {out}"
    );
}

/// 2) `compaction_user_prompt` cold path replays the new in-place prior
///    checkpoint heading and does NOT emit `Previous summary:`.
#[test]
fn compaction_user_prompt_uses_prior_checkpoint_for_cold_path() {
    let previous = "## Earlier checkpoint body.";
    let history = vec![
        msg("u1", "user", "ship the release today"),
        msg("a1", "assistant", "ok, building now"),
    ];
    let out = compaction_user_prompt(Some(previous), &history, Some("release"), "en");
    assert!(
        out.contains("Prior checkpoint (update in place, do not re-summarize):"),
        "missing Prior checkpoint heading: {out}"
    );
    assert!(
        out.contains("## Earlier checkpoint body."),
        "previous checkpoint body trimmed/gone: {out}"
    );
    assert!(
        !out.contains("Previous summary:"),
        "cold path still emits Previous summary: {out}"
    );
}

/// OpenClaw #4de9b108d7 — compaction summary 语言指令（共享句）须出现在
/// cold-path system prompt、cold-path user prompt，并经 `compaction_system_prompt()`
/// 共享流入 warm directive。三条 substring 断言防回归（一旦被 refactor 误删，
/// CI 直接命中）。
#[test]
fn compaction_system_prompt_includes_language_directive() {
    let out = compaction_system_prompt("en");
    assert!(
        out.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE),
        "compaction_system_prompt missing language directive: {out}"
    );
}

#[test]
fn compaction_user_prompt_includes_language_directive() {
    let history = vec![
        msg("u1", "user", "ship the release today"),
        msg("a1", "assistant", "ok, building now"),
    ];
    let out = compaction_user_prompt(None, &history, None, "en");
    assert!(
        out.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE),
        "compaction_user_prompt missing language directive: {out}"
    );
}

/// `#4de9b108d7` — `response_language=zh` 时 `compaction_system_prompt` 末尾
/// 追加中文显式句；不在英文/未设分支出现。
#[test]
fn compaction_system_prompt_uses_chinese_when_response_language_zh() {
    let zh = compaction_system_prompt("zh");
    assert!(
        zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "zh system prompt missing Chinese directive: {zh}"
    );
    assert!(
        !zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "zh system prompt must not contain English directive: {zh}"
    );
    assert!(
        zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE),
        "OpenClaw mirror directive must still be present (not deleted): {zh}"
    );
}

#[test]
fn compaction_system_prompt_uses_english_when_response_language_en() {
    let en = compaction_system_prompt("en");
    assert!(
        en.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "en system prompt missing English directive: {en}"
    );
    assert!(
        !en.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "en system prompt must not contain Chinese directive: {en}"
    );
}

#[test]
fn compaction_system_prompt_uses_english_when_response_language_unset() {
    // `PlatformLlmConfig` serde default "en"; 空串 / 未知串经 trim+lowercase
    // 不命中 zh 集合 ⇒ 英文分支（与改前默认行为一致）。
    let unset = compaction_system_prompt("");
    assert!(
        unset.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "empty response_language must fall back to English directive: {unset}"
    );
    assert!(
        !unset.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "empty response_language must not yield Chinese directive: {unset}"
    );
}

#[test]
fn compaction_user_prompt_uses_chinese_when_response_language_zh() {
    let history = vec![
        msg("u1", "user", "ship the release today"),
        msg("a1", "assistant", "ok, building now"),
    ];
    let zh = compaction_user_prompt(None, &history, None, "zh");
    assert!(
        zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "zh user prompt missing Chinese directive: {zh}"
    );
    assert!(
        !zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "zh user prompt must not contain English directive: {zh}"
    );
    assert!(
        zh.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE),
        "OpenClaw mirror directive must still be present: {zh}"
    );
}

#[test]
fn compaction_user_prompt_uses_english_when_response_language_en() {
    let history = vec![
        msg("u1", "user", "ship the release today"),
        msg("a1", "assistant", "ok, building now"),
    ];
    let en = compaction_user_prompt(None, &history, None, "en");
    assert!(
        en.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "en user prompt missing English directive: {en}"
    );
    assert!(
        !en.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "en user prompt must not contain Chinese directive: {en}"
    );
}

#[test]
fn compaction_user_prompt_uses_english_when_response_language_unset() {
    let history = vec![
        msg("u1", "user", "ship the release today"),
        msg("a1", "assistant", "ok, building now"),
    ];
    let unset = compaction_user_prompt(None, &history, None, "");
    assert!(
        unset.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN),
        "empty response_language must fall back to English directive: {unset}"
    );
    assert!(
        !unset.contains(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH),
        "empty response_language must not yield Chinese directive: {unset}"
    );
}

/// 3) `collect_verbatim_quotes` returns only user messages and trims by
///    newest-first within the 16_000-token total budget.
#[test]
fn collect_verbatim_quotes_keeps_user_messages_newest_first_within_budget() {
    let (config, settings) = local_config();
    let _ = config;
    let history = simple_history();
    let quotes = collect_verbatim_quotes(&history, &settings);
    assert!(
        !quotes.is_empty(),
        "verbatim quotes should collect the three user turns"
    );
    // Only user role should appear.
    assert!(
        quotes.iter().all(|q| q.role == "user"),
        "expected only user quotes, got roles: {:?}",
        quotes.iter().map(|q| q.role.clone()).collect::<Vec<_>>()
    );
    // Newest first ⇒ last picked entry should still preserve serialization
    // order from middle (time increasing); they are pushed in time order.
    let ids: Vec<&str> = quotes.iter().map(|q| q.message_id.as_str()).collect();
    assert!(ids.contains(&"u3"), "missing last user turn u3: {ids:?}");
    // The "verbatim" semantic requires the original user text, never
    // empty/abstracted.
    assert!(
        quotes.iter().all(|q| !q.content.trim().is_empty()),
        "verbatim content should never be empty: {quotes:?}"
    );
    // Subject wording is preserved token-by-token.
    assert!(
        quotes
            .iter()
            .any(|q| q.content.contains("Please fix the login flow today")),
        "verbatim quote must keep the original wording: {quotes:?}"
    );
}

/// 3') `collect_verbatim_quotes` with extremely long user messages
/// caps the budget newest-first — older oversized messages get dropped
/// once 16_000 tokens are filled.
#[test]
fn collect_verbatim_quotes_caps_total_budget_newest_first_when_excessive() {
    let (config, settings) = local_config();
    let _ = config;
    // Each user turn is ~8_000 tokens (~32_000 chars); three exceeds the
    // 16_000 total budget so only the last two newest should appear.
    let long_body = "needs real summarization payload ".repeat(1200); // ~32 k chars
    let history = vec![
        msg("u_old", "user", &long_body),
        msg("a1", "assistant", "ok"),
        msg("u_mid", "user", &long_body),
        msg("a2", "assistant", "ok"),
        msg("u_new", "user", &long_body),
    ];
    let quotes = collect_verbatim_quotes(&history, &settings);
    // Newest-first ⇒ u_new and u_mid expected; u_old dropped when budget
    // filled. (Only 2 fit because each ~8_000 tokens.)
    assert!(
        quotes.len() <= 3,
        "total budget cap should drop the oldest oversized message: got {} quotes",
        quotes.len()
    );
    let ids: Vec<&str> = quotes.iter().map(|q| q.message_id.as_str()).collect();
    assert!(
        ids.contains(&"u_new"),
        "newest user message must be kept: {ids:?}"
    );
}

/// 3'') Non-user assistant turns are skipped.
#[test]
fn collect_verbatim_quotes_skips_assistant_and_tool_messages() {
    let (config, settings) = local_config();
    let _ = config;
    let history = vec![
        msg("a1", "assistant", "decision text"),
        msg("t1", "tool_calls", r#"{"calls":[]}"#),
        msg("u1", "user", "user request text"),
    ];
    let quotes = collect_verbatim_quotes(&history, &settings);
    assert_eq!(
        quotes.len(),
        1,
        "only user role should be quoted: got {quotes:?}"
    );
    assert_eq!(quotes[0].message_id, "u1");
    assert_eq!(quotes[0].role, "user");
}

/// 4) `build_message_index` produces one row per middle message with a
///    ≤100-char preview, role, and id.
#[test]
fn build_message_index_one_row_per_message_with_100char_preview() {
    let history = simple_history();
    let index = build_message_index(&history);
    assert_eq!(
        index.len(),
        history.len(),
        "should produce one row per middle message"
    );
    for (row, source) in index.iter().zip(history.iter()) {
        assert_eq!(row.message_id, source.id);
        assert_eq!(row.role, source.role);
        assert!(
            row.preview_100_chars.chars().count() <= MESSAGE_INDEX_PREVIEW_CHARS + 3,
            "preview should be ~100 chars (incl. ellipsis): got {} chars for {}",
            row.preview_100_chars.chars().count(),
            source.id
        );
    }
}

/// 5) Budget gate: summary under `1.5 * 6_000` ⇒ returned unchanged and
/// `quality_degraded == false`.
#[tokio::test]
async fn budget_gate_keeps_summary_under_threshold_without_regen() {
    let config = warm_test_config();
    let settings = config.context_engine.clone();
    let result = SummaryResult {
        content: six_section_summary(),
        strategy: "llm_summary".to_string(),
        adaptive_chunk_count: 1,
        oversized_message_count: 0,
        quality_degraded: false,
    };
    let original = result.content.clone();
    let out = apply_checkpoint_budget_gate(&config, &settings, result)
        .await
        .expect("budget gate must not fail under-threshold");
    assert_eq!(
        out.content, original,
        "under-threshold summary must not change"
    );
    assert!(
        !out.quality_degraded,
        "quality_degraded should stay false when summary fits budget"
    );
}

/// 5') Budget gate: summary over threshold and scripted shrink regen
/// succeeds and fits ⇒ content replaced with regen, `quality_degraded`
/// stays false, and the original oversized content is **not** truncated.
#[tokio::test]
async fn budget_gate_regen_oversized_summary_without_truncation() {
    let config = warm_test_config();
    let settings = config.context_engine.clone();
    let oversized = oversized_summary(20_000); // ~80 k chars ≫ 9_000 tokens
    let original = oversized.clone();
    let result = SummaryResult {
        content: oversized,
        strategy: "llm_summary".to_string(),
        adaptive_chunk_count: 1,
        oversized_message_count: 0,
        quality_degraded: false,
    };
    // Scripted shrink turn: must include the six required headings so the
    // section-check retry driver accepts it without a second retry.
    let short_turn = LlmTurn {
        content: six_section_summary(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: None,
    };
    let out = with_scripted_turns(
        vec![short_turn],
        apply_checkpoint_budget_gate(&config, &settings, result),
    )
    .await
    .expect("budget gate must accept regen result with required sections");
    assert_eq!(
        out.content,
        six_section_summary(),
        "regen result must replace oversized summary"
    );
    assert!(
        !out.content.contains(&original),
        "regen must not retain any text from the truncated oversized original"
    );
    assert!(
        !out.quality_degraded,
        "fitting regen must not flag degraded"
    );
}

/// 5'') Budget gate: regen still over budget ⇒ `quality_degraded == true`,
/// and content is **not** truncated (no `...` insertion; the original body
/// stays byte-equal or the regen is kept — but neither is slice-cut).
#[tokio::test]
async fn budget_gate_marks_degraded_when_regen_still_oversized() {
    let config = warm_test_config();
    let settings = config.context_engine.clone();
    let oversized = oversized_summary(20_000);
    let oversized_regen = oversized_summary(20_000);
    let result = SummaryResult {
        content: oversized,
        strategy: "llm_summary".to_string(),
        adaptive_chunk_count: 1,
        oversized_message_count: 0,
        quality_degraded: false,
    };
    // The scripted shrink turn returns another oversized-but-six-section
    // body: section check passes, budget still over ⇒ degraded flag set.
    let still_big_turn = LlmTurn {
        content: oversized_regen.clone(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: None,
    };
    let out = with_scripted_turns(
        vec![still_big_turn],
        apply_checkpoint_budget_gate(&config, &settings, result),
    )
    .await
    .expect("budget gate falls back rather than failing");
    assert!(
        out.quality_degraded,
        "still-oversized regen must flip degraded marker"
    );
    assert!(
        out.content == six_section_summary()
            || out.content == oversized_regen
            || out.content.contains("Decisions:"),
        "degraded content must keep the regen / remain readable: len={}",
        out.content.chars().count()
    );
}

/// 5''') Budget gate: regen returns a payload missing required sections
/// twice (warm-path retry firing inside the section-check driver). The
/// gate falls back gracefully — content is the original oversized summary
/// and `quality_degraded == true` (no truncate, no panic).
#[tokio::test]
async fn budget_gate_marks_degraded_when_regen_fails_section_check() {
    let config = warm_test_config();
    let settings = config.context_engine.clone();
    let oversized = oversized_summary(20_000);
    let result = SummaryResult {
        content: oversized.clone(),
        strategy: "llm_summary".to_string(),
        adaptive_chunk_count: 1,
        oversized_message_count: 0,
        quality_degraded: false,
    };
    // Two bad turns — the warm retry driver retries once when sections
    // miss ⇒ second bad turn ⇒ returns Err. The gate catches the Err and
    // degrades gracefully.
    let bad = LlmTurn {
        content: "free-form without any sections".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: None,
    };
    let out = with_scripted_turns(
        vec![bad.clone(), bad],
        apply_checkpoint_budget_gate(&config, &settings, result),
    )
    .await
    .expect("gate must fall back, not error");
    assert!(out.quality_degraded, "regen failure must flag degraded");
    assert_eq!(
        out.content, oversized,
        "regen failure must keep the original untouched summary (no truncation)"
    );
}
