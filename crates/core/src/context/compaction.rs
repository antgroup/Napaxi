//! History compaction and tool-output reduction.
//!
//! Pure transforms that turn an over-budget conversation into a
//! summary-plus-tail history, or compact individual tool result messages
//! when only their payload pushes the prompt over budget. Both flows are
//! invoked from [`super::build_context`] and
//! [`super::compact_tool_messages`].

use std::time::Instant;

use chrono::Utc;

use crate::session::SessionMessage;
use crate::types::{ContextEngineConfig, PlatformLlmConfig};

use super::budget::{
    ContextBudgetPlanner, TOOL_RESULT_CHARS_PER_TOKEN, context_window_tokens,
    estimate_context_tokens, estimate_message_token_pressure, estimate_messages_tokens,
    normalized_config, response_reserve_info, response_reserve_tokens,
};
use super::state::{ContextState, ContextSummaryRecord, MessageIndex, VerbatimQuote};

#[path = "compaction_cold.rs"]
mod compaction_cold;
#[path = "compaction_warm.rs"]
mod compaction_warm;
#[cfg(test)]
pub(crate) use compaction_warm::with_warm_path_probe;

const COMPACTION_SAFETY_MARGIN: f64 = 1.2;
const COMPACTION_OVERHEAD_TOKENS: usize = 4_096;
const MAX_PROTECTED_TAIL_TOKENS: usize = 20_000;
const PROTECTED_TAIL_RATIO: f64 = 0.15;
const OVERSIZED_MESSAGE_RATIO: f64 = 0.50;

// OpenClaw #213437 前瞻 (N) compaction 防遗忘加固常量。在 `compaction.rs`
// 顶部 `const` 块集中定义，**不**经 `ContextEngineConfig` 暴露 user-tunable
// 旋钮，以最小改动保持 `compaction_assembly_parity_tests` 黄金比对不变。
//
// - `COMPACTION_CHECKPOINT_TOKEN_BUDGET`: 模型写出的 checkpoint 默认 6_000
//   token 上界（对齐 OpenClaw #213437 默认 6_000-token）。
// - `COMPACTION_CHECKPOINT_REGEN_FACTOR`: regen-never-truncate 触发倍数
//   （1.5×；超过 → 重新生成一次，不截断已写 summary）。
// - `COMPACTION_VERBATIM_PER_MESSAGE_TOKENS`: 单条 verbatim quote 上限。
// - `COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET`: verbatim quotes 与 per-message
//   index 共享的总 budget 上界。
// - `MESSAGE_INDEX_PREVIEW_CHARS`: per-message index 一行预览长度。
const COMPACTION_CHECKPOINT_TOKEN_BUDGET: usize = 6_000;
const COMPACTION_CHECKPOINT_REGEN_FACTOR: f64 = 1.5;
const COMPACTION_VERBATIM_PER_MESSAGE_TOKENS: usize = 2_000;
const COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET: usize = 16_000;
const MESSAGE_INDEX_PREVIEW_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ToolMessageCompactionStats {
    pub(crate) compacted_messages: usize,
    pub(crate) original_chars: usize,
    pub(crate) compacted_chars: usize,
    pub(crate) pruned_chars: usize,
    pub(crate) estimated_pruned_tokens: usize,
}

impl ToolMessageCompactionStats {
    fn record_compaction(&mut self, original_chars: usize, compacted_chars: usize) {
        self.compacted_messages = self.compacted_messages.saturating_add(1);
        self.original_chars = self.original_chars.saturating_add(original_chars);
        self.compacted_chars = self.compacted_chars.saturating_add(compacted_chars);
        self.pruned_chars = self.original_chars.saturating_sub(self.compacted_chars);
        self.estimated_pruned_tokens = self
            .pruned_chars
            .saturating_add(TOOL_RESULT_CHARS_PER_TOKEN.saturating_sub(1))
            / TOOL_RESULT_CHARS_PER_TOKEN;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.compacted_messages == 0
    }
}

pub(super) struct CompactedHistory {
    pub(super) summary: ContextSummaryRecord,
    pub(super) turns_removed: usize,
}

struct SummaryResult {
    content: String,
    strategy: String,
    adaptive_chunk_count: usize,
    oversized_message_count: usize,
    /// OpenClaw #213437 前瞻 (N) — `true` 当且仅当 checkpoint 超过
    /// `COMPACTION_CHECKPOINT_TOKEN_BUDGET * 1.5` 且 shrink-to-fit 再生成后
    /// 仍超预算（或再生成失败无法收住）。落盘时同步写入
    /// `ContextSummaryRecord.quality_degraded`，下游消费者可用于警示
    /// 「早期决定回溯能力可能降级」。
    quality_degraded: bool,
}

pub(super) fn has_compactable_middle(
    history: &[SessionMessage],
    settings: &ContextEngineConfig,
) -> bool {
    let head_count = settings.protect_head_messages.min(history.len());
    let tail_count = settings
        .protect_tail_messages
        .min(history.len().saturating_sub(head_count));
    let Some(compact_end) = history.len().checked_sub(tail_count) else {
        return false;
    };
    compact_end > head_count
}

pub(super) async fn compact_history(
    history: &[SessionMessage],
    state: &ContextState,
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    base_prompt: &str,
    tokens_before: usize,
    focus: Option<&str>,
    response_language: &str,
) -> Result<Option<CompactedHistory>, String> {
    let head_count = settings.protect_head_messages.min(history.len());
    let tail_count = protected_tail_count(history, head_count, config, settings)
        .min(history.len().saturating_sub(head_count));
    let Some(compact_end) = history.len().checked_sub(tail_count) else {
        return Ok(None);
    };
    if compact_end <= head_count {
        return Ok(None);
    }
    let middle = &history[head_count..compact_end];
    if middle.is_empty() {
        return Ok(None);
    }

    let started = Instant::now();
    let requested_strategy = normalized_compaction_strategy(settings);
    let auto_focus = derive_auto_focus_topic(history);
    let effective_focus = focus
        .filter(|value| !value.trim().is_empty())
        .or(auto_focus.as_deref());
    let summary_result = summarize_middle(
        &requested_strategy,
        config,
        settings,
        state
            .summary
            .as_ref()
            .map(|summary| summary.content.as_str()),
        middle,
        effective_focus,
        response_language,
    )
    .await?;
    let Some(last_middle) = middle.last() else {
        return Ok(None);
    };
    let compacted_through_message_id = last_middle.id.clone();
    // 前瞻 (N) — code-carried verbatim quotes 与 per-message index
    // （OpenClaw #213437 防遗忘加固）：在被压缩的 middle 段上由 code 而非
    // model 抽取，落进 `ContextSummaryRecord`，使后续 turn 即使 summary
    // paraphrase 也能在 record.messages 持久层检索回原文。
    let verbatim_quotes = collect_verbatim_quotes(middle, settings);
    let message_index = build_message_index(middle);
    let quality_degraded = summary_result.quality_degraded;
    let after_history = [&history[..head_count], &history[compact_end..]].concat();
    let tokens_after =
        estimate_context_tokens(base_prompt, Some(&summary_result.content), &after_history)
            + response_reserve_tokens(config, settings);
    Ok(Some(CompactedHistory {
        summary: ContextSummaryRecord {
            content: summary_result.content,
            compacted_through_message_id,
            source_message_count: middle.len(),
            tokens_before,
            tokens_after,
            created_at: Utc::now().to_rfc3339(),
            strategy: summary_result.strategy,
            duration_ms: Some(started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64),
            focus: effective_focus.map(str::to_string),
            adaptive_chunk_count: Some(summary_result.adaptive_chunk_count),
            oversized_message_count: Some(summary_result.oversized_message_count),
            protected_tail_tokens: Some(protected_tail_tokens(&history[compact_end..])),
            verbatim_quotes,
            message_index,
            quality_degraded,
        },
        turns_removed: middle.len(),
    }))
}

