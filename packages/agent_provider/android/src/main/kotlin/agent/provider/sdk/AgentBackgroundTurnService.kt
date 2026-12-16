package agent.provider.sdk

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import java.util.concurrent.ConcurrentHashMap

/**
 * 宿主侧后台双向单次回合 Service（工单 2026121600121741529）。
 *
 * 承载完整一轮多步工具调用：
 * - 调用方（已授权前台第三方应用）bind 本 Service 提交 [BackgroundTurnRequest]；
 * - 本 Service 复用 Agent Loop（modelId 取自请求）驱动多步；
 * - 反向工具调用经 [IBackgroundTurnCallback] 回到调用方进程，不打开 Activity；
 * - 状态机用 [BackgroundTurnState] 单调推进，终态回传 [BackgroundTurnFinalState]。
 *
 * 被回收场景：bind 即拉起进程，[onBind] 重建 binder，按 roundId 恢复进行中回合。
 *
 * 本实现为 CR-1 骨架：完成通道、核验、状态机、幂等与脱敏；Agent Loop 的真实步骤执行
 * 通过 [TurnExecutor] 接口注入，便于单测与后续 CR 接入真实 loop。
 */
class AgentBackgroundTurnService : Service() {

    private val binder = BackgroundTurnBinder()
    private val rounds = ConcurrentHashMap<String, TurnContext>()
    private val executor: TurnExecutor = NoopTurnExecutor()

    override fun onBind(intent: Intent?): IBinder = binder

    inner class BackgroundTurnBinder : IAgentBackgroundTurn.Stub() {

        override fun submitTurn(requestJson: String?): String {
            if (requestJson.isNullOrBlank()) {
                return reject(BackgroundTurnAccept.REJECTED, roundId = "", message = "empty request").toJson()
            }
            val request = runCatching { BackgroundTurnRequest.fromJson(requestJson) }
                .getOrElse { return reject(BackgroundTurnAccept.REJECTED, "", "bad request").toJson() }

            // 1. 调用方身份核验（UID+签名）；上层应注入真实 callerUid/signing，骨架以请求声明为准。
            val callerVerdict = BackgroundTurnGuard.verifyCaller(
                request = request,
                callerUid = request.callerUid,
                callerSigningCertSha256 = request.callerSigningCertSha256,
                trustedBinding = null,
            )
            if (!callerVerdict.isAllowed) {
                return reject(BackgroundTurnAccept.UNAUTHORIZED, request.roundId, (callerVerdict as GuardVerdict.Reject).message).toJson()
            }

            // 2. 授权核验。
            val authVerdict = BackgroundTurnGuard.verifyAuthorization(request.callerPackage)
            if (!authVerdict.isAllowed) {
                return reject(BackgroundTurnAccept.UNAUTHORIZED, request.roundId, (authVerdict as GuardVerdict.Reject).message).toJson()
            }

            // 3. 防重放。
            val replayVerdict = BackgroundTurnGuard.checkReplay(request, nowEpochMillis = System.currentTimeMillis())
            if (!replayVerdict.isAllowed) {
                return reject(BackgroundTurnAccept.REJECTED, request.roundId, (replayVerdict as GuardVerdict.Reject).message).toJson()
            }

            // 4. 建回合上下文，状态 INIT→RUNNING。
            val ctx = TurnContext(roundId = request.roundId, request = request, state = BackgroundTurnState.RUNNING)
            rounds[request.roundId] = ctx
            BackgroundTurnState.next(BackgroundTurnState.INIT, BackgroundTurnState.RUNNING)

            // 5. 驱动执行（骨架：回调装配由调用方经 returnToolResult 续推）。
            runCatching { executor.start(ctx) }

            return BackgroundTurnAccept(BackgroundTurnAccept.ACCEPTED, request.roundId, "round accepted").toJson()
        }

        override fun returnToolResult(resultJson: String?): String {
            if (resultJson.isNullOrBlank()) return ackError("empty result")
            val result = runCatching { ToolResult.fromJson(resultJson) }
                .getOrElse { return ackError("bad result") }
            val ctx = rounds[result.roundId] ?: return ackError("unknown round")
            if (BackgroundTurnState.isTerminal(ctx.state)) return ackError("round terminal")

            // 计费幂等：roundId+toolCallId 只计一次。
            val firstBill = BackgroundTurnGuard.billOnce(result.roundId, result.toolCallId)
            if (firstBill) ctx.billableCount += 1

            // 不回退：响应工具结果后回到 RUNNING 等待下一轮反向工具调用或终态。
            // 工具白名单核验在反向 ToolCall 发起处做（CR-2 接 Agent Loop 时落），result 是对 toolCall 的回应，
            // 工具名不在 ToolResult 内，此处不重复核验。
            BackgroundTurnState.next(ctx.state, BackgroundTurnState.RUNNING)?.let { ctx.state = it }
            return ackOk()
        }

        override fun cancel(cancelJson: String?): String {
            val cancel = runCatching {
                if (cancelJson.isNullOrBlank()) BackgroundTurnCancel(roundId = "")
                else BackgroundTurnCancel.fromJson(cancelJson)
            }.getOrNull() ?: return ackError("bad cancel")
            val ctx = rounds[cancel.roundId] ?: return ackError("unknown round")
            val next = BackgroundTurnState.next(ctx.state, BackgroundTurnState.CANCELED)
            if (next != null) ctx.state = next
            return ackOk()
        }

        override fun detectCapabilities(): String =
            ProviderCapabilities(
                backgroundTurn = true,
                protocolVersion = 1,
                maxToolCallsPerTurn = 16,
                supportedTools = listOf("screenshot", "tap", "text_input", "navigate"),
            ).toJson()
    }

    /** 回合上下文（内存态；生产应持久化以支持被回收恢复）。 */
    data class TurnContext(
        val roundId: String,
        val request: BackgroundTurnRequest,
        var state: String,
        var lastToolName: String? = null,
        var billableCount: Int = 0,
    )

    /** 执行器抽象，供真实 Agent Loop 在 CR-2 注入。 */
    fun interface TurnExecutor {
        fun start(ctx: TurnContext)
    }

    /** 骨架用空执行器：仅建上下文，真实步骤由后续 CR 接入。 */
    private class NoopTurnExecutor : TurnExecutor {
        override fun start(ctx: TurnContext) {
            // CR-2 将接入 Agent Loop：按 ctx.request.modelId + intent 驱动多步，
            // 经 IBackgroundTurnCallback.onToolCall 反向请求工具，收 returnToolResult 续推。
        }
    }

    private fun reject(status: String, roundId: String, message: String): BackgroundTurnAccept =
        BackgroundTurnAccept(status, roundId, message)

    private fun ackOk(): String = """{"status":"ok"}"""
    private fun ackError(message: String): String = """{"status":"error","message":"$message"}"""
}