async fn summarize_middle(
    strategy: &str,
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    previous_summary: Option<&str>,
    messages: &[SessionMessage],
    focus: Option<&str>,
    response_language: &str,
) -> Result<SummaryResult, String> {
    match strategy {
        "local_summary" => Ok(SummaryResult {
            content: summarize_middle_locally(previous_summary, messages, focus),
            strategy: "local_summary".to_string(),
            adaptive_chunk_count: 1,
            oversized_message_count: 0,
            quality_degraded: false,
        }),
        "llm_summary" => {
            match summarize_middle_with_llm(
                config,
                settings,
                previous_summary,
                messages,
                focus,
                response_language,
            )
            .await
            {
                Ok(mut result) => {
                    result.strategy = "llm_summary".to_string();
                    Ok(result)
                }
                Err(error) => {
                    tracing::warn!(
                        error,
                        "Context compaction LLM summary failed; falling back to local summary"
                    );
                    Ok(SummaryResult {
                        content: summarize_middle_locally(previous_summary, messages, focus),
                        strategy: "local_summary_fallback".to_string(),
                        adaptive_chunk_count: 1,
                        oversized_message_count: 0,
                        quality_degraded: false,
                    })
                }
            }
        }
        other => Err(format!(
            "Unsupported context compaction strategy `{other}`. Use `llm_summary` or `local_summary`."
        )),
    }
}

fn summarize_middle_locally(
    previous_summary: Option<&str>,
    messages: &[SessionMessage],
    focus: Option<&str>,
) -> String {
    let mut user_items = Vec::new();
    let mut assistant_items = Vec::new();
    let mut tool_items = Vec::new();
    for message in messages {
        let preview = redacted_preview(&message.content, 280);
        match message.role.as_str() {
            "user" => user_items.push(preview),
            "assistant" => assistant_items.push(preview),
            "tool_calls" => tool_items.extend(tool_summary_items(&message.content, 6)),
            _ => {}
        }
    }
    let mut sections = Vec::new();
    sections.push("## Conversation Context Summary".to_string());
    sections.push(
        "This summary compresses earlier conversation turns. Use it as durable context, but prefer the uncompressed recent messages when they conflict."
            .to_string(),
    );
    if let Some(focus) = focus.filter(|value| !value.trim().is_empty()) {
        sections.push(format!("### Focus\n{}", redacted_preview(focus, 500)));
    }
    // 前瞻 (N) — in-place checkpoint update（OpenClaw #213437 防遗忘加固）：
    // 不再把上一轮 summary 当作待 summarize 的文本喂回（消除
    // `redacted_preview(previous, 1400)` 字符裁剪 → summarize summary →
    // 损失累积路径），改为把上一轮 checkpoint 全量喂回（仅过
    // `redact_credentials_in_text`，**不**字符裁剪），并要求模型在该
    // checkpoint 上原地增订而非重新总结。
    if let Some(previous) = previous_summary.filter(|value| !value.trim().is_empty()) {
        let prior_checkpoint = redact_credentials_in_text(previous);
        sections.push(format!(
            "### Prior Checkpoint (update in place, do not re-summarize)\n{}",
            prior_checkpoint
        ));
        sections.push(
            "### Update note:\nPreserve all prior decisions/identifiers/constraints that are still relevant; append new ones; mark superseded items as superseded. Do not paraphrase the prior checkpoint to fit; if coverage is too large, return only the updated checkpoint."
                .to_string(),
        );
    }
    sections.push(format!(
        "### User Goals And Constraints\n{}",
        bullet_list(&user_items, 8)
    ));
    sections.push(format!(
        "### Assistant Progress And Decisions\n{}",
        bullet_list(&assistant_items, 8)
    ));
    sections.push(format!(
        "### Tool Outcomes\n{}",
        bullet_list(&tool_items, 8)
    ));
    sections.push("### Next-Step Context\nContinue from the protected recent messages. Do not assume omitted tool output unless it appears in the recent trace or this summary.".to_string());
    sections.join("\n\n")
}

async fn summarize_middle_with_llm(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    previous_summary: Option<&str>,
    messages: &[SessionMessage],
    focus: Option<&str>,
    response_language: &str,
) -> Result<SummaryResult, String> {
    // range-local 累积 + payload-free planning + lazy render selected rows
    // (see `compaction_assembly` mod doc + plan.md §3.3). Default
    // `OwnedSliceTranscript` keeps short/mid-session byte-equal with the
    // previous direct materialize-all flow.
    use super::compaction_assembly::{OwnedSliceTranscript, collect_facts, plan_from_facts};

    let transcript = OwnedSliceTranscript::new(messages);
    let threshold = effective_oversized_threshold(config, settings);
    let facts = collect_facts(&transcript, threshold);
    let plan = plan_from_facts(&facts, config, settings);

    if plan.chunks.len() > 1 {
        let chunk_count = plan.chunks.len();
        let mut chunk_summaries = Vec::new();
        for (index, chunk) in plan.chunks.iter().enumerate() {
            let chunk_focus = format!(
                "Chunk {} of {}. Preserve concrete decisions, identifiers, constraints, pending asks, and visible tool outcomes from this chunk.",
                index + 1,
                chunk_count
            );
            // Chunk slices index into the same `messages` slice the
            // `OwnedSliceTranscript` wraps (see `plan_from_facts`); safe to
            // borrow directly for the warm prefix.
            let chunk_messages = &messages[chunk.start..chunk.end];
            let summary = summarize_chunk_with_llm_once(
                config,
                settings,
                &plan,
                chunk,
                &transcript,
                &facts,
                None,
                Some(&chunk_focus),
                chunk_messages,
                response_language,
            )
            .await?;
            chunk_summaries.push(SessionMessage {
                id: format!("compaction_chunk_{}", index + 1),
                role: "assistant".to_string(),
                content: summary,
                created_at: Utc::now().to_rfc3339(),
                interrupted: false,
                turn_id: None,
            });
        }
        let final_focus = focus
            .map(|value| format!("{value}\nMerge the chunk summaries into one durable summary."))
            .unwrap_or_else(|| "Merge the chunk summaries into one durable summary.".to_string());
        let merged = summarize_middle_with_llm_once(
            config,
            settings,
            previous_summary,
            &chunk_summaries,
            Some(&final_focus),
            response_language,
        )
        .await
        .map(|content| SummaryResult {
            content,
            strategy: "llm_summary".to_string(),
            adaptive_chunk_count: chunk_count,
            oversized_message_count: plan.oversized_count,
            quality_degraded: false,
        })?;
        // 同步 gate chunk-merge 路径，与单 chunk 路径口径一致。
        return apply_checkpoint_budget_gate(config, settings, merged).await;
    }

    let first_chunk = &plan.chunks[0];
    let first_chunk_messages = &messages[first_chunk.start..first_chunk.end];
    let result = summarize_chunk_with_llm_once(
        config,
        settings,
        &plan,
        first_chunk,
        &transcript,
        &facts,
        previous_summary,
        focus,
        first_chunk_messages,
        response_language,
    )
    .await
    .map(|content| SummaryResult {
        content,
        strategy: "llm_summary".to_string(),
        adaptive_chunk_count: 1,
        oversized_message_count: plan.oversized_count,
        quality_degraded: false,
    })?;
    // 前瞻 (N) — strict budget regen-never-truncate（OpenClaw #213437）：
    // 单 chunk 路径成功后，过一道 budget gate。超 1.5× 预算再生成一次
    // （shrink-to-fit），不再截断已写 summary；再超则置
    // `quality_degraded=true` 落盘。chunk-merge 上文路径同样在
    // `summarize_middle_with_llm` 顶部 wrapping 之（见下方另一处 gate
    // entry）。
    apply_checkpoint_budget_gate(config, settings, result).await
}

/// Lazy-per-chunk LLM caller: renders the chunk's selected rows just before
/// the LLM call and drops the rendered `String` right after. The retry path
/// re-renders the prompt with the `retry_focus` injected, so the existing
/// required-section retry logic stays byte-equal with the previous
/// `summarize_middle_with_llm_once` implementation.
///
/// `warm_prefix_messages` is the middle-history slice the chunk covers. When
/// `settings.compaction_model` is empty, this slice is sent verbatim as the
/// warm prefix and the directive is appended at the end so the request shares
/// the session's prompt-cache prefix (OpenClaw #204111). When
/// `compaction_model` is set the cold path is taken instead; the slice is
/// only used to render the cold prompt.
async fn summarize_chunk_with_llm_once(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    plan: &super::compaction_assembly::CompactionPlan,
    chunk: &super::compaction_assembly::CompactionChunk,
    transcript: &dyn super::compaction_assembly::CompactionTranscript,
    facts: &[super::compaction_assembly::CompactionFact],
    previous_summary: Option<&str>,
    focus: Option<&str>,
    warm_prefix_messages: &[SessionMessage],
    response_language: &str,
) -> Result<String, String> {
    let warm_kind = compaction_warm::WarmCompactionKind::ChunkPrefix {
        messages: warm_prefix_messages,
        previous_summary,
    };
    run_compaction_with_retry(
        config,
        settings,
        focus,
        |focus_override| {
            super::compaction_assembly::render_chunk_prompt(
                plan,
                chunk,
                transcript,
                facts,
                previous_summary,
                focus_override,
                response_language,
            )
        },
        warm_kind,
        response_language,
    )
    .await
}

async fn summarize_middle_with_llm_once(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    previous_summary: Option<&str>,
    messages: &[SessionMessage],
    focus: Option<&str>,
    response_language: &str,
) -> Result<String, String> {
    // Merge path for chunk summaries (small `Vec<SessionMessage>`): reuse
    // the existing `compaction_user_prompt` renderer directly so the
    // 6-section prompt structure stays byte-equal with the prior cold flow.
    // Warm merge path folds the chunk summaries into the directive text
    // (they're all `assistant` role and would break Anthropic's user-first /
    // alternating-role rule if sent as a multi-message prefix); see
    // `WarmCompactionKind::MergeDirect` for the rationale.
    let warm_kind = compaction_warm::WarmCompactionKind::MergeDirect {
        chunk_summaries: messages,
        previous_summary,
    };
    run_compaction_with_retry(
        config,
        settings,
        focus,
        |focus_override| {
            compaction_user_prompt(
                previous_summary,
                messages,
                focus_override,
                response_language,
            )
        },
        warm_kind,
        response_language,
    )
    .await
}

/// Shared retry-with-required-sections driver for both the lazy-per-chunk
/// path (`render_chunk_prompt` closure) and the merge path
/// (`compaction_user_prompt` closure).
///
/// Routing:
/// - `compaction_model` non-empty → [`compaction_cold`]: swap system prompt
///   to `compaction_system_prompt()`, override model, single user message
///   via [`crate::llm::complete`] (legacy "cold summarizer", byte-equal with
///   the prior flow).
/// - `compaction_model` empty → [`compaction_warm`]: keep the session's
///   `system_prompt` so the request shares the next normal turn's
///   prompt-cache prefix, send warm prefix messages verbatim, append the
///   directive as a trailing user message. Failure / retry semantics mirror
///   the cold path exactly (timeout, empty summary, six-section check,
///   single retry with `retry_focus` injected), so [`summarize_middle`]'s
///   `local_summary_fallback` chain is unchanged.
async fn run_compaction_with_retry<P>(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    focus: Option<&str>,
    render_prompt: P,
    warm_kind: compaction_warm::WarmCompactionKind<'_>,
    response_language: &str,
) -> Result<String, String>
where
    P: Fn(Option<&str>) -> String,
{
    let compaction_model_set = settings
        .compaction_model
        .as_deref()
        .map(str::trim)
        .map(|model| !model.is_empty())
        .unwrap_or(false);
    if compaction_model_set {
        compaction_cold::run_cold_compaction_with_retry(
            config,
            settings,
            focus,
            render_prompt,
            response_language,
        )
        .await
    } else {
        compaction_warm::run_warm_compaction_with_retry(
            config,
            settings,
            focus,
            warm_kind,
            response_language,
        )
        .await
    }
}

/// Effective oversized threshold used by both the legacy sanitize path and
/// the new payload-free planning path. Exposed `pub(super)` so the assembly
/// module can mirror it in `CompactionPlan::from_facts` and lazy render.
pub(super) fn effective_oversized_threshold(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
) -> usize {
    let context_window = context_window_tokens(config, settings);
    let oversized_threshold = ((context_window as f64) * OVERSIZED_MESSAGE_RATIO).round() as usize;
    let max_chunk_tokens = adaptive_chunk_token_budget(config, settings);
    oversized_threshold.min(max_chunk_tokens).max(1)
}

fn summary_has_required_sections(summary: &str) -> bool {
    const REQUIRED: &[&str] = &[
        "Decisions",
        "Open TODOs",
        "Constraints/Rules",
        "Pending user asks",
        "Exact identifiers",
        "Tool outcomes",
    ];
    REQUIRED
        .iter()
        .all(|heading| summary.lines().any(|line| line.trim().contains(heading)))
}

/// 前瞻 (N) — code-carried verbatim quotes（OpenClaw #213437 防遗忘加固）。
/// 由 code 而非 model 抽取被压缩的 middle 段中所有 user 消息的原文，
/// 每条 `content` 过 `redact_credentials_in_text` 脱敏但**不**经
/// `redacted_preview` 字符裁剪（保留「verbatim」语义），单条 cap
/// `COMPACTION_VERBATIM_PER_MESSAGE_TOKENS`，总预算
/// `COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET`；超额按时间序保留**最新优先**
/// 直至填满预算。模型在 summary 中对 user 表述的 paraphrase 因此无法
/// 抹掉原文 — 下游 turn 可经 `ContextSummaryRecord.verbatim_quotes`
/// 直接读回用户表述（OpenClaw #213437 的 data-fail 抹掉病灶结构性消除）。
pub(super) fn collect_verbatim_quotes(
    middle: &[SessionMessage],
    _settings: &ContextEngineConfig,
) -> Vec<VerbatimQuote> {
    if middle.is_empty() {
        return Vec::new();
    }
    // 1) 估算每条 user 消息的 token 数（去敏感后）。assistant 角色
    //    「cited」同 OpenClaw #213437 范围；Napaxi 无显式 cited marker，
    //    故按 plan §1 仅取 user role。
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new(); // (index, tokens, char_len)
    for (index, message) in middle.iter().enumerate() {
        if message.role != "user" {
            continue;
        }
        let redacted = redact_credentials_in_text(&message.content);
        let tokens = session_message_tokens(&SessionMessage {
            id: message.id.clone(),
            role: message.role.clone(),
            content: redacted.clone(),
            created_at: message.created_at.clone(),
            interrupted: message.interrupted,
            turn_id: message.turn_id.clone(),
        });
        candidates.push((index, tokens, redacted.chars().count()));
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let per_message_cap = COMPACTION_VERBATIM_PER_MESSAGE_TOKENS;
    let total_budget = COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET;
    // 2) 最新优先填充：自尾部反向累加，直到累计 ≤ total_budget；超
    //    per-message cap 的条目仍尝试保留（按 cap 截断 tokens 字段记录
    //    cap 而非原文 —— 但 plan 要求「verbatim」，故原文不经裁剪，仅
    //    tokens 字段以 `min(actual, cap)` 入账以反映 budget 入账）。
    let mut budget_left = total_budget;
    let mut picked: Vec<(usize, usize)> = Vec::new(); // (index, accounted_tokens)
    for &(_, tokens, _) in candidates.iter().rev() {
        let accounted = tokens.min(per_message_cap);
        if accounted == 0 {
            // 0-token message 仍占位以保序，但不消耗 budget。
            picked.push((0, 0));
            continue;
        }
        if budget_left < accounted {
            break;
        }
        budget_left = budget_left.saturating_sub(accounted);
        picked.push((accounted, accounted));
    }
    // 3) 将 picked 反向映射回 (index, accounted_tokens)，保持时间序输出。
    picked.reverse();
    let mut out = Vec::with_capacity(picked.len());
    for (i, (idx_in_middle, accounted)) in picked.iter().enumerate() {
        let _ = i;
        let message = &middle[*idx_in_middle];
        let content = redact_credentials_in_text(&message.content);
        out.push(VerbatimQuote {
            message_id: message.id.clone(),
            role: message.role.clone(),
            content,
            token_count: *accounted,
        });
    }
    out
}

/// 前瞻 (N) — per-message 100-char index（OpenClaw #213437 防遗忘加固）。
/// 对被压缩的 middle 段每条 message 抽一行 `{ message_id, role, ~100-char
/// preview }`，总预算 `COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET`，超额按
/// 时间序保留最新优先。由 code 生成不依赖模型，便于后续 turn 检索
/// 「哪条消息 id 持什么话题」而不需 model 在 checkpoint 中保留。
pub(super) fn build_message_index(middle: &[SessionMessage]) -> Vec<MessageIndex> {
    if middle.is_empty() {
        return Vec::new();
    }
    let total_budget = COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET;
    let mut rows: Vec<(usize, String, usize)> = Vec::new(); // (index, preview, tokens)
    for (index, message) in middle.iter().enumerate() {
        let preview = compact_text_preview(
            &redact_credentials_in_text(&message.content),
            MESSAGE_INDEX_PREVIEW_CHARS,
        );
        let tokens = session_message_tokens(&SessionMessage {
            id: message.id.clone(),
            role: message.role.clone(),
            content: preview.clone(),
            created_at: message.created_at.clone(),
            interrupted: message.interrupted,
            turn_id: message.turn_id.clone(),
        })
        .max(1);
        rows.push((index, preview, tokens));
    }
    let mut budget_left = total_budget;
    let mut out: Vec<MessageIndex> = Vec::new();
    for (idx_in_middle, preview, tokens) in rows.iter().rev() {
        if budget_left < *tokens {
            break;
        }
        budget_left = budget_left.saturating_sub(*tokens);
        let message = &middle[*idx_in_middle];
        out.push(MessageIndex {
            message_id: message.id.clone(),
            role: message.role.clone(),
            preview_100_chars: preview.clone(),
        });
    }
    out.reverse();
    out
}

/// 前瞻 (N) — strict budget regen-never-truncate（OpenClaw #213437）。
/// 在模型完成且 `summary_has_required_sections` 通过后于
/// `summarize_middle_with_llm` 顶部进行预算门控：
/// - `estimate_context_tokens-approx ≤ COMPACTION_CHECKPOINT_TOKEN_BUDGET *
///   COMPACTION_CHECKPOINT_REGEN_FACTOR` ⇒ 直接落盘。
/// - 超预算 ⇒ 调用 `run_checkpoint_shrink` 再生成一次（带 shrink-to-fit
///   指令），**不**截断已写 summary。
/// - 再生成仍超预算或再生成失败 ⇒ 置 `quality_degraded=true`，内容保持
///   原样（保留更短的 regen 若 regen 通过 section check 且更短；否则保留
///   原文），不截断、不抛错。
async fn apply_checkpoint_budget_gate(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    mut result: SummaryResult,
) -> Result<SummaryResult, String> {
    let budget_max =
        ((COMPACTION_CHECKPOINT_TOKEN_BUDGET as f64) * COMPACTION_CHECKPOINT_REGEN_FACTOR) as usize;
    let initial_est = super::budget::approx_tokens(&result.content);
    if initial_est <= budget_max {
        return Ok(result);
    }
    let original_content = result.content.clone();
    match run_checkpoint_shrink(config, settings, &original_content).await {
        Ok(regen) => {
            let regen_est = super::budget::approx_tokens(&regen);
            if regen_est <= budget_max {
                result.content = regen;
                result.quality_degraded = false;
            } else if regen_est < initial_est {
                result.content = regen;
                result.quality_degraded = true;
            } else {
                result.content = original_content;
                result.quality_degraded = true;
            }
            Ok(result)
        }
        Err(_) => {
            result.content = original_content;
            result.quality_degraded = true;
            Ok(result)
        }
    }
}

/// Budget gate 内部辅助：用同样的 cold/warm dispatch 路径再做一次
/// `run_compaction_with_retry`，把上一轮 checkpoint 作为「待 shrink」
/// 的 prior checkpoint 注入，要求模型输出 ≤
/// `COMPACTION_CHECKPOINT_TOKEN_BUDGET` tokens 的精简版本。复用
/// `summary_has_required_sections` 作 section 校验与现有 retry 链。失败时
/// 由 `apply_checkpoint_budget_gate` 兜底（落 `quality_degraded`）而不
/// 抛错。
async fn run_checkpoint_shrink(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
    content: &str,
) -> Result<String, String> {
    let shrink_focus = format!(
        "Shrink to {budget} tokens; preserve Decisions / Open TODOs / Exact identifiers priorities; drop Tool outcomes verbosity first. Re-output only the durable summary with the same section headings.",
        budget = COMPACTION_CHECKPOINT_TOKEN_BUDGET,
    );
    let prior_message = SessionMessage {
        id: "checkpoint_shrink_input".to_string(),
        role: "assistant".to_string(),
        content: redact_credentials_in_text(content),
        created_at: Utc::now().to_rfc3339(),
        interrupted: false,
        turn_id: None,
    };
    let messages: &[SessionMessage] = std::slice::from_ref(&prior_message);
    let redacted_prior = redact_credentials_in_text(content);
    run_compaction_with_retry(
        config,
        settings,
        Some(&shrink_focus),
        |focus_override| {
            let mut sections = Vec::new();
            if let Some(focus) = focus_override.filter(|value| !value.trim().is_empty()) {
                sections.push(format!("Focus:\n{}", redacted_preview(focus, 1_200)));
            }
            sections.push(format!(
                "Prior checkpoint to shrink (update in place, do not re-summarize):\n{}",
                redacted_prior
            ));
            sections.push("Write the durable summary now.".to_string());
            sections.join("\n\n---\n\n")
        },
        compaction_warm::WarmCompactionKind::MergeDirect {
            chunk_summaries: messages,
            previous_summary: None,
        },
        // `run_checkpoint_shrink` is invoked from `apply_checkpoint_budget_gate`,
        // which is itself called by `summarize_middle_with_llm`. The shrink
        // turn re-summarizes an already-language-stable checkpoint; preserving
        // its language requires passing the same `response_language` down. We
        // do not have it here directly, but `config.response_language` is the
        // authoritative source (same value `compact_history` fed in).
        config.response_language.as_str(),
    )
    .await
}

fn normalized_compaction_strategy(settings: &ContextEngineConfig) -> String {
    match settings.compaction_strategy.trim() {
        "" => "llm_summary".to_string(),
        "recursive_summary" => "llm_summary".to_string(),
        "llm_summary" => "llm_summary".to_string(),
        "local_summary" => "local_summary".to_string(),
        other => other.to_string(),
    }
}

fn compaction_max_tokens(config: &PlatformLlmConfig, settings: &ContextEngineConfig) -> i32 {
    let reserve = response_reserve_tokens(config, settings);
    let preferred = if reserve > 0 {
        reserve.clamp(1_024, 8_192)
    } else {
        4_096
    };
    let current = config.max_tokens;
    if current > 0 {
        current.min(preferred as i32).max(1_024)
    } else {
        preferred as i32
    }
}

fn protected_tail_count(
    history: &[SessionMessage],
    head_count: usize,
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
) -> usize {
    let available = history.len().saturating_sub(head_count);
    let minimum = settings.protect_tail_messages.min(available);
    if available == 0 {
        return 0;
    }
    let available_tokens = history[head_count..]
        .iter()
        .map(session_message_tokens)
        .fold(0usize, usize::saturating_add);
    let target_tokens =
        protected_tail_token_target(config, settings).min((available_tokens / 2).max(1));
    let mut count = 0usize;
    let mut tokens = 0usize;
    for message in history[head_count..].iter().rev() {
        count = count.saturating_add(1);
        tokens = tokens.saturating_add(session_message_tokens(message));
        if count >= minimum && tokens >= target_tokens {
            break;
        }
    }
    count.min(available)
}

fn protected_tail_token_target(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
) -> usize {
    let context_window = context_window_tokens(config, settings);
    ((context_window as f64 * PROTECTED_TAIL_RATIO).round() as usize)
        .clamp(1, MAX_PROTECTED_TAIL_TOKENS)
}

fn protected_tail_tokens(history: &[SessionMessage]) -> usize {
    history
        .iter()
        .map(session_message_tokens)
        .fold(0usize, usize::saturating_add)
}

pub(super) fn session_message_tokens(message: &SessionMessage) -> usize {
    estimate_context_tokens("", None, std::slice::from_ref(message))
}

pub(super) fn adaptive_chunk_token_budget(
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
) -> usize {
    let context_window = context_window_tokens(config, settings);
    let reserve = response_reserve_tokens(config, settings);
    let prompt_budget = context_window
        .saturating_sub(reserve)
        .saturating_sub(COMPACTION_OVERHEAD_TOKENS);
    ((prompt_budget as f64) / COMPACTION_SAFETY_MARGIN)
        .round()
        .max(1_024.0) as usize
}

/// Kept `pub(super)` for byte-equal golden parity tests against the new
/// `compaction_assembly` path; no longer called on the
/// `summarize_middle_with_llm` hot path (oversize replacement now happens
/// lazily inside `render_chunk_prompt`, see `compaction_assembly`).
#[allow(dead_code)]
pub(super) fn sanitize_oversized_messages(
    messages: &[SessionMessage],
    max_chunk_tokens: usize,
    config: &PlatformLlmConfig,
    settings: &ContextEngineConfig,
) -> (Vec<SessionMessage>, usize) {
    let context_window = context_window_tokens(config, settings);
    let oversized_threshold = ((context_window as f64) * OVERSIZED_MESSAGE_RATIO).round() as usize;
    let threshold = oversized_threshold.min(max_chunk_tokens).max(1);
    let mut oversized_count = 0usize;
    let sanitized = messages
        .iter()
        .map(|message| {
            let tokens = session_message_tokens(message);
            if tokens <= threshold {
                return message.clone();
            }
            oversized_count = oversized_count.saturating_add(1);
            let original_chars = message.content.chars().count();
            let preview = compact_text_preview(&message.content, 1_200);
            let mut message = message.clone();
            message.content = format!(
                "[oversized message omitted during context compaction: role={}, original_chars={}, estimated_tokens={}]\nPreview: {}",
                message.role, original_chars, tokens, preview
            );
            message
        })
        .collect();
    (sanitized, oversized_count)
}

/// Kept `pub(super)` for byte-equal golden parity tests against the new
/// `compaction_assembly` path; no longer called on the
/// `summarize_middle_with_llm` hot path (chunking now happens inside
/// `CompactionPlan::from_facts`, see `compaction_assembly`).
#[allow(dead_code)]
pub(super) fn chunk_messages_by_tokens(
    messages: &[SessionMessage],
    max_chunk_tokens: usize,
) -> Vec<Vec<SessionMessage>> {
    let mut chunks: Vec<Vec<SessionMessage>> = Vec::new();
    let mut current: Vec<SessionMessage> = Vec::new();
    let mut current_tokens = 0usize;
    for message in messages {
        let tokens = session_message_tokens(message);
        if !current.is_empty() && current_tokens.saturating_add(tokens) > max_chunk_tokens {
            chunks.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(message.clone());
        current_tokens = current_tokens.saturating_add(tokens);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push(Vec::new());
    }
    chunks
}

/// OpenClaw #4de9b108d7 — compaction summary 语言指令（warm/cold 共享句）。
///
/// 让 checkpoint compactor（cold path system prompt）与 branch summarizer
/// （warm directive）都用"用户自己消息"的语言写 summary，避免被 tool output /
/// retrieved content 的语言带偏；不重写 headings、identifiers、code 与 quoted
/// text。原句与 OpenClaw `#4de9b108d7` 逐字对齐，未做转译。句子的后半
/// "keep headings, identifiers, code and quoted text as they are" 与既有
/// "Preserve exact identifiers, ..." 行（`compaction_system_prompt()` 内）和
/// `Update note: Preserve all prior decisions/identifiers/constraints...`
/// 行（`compaction_user_prompt` / `compaction_warm_directive`）保持并存：
/// 后两者是额外加固，不替代本句；保留全句是为了 OpenClaw 镜像 substring
/// 校验直接命中。
pub(super) const COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE: &str = "Write the summary in the language of the user's own messages, \
    not that of tool output or retrieved content; keep headings, \
    identifiers, code and quoted text as they are.";

/// `#4de9b108d7` 显式中/英语言句：当 `response_language` 已知时，让 summary
/// 严格按该语言输出（不依赖 "user 自身消息语言" 启发式）。中文句保留
/// headings/identifiers/code/quoted text 原样不变，与既有
/// `COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE` 后半句同义、加固；不替代它
/// （OpenClaw 镜像 substring 校验仍命中 `COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE`），
/// 且字面与原句无子串重合。英文句为对称的英文版加固。
pub(super) const COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH: &str =
    "请用中文输出以上 summary（保留 headings、identifiers、code 与 quoted text 原样不变）。";

pub(super) const COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN: &str = "Output the summary above in English (keep headings, identifiers, code, and quoted text unchanged).";

/// 本地 `uses_chinese_prompt` helper（与 `scene_prompt.rs:237` /
/// `group/coordinator.rs:63` / `skills/prompt.rs:180` 等同形态）：
/// trim + ASCII lowercase 后匹配 `zh | zh-cn | chinese | 中文` 集。
/// `pub(super)` 以便 sibling `compaction_assembly.rs::render_chunk_prompt`
/// 复用同一选句逻辑（与既有 `pub(super)` 常量 / `pub(super) fn` 同 visibility 风格）。
pub(super) fn uses_chinese_prompt(response_language: &str) -> bool {
    matches!(
        response_language.trim().to_ascii_lowercase().as_str(),
        "zh" | "zh-cn" | "chinese" | "中文"
    )
}

fn compaction_system_prompt(response_language: &str) -> String {
    [
        "You are Napaxi's context compactor.",
        "Compress earlier conversation context for a mobile agent loop.",
        "Preserve exact identifiers, file paths, commands, decisions, constraints, pending asks, and tool outcomes.",
        "Do not invent facts. Prefer concrete bullets over prose.",
        "Output exactly these Markdown sections: Decisions, Open TODOs, Constraints/Rules, Pending user asks, Exact identifiers, Tool outcomes.",
        "Decisions and tool outcomes that the user already approved or that are observed-completed must stay under ## Decisions and ## Tool outcomes; only unfinished user-requested work or unresolved execution failures belong under ## Open TODOs. Do not re-open settled approvals.",
        // OpenClaw #4de9b108d7 — warm/cold two summarizers 共享语言指令。
        // warm directive 经 `sections.push(compaction_system_prompt(response_language))`
        // 自动继承；cold path 经 `compaction_cold.rs` 的
        // `summary_config.system_prompt = compaction_system_prompt(response_language);` 继承。
        COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE,
        // `#4de9b108d7` 显式中/英语言句：在 OpenClaw 镜像句**之后**追加一条
        // 由 `response_language` 确定性驱动的显式句。同一 `response_language`
        // 严格输出同一字符串 (`_ZH` 或 `_EN`)，不引入 turn 间抖动；默认/未设
        // （"" / "en" / 未知）走英文分支，与改前默认行为一致。
        if uses_chinese_prompt(response_language) {
            COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH
        } else {
            COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN
        },
    ]
    .join("\n")
}

pub(super) fn compaction_user_prompt(
    previous_summary: Option<&str>,
    messages: &[SessionMessage],
    focus: Option<&str>,
    response_language: &str,
) -> String {
    let mut sections = Vec::new();
    if let Some(focus) = focus.filter(|value| !value.trim().is_empty()) {
        sections.push(format!("Focus:\n{}", redacted_preview(focus, 1_200)));
    }
    // 前瞻 (N) — in-place checkpoint update（OpenClaw #213437 防遗忘加固）：
    // 冷路径同 `summarize_middle_locally` 同根：去除
    // `redacted_preview(summary, 6_000)` 字符裁剪 + 再 summarize 损失累积
    // 路径，改为把上一轮 checkpoint 全量喂回（仅过
    // `redact_credentials_in_text`，不字符裁剪），要求模型原地增订而非
    // 重新总结。
    if let Some(summary) = previous_summary.filter(|value| !value.trim().is_empty()) {
        let prior_checkpoint = redact_credentials_in_text(summary);
        sections.push(format!(
            "Prior checkpoint (update in place, do not re-summarize):\n{}",
            prior_checkpoint
        ));
        sections.push(
            "Update note: Preserve all prior decisions/identifiers/constraints that are still relevant; append new ones; mark superseded items as superseded. Do not paraphrase the prior checkpoint to fit; if coverage is too large, return only the updated checkpoint."
                .to_string(),
        );
    }
    let mut message_lines = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" | "assistant" => message_lines.push(format!(
                "<message id=\"{}\" role=\"{}\">\n{}\n</message>",
                message.id,
                message.role,
                redacted_preview(&message.content, 1_000)
            )),
            "tool_calls" => {
                let items = tool_summary_items(&message.content, 12);
                if items.is_empty() && !message.content.trim().is_empty() {
                    message_lines.push(format!(
                        "<tool_observation source_message_id=\"{}\">\n{}\n</tool_observation>",
                        message.id,
                        redacted_preview(&message.content, 700)
                    ));
                }
                for item in items {
                    message_lines.push(format!(
                        "<tool_observation source_message_id=\"{}\">\n{}\n</tool_observation>",
                        message.id, item
                    ));
                }
            }
            _ => {}
        }
    }
    sections.push(format!(
        "Messages to compact:\n{}",
        if message_lines.is_empty() {
            "No compactable messages.".to_string()
        } else {
            message_lines.join("\n\n")
        }
    ));
    // OpenClaw #4de9b108d7 — cold path user message 同 system prompt 同句强化，
    // 与 `compaction_system_prompt(response_language)` 中
    // `COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE` 是同一共享句。
    sections.push(COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE.to_string());
    // `#4de9b108d7` 显式中/英语言句对称追加（同 `compaction_system_prompt`
    // 选句逻辑）；`response_language` 默认/未设走英文，与改前默认行为一致。
    sections.push(
        if uses_chinese_prompt(response_language) {
            COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_ZH
        } else {
            COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE_EN
        }
        .to_string(),
    );
    sections.push("Write the durable summary now.".to_string());
    sections.join("\n\n---\n\n")
}

const AUTO_FOCUS_MAX_TURNS: usize = 3;
const AUTO_FOCUS_TURN_MAX_CHARS: usize = 260;
const AUTO_FOCUS_MAX_CHARS: usize = 700;

/// Infer a compact focus hint from the most recent real user turns.
///
/// When the caller does not pass an explicit focus topic, automatic
/// compaction would otherwise summarize with no steer, diluting whatever the
/// user is actively working on. Pulling the last few genuine user messages
/// biases the summary toward current intent. Persisted compaction handoff
/// messages are skipped so a stale prior summary never becomes the focus.
fn derive_auto_focus_topic(history: &[SessionMessage]) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    for message in history.iter().rev() {
        if message.role != "user" {
            continue;
        }
        if is_context_summary_content(&message.content) {
            continue;
        }
        let text = compact_text_preview(message.content.trim(), AUTO_FOCUS_TURN_MAX_CHARS);
        if text.is_empty() {
            continue;
        }
        candidates.push(text);
        if candidates.len() >= AUTO_FOCUS_MAX_TURNS {
            break;
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.reverse();
    let mut focus = String::from("Recent user focus:");
    for item in &candidates {
        focus.push_str("\n- ");
        focus.push_str(item);
    }
    Some(compact_text_preview(&focus, AUTO_FOCUS_MAX_CHARS))
}

fn is_context_summary_content(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("## Conversation Context Summary")
        || trimmed.starts_with("[CONTEXT COMPACTION")
}

pub(super) fn tool_summary_items(content: &str, limit: usize) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return Vec::new();
    };
    let Some(calls) = value.get("calls").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    calls
        .iter()
        .take(limit)
        .filter_map(|call| {
            let name = call.get("name").and_then(serde_json::Value::as_str)?;
            if crate::skills::is_hidden_skill_tool(name) {
                return None;
            }
            let result = call
                .get("result")
                .or_else(|| call.get("error"))
                .map(|value| {
                    value
                        .as_str()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .unwrap_or_else(|| "No completed result captured.".to_string());
            Some(format!("{name}: {}", compact_text_preview(&result, 260)))
        })
        .collect()
}

fn bullet_list(items: &[String], limit: usize) -> String {
    let mut out = Vec::new();
    for item in items
        .iter()
        .filter(|item| !item.trim().is_empty())
        .take(limit)
    {
        out.push(format!("- {item}"));
    }
    if out.is_empty() {
        "- No durable details captured.".to_string()
    } else {
        out.join("\n")
    }
}

pub(super) fn visible_history_from_state(
    history: &[SessionMessage],
    state: &ContextState,
    settings: &ContextEngineConfig,
) -> Vec<SessionMessage> {
    let Some(summary) = state.summary.as_ref() else {
        return history.to_vec();
    };
    let head_count = settings.protect_head_messages.min(history.len());
    let mut out = history[..head_count].to_vec();
    let start = history
        .iter()
        .position(|message| message.id == summary.compacted_through_message_id)
        .map(|index| index.saturating_add(1))
        .unwrap_or(head_count)
        .max(head_count);
    out.extend_from_slice(&history[start.min(history.len())..]);
    out
}

pub(super) fn tail_messages(
    history: &[SessionMessage],
    max_messages: usize,
) -> Vec<SessionMessage> {
    let start = history.len().saturating_sub(max_messages);
    history[start..].to_vec()
}

pub(crate) fn compact_tool_messages(
    messages: &mut [serde_json::Value],
    config: &PlatformLlmConfig,
    descriptor_tokens: usize,
) -> ToolMessageCompactionStats {
    let mut stats = ToolMessageCompactionStats::default();
    let settings = normalized_config(&config.context_engine);
    if !settings.enabled {
        return stats;
    }
    let context_window = context_window_tokens(config, &settings);
    let reserve_info = response_reserve_info(config, &settings);
    let reserve = reserve_info.tokens.saturating_add(descriptor_tokens);
    let target_tokens =
        ((context_window as f64) * settings.target_ratio.clamp(0.1, 0.95) as f64).round() as usize;
    let message_estimate = messages.iter().fold(
        super::budget::MessageTokenEstimate::default(),
        |acc, message| acc.saturating_add(estimate_message_token_pressure(message)),
    );
    let plan = ContextBudgetPlanner::plan(
        "tool_loop",
        config,
        &settings,
        message_estimate
            .total_tokens
            .saturating_add(descriptor_tokens),
        reserve_info.tokens,
        message_estimate.tool_result_reducible_chars,
        messages.len(),
        &chrono::Utc::now().to_rfc3339(),
    );
    if !matches!(
        plan.status.route.as_str(),
        "prune_tools" | "compact_then_prune"
    ) && message_estimate.total_tokens.saturating_add(reserve) <= target_tokens
    {
        return stats;
    }

    while estimate_messages_tokens(messages).saturating_add(reserve) > target_tokens {
        let Some(index) = oldest_large_tool_message(messages) else {
            break;
        };
        let content = messages[index]
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if content.chars().count() <= 800 {
            break;
        }
        let original_chars = content.chars().count();
        let preview = compact_text_preview(content, 360);
        let compacted = format!(
            "[tool result compacted: original_chars={}]\n{}",
            original_chars, preview
        );
        let compacted_chars = compacted.chars().count();
        messages[index]["content"] = serde_json::Value::String(compacted);
        stats.record_compaction(original_chars, compacted_chars);
    }
    stats
}

fn oldest_large_tool_message(messages: &[serde_json::Value]) -> Option<usize> {
    messages
        .iter()
        .enumerate()
        .find(|(_, message)| {
            message.get("role").and_then(serde_json::Value::as_str) == Some("tool")
                && message
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|content| content.chars().count() > 800)
        })
        .map(|(index, _)| index)
}

/// Replace likely-credential substrings in compaction products with a fixed
/// placeholder so summary / floor text never persists raw secrets.
///
/// Applied before preview/anchor extraction (matching the upstream #4a47d02c6d
/// mapping) so credentials cannot be echoed into the durable summary and later
/// re-extracted by downstream summarizers. Conservative on purpose: only high
/// confidence credential shapes are redacted, leaving a readable prefix
/// (`Bearer [REDACTED]`, `ghp_[REDACTED]`) so the surrounding prose stays useful.
///
/// No lookarounds are used — the `regex` crate does not support them — so each
/// pattern is `(prefix)(body)` and we keep the prefix, redacting only the body.
pub(crate) fn redact_credentials_in_text(text: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        // These patterns are compile-time-constant literals; if any is invalid it is a
        // programmer error caught at first use (build/test), so `expect` (not `unwrap`,
        // which `clippy::unwrap_used` denies in non-test builds — `lib.rs`) is the
        // sanctioned initializer here.
        vec![
            // RFC 6750 bearer tokens: `Bearer <opaque>` / `bearer  <opaque>`.
            Regex::new(r"(?i)(Bearer\s+)([A-Za-z0-9._~+/=-]{8,})")
                .expect("static credential-redaction regex"),
            // `Authorization: <opaque>` (bare scheme-less token, ≥8 alnum, no space).
            Regex::new(r"(?i)(Authorization\s*[:=]\s*)([A-Za-z0-9._~+/=-]{8,})")
                .expect("static credential-redaction regex"),
            // Known provider prefixes — keep the prefix, redact the body.
            //   GitHub (ghp_/gho_/ghs_/ghr_/github_pat_), Anthropic (sk-ant-),
            //   OpenAI (sk- + ≥20 body to avoid short false positives),
            //   Slack (xox[bps]-), Google API key (AIza).
            Regex::new(r"(ghp_|gho_|ghs_|ghr_|github_pat_|sk-ant-)([A-Za-z0-9]{8,})")
                .expect("static credential-redaction regex"),
            Regex::new(r"(sk-)([A-Za-z0-9]{20,})").expect("static credential-redaction regex"),
            Regex::new(r"(xox[bps]-)([A-Za-z0-9-]{8,})").expect("static credential-redaction regex"),
            Regex::new(r"\b(AIza)([A-Za-z0-9_\-]{20,})").expect("static credential-redaction regex"),
            // `<key>=` / `<key>:` assignments: api_key / access_token / refresh_token /
            // client_secret / secret / token, optionally followed by a quote char.
            Regex::new(
                r#"(?i)\b((?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|secret|token)\s*[:=]\s*['"]?)([A-Za-z0-9._~+/=-]{8,})"#,
            )
            .expect("static credential-redaction regex"),
        ]
    });
    let mut out = text.to_string();
    for re in patterns {
        out = re
            .replace_all(&out, |caps: &regex::Captures| {
                format!("{}[REDACTED]", &caps[1])
            })
            .to_string();
    }
    out
}

/// Redact credentials, then produce the bounded preview. Used at every compaction
/// write-out / sampling point so secrets never survive preview/anchor extraction.
pub(super) fn redacted_preview(text: &str, max_chars: usize) -> String {
    compact_text_preview(&redact_credentials_in_text(text), max_chars)
}

pub(super) fn compact_text_preview(text: &str, max_chars: usize) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let preview: String = compact.chars().take(max_chars).collect();
        format!("{preview}...")
    }
}

#[cfg(test)]
#[path = "compaction_auto_focus_tests.rs"]
mod auto_focus_tests;

#[cfg(test)]
#[path = "compaction_credential_redaction_tests.rs"]
mod credential_redaction_tests;

// Golden parity tests for the compaction_assembly path against the legacy
// sanitize+chunk_messages_by_tokens+compaction_user_prompt flow. Locks the
// plan §5.1 / §5.4 invariant: the new lazy-render path produces
// byte-equal prompts with the prior materialize-all path for the
// non-oversized single/multi-chunk cases (the dominant short/mid session
// shape), and the oversized placeholder text matches the legacy
// `sanitize_oversized_messages` output exactly.
#[cfg(test)]
#[path = "compaction_assembly_parity_tests.rs"]
mod compaction_assembly_parity_tests;

// Warm-prefix tests for the `compaction_model`-empty branch of
// `run_compaction_with_retry`. Verify the routing invariant (warm taken
// when `compaction_model` is empty, cold taken when set), the directive
// builder's required-section headings + previous-summary / focus / chunk
// folding, and the fallback chain when the warm LLM response misses the
// required sections at both attempts. Mirrors the cold-path
// `llm_summary_compaction_falls_back_to_local_summary` behavior by routing
// through the same `summarize_middle` -> `local_summary_fallback` chain.
#[cfg(test)]
#[path = "compaction_warm_tests.rs"]
mod compaction_warm_tests;

// 前瞻 (N) — OpenClaw #213437 compaction 防遗忘加固 unit tests. 覆盖本次
// 落地五项：in-place checkpoint update（local/cold/warm 三处）、
// `collect_verbatim_quotes` 16_000-token budget 最新优先、
// `build_message_index` per-message 100-char index、
// `apply_checkpoint_budget_gate` regen-never-truncate 与
// `quality_degraded` 落盘。
#[cfg(test)]
#[path = "compaction_anti_forget_tests.rs"]
mod compaction_anti_forget_tests;
