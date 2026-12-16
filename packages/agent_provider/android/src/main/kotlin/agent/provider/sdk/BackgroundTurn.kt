package agent.provider.sdk

import org.json.JSONArray
import org.json.JSONObject

/**
 * 后台双向单次回合相关数据模型与状态机（工单 2026121600121741529）。
 *
 * 设计要点：
 * - 回合状态机 [BackgroundTurnState] 单调向前，不回退；终态吸收超时/断连/取消/撤权。
 * - 幂等键 = roundId + toolCallId，避免重复计费。
 * - [ToolResult] 序列化前对凭据字段脱敏，绝不返回凭据。
 * - [BackgroundTurnRequest] 携带 nonce+createdAt 用于防重放核验。
 */

/** 回合状态：单调向前，不回退。 */
object BackgroundTurnState {
    const val INIT = "init"
    const val RUNNING = "running"
    const val TOOL_CALLING = "tool_calling"
    const val DONE = "done"
    const val CANCELED = "canceled"
    const val TIMEOUT = "timeout"
    const val ERROR = "error"
    const val REVOKED = "revoked"

    val TERMINAL = setOf(DONE, CANCELED, TIMEOUT, ERROR, REVOKED)

    fun isTerminal(state: String): Boolean = state in TERMINAL

    /**
     * 单调推进：只允许向后且不重复终态。返回新状态或 null（非法迁移）。
     * INIT→RUNNING→TOOL_CALLING↔RUNNING→DONE；任意非终态→CANCELED/TIMEOUT/ERROR/REVOKED。
     */
    fun next(current: String, target: String): String? {
        if (isTerminal(current)) return null             //终态不回退/不重入
        if (current == target) return null               //不重复迁移
        return when (target) {
            RUNNING, TOOL_CALLING -> if (current in setOf(INIT, RUNNING, TOOL_CALLING)) target else null
            DONE -> if (current in setOf(RUNNING, TOOL_CALLING)) DONE else null
            CANCELED, TIMEOUT, ERROR, REVOKED -> target    //任一非终态可进终态
            else -> null
        }
    }
}

/** 调用方提交的后台回合请求。 */
data class BackgroundTurnRequest @JvmOverloads constructor(
    val protocolVersion: Int = 1,
    val roundId: String,
    val nonce: String,
    val callerPackage: String,
    val callerUid: Int,
    val callerSigningCertSha256: String,
    val modelId: String,                 //用户当前选定的模型
    val intent: String,                  //本轮用户意图
    val allowedTools: List<String>,      //调用方已注册且获准的操作白名单
    val createdAt: String,
    val expiresAt: String,
    val timeoutMillis: Long = 30_000,
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("protocol_version", protocolVersion)
            .put("round_id", roundId)
            .put("nonce", nonce)
            .put("caller_package", callerPackage)
            .put("caller_uid", callerUid)
            .put("caller_signing_cert_sha256", callerSigningCertSha256)
            .put("model_id", modelId)
            .put("intent", intent)
            .put("allowed_tools", JSONArray(allowedTools))
            .put("created_at", createdAt)
            .put("expires_at", expiresAt)
            .put("timeout_millis", timeoutMillis)

    companion object {
        @JvmStatic
        fun fromJson(json: String): BackgroundTurnRequest = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): BackgroundTurnRequest =
            BackgroundTurnRequest(
                protocolVersion = obj.optInt("protocol_version", 1),
                roundId = obj.getString("round_id"),
                nonce = obj.getString("nonce"),
                callerPackage = obj.optString("caller_package", ""),
                callerUid = obj.optInt("caller_uid", -1),
                callerSigningCertSha256 = obj.optString("caller_signing_cert_sha256", ""),
                modelId = obj.optString("model_id", ""),
                intent = obj.optString("intent", ""),
                allowedTools = obj.optJSONArray("allowed_tools")?.toStringListSafe() ?: emptyList(),
                createdAt = obj.optString("created_at", ""),
                expiresAt = obj.optString("expires_at", ""),
                timeoutMillis = obj.optLong("timeout_millis", 30_000),
            )
    }
}

/** 宿主接受回合的结果。 */
data class BackgroundTurnAccept @JvmOverloads constructor(
    val status: String,                  //ACCEPTED / REJECTED / UNSUPPORTED / UNAUTHORIZED
    val roundId: String,
    val message: String = "",
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("status", status)
            .put("round_id", roundId)
            .put("message", message)

    companion object {
        const val ACCEPTED = "accepted"
        const val REJECTED = "rejected"
        const val UNSUPPORTED = "unsupported"
        const val UNAUTHORIZED = "unauthorized"

        @JvmStatic
        fun fromJson(json: String): BackgroundTurnAccept = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): BackgroundTurnAccept =
            BackgroundTurnAccept(
                status = obj.optString("status", ""),
                roundId = obj.optString("round_id", ""),
                message = obj.optString("message", ""),
            )
    }
}

/** 宿主反向请求调用方执行的工具调用。 */
data class ToolCall @JvmOverloads constructor(
    val roundId: String,
    val toolCallId: String,
    val toolName: String,
    val arguments: Map<String, String> = emptyMap(),
    val redacted: Boolean = false,
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("round_id", roundId)
            .put("tool_call_id", toolCallId)
            .put("tool_name", toolName)
            .put("arguments", JSONObject(arguments))
            .put("redacted", redacted)

    companion object {
        @JvmStatic
        fun fromJson(json: String): ToolCall = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): ToolCall =
            ToolCall(
                roundId = obj.optString("round_id", ""),
                toolCallId = obj.optString("tool_call_id", ""),
                toolName = obj.optString("tool_name", ""),
                arguments = obj.optJSONObject("arguments")?.toStringMapSafe() ?: emptyMap(),
                redacted = obj.optBoolean("redacted", false),
            )
    }
}

/** 调用方回传的工具结果。序列化前对凭据字段脱敏。 */
data class ToolResult @JvmOverloads constructor(
    val roundId: String,
    val toolCallId: String,
    val status: String,                  //OK / ERROR / DENIED
    val output: String = "",
    val error: ActionError? = null,
) {
    fun toJson(redact: Boolean = true): String = toJsonObject(redact).toString()

    fun toJsonObject(redact: Boolean = true): JSONObject {
        val payload = JSONObject()
            .put("round_id", roundId)
            .put("tool_call_id", toolCallId)
            .put("status", status)
        //凭据脱敏：output 若显式标记为敏感则用占位符，绝不返回凭据。
        val safeOutput = if (redact && isCredentialLike(output)) "<redacted>" else output
        payload.put("output", safeOutput)
        if (error != null) payload.put("error", error.toJsonObject())
        return payload
    }

    companion object {
        const val OK = "ok"
        const val ERROR = "error"
        const val DENIED = "denied"

        /** 启发式判定：含 secret/token/password/credential/apikey 的内容视为凭据。 */
        @JvmStatic
        fun isCredentialLike(value: String): Boolean {
            val lower = value.lowercase()
            return lower.contains("secret") || lower.contains("token") ||
                lower.contains("password") || lower.contains("credential") ||
                lower.contains("apikey") || lower.contains("api_key")
        }

        @JvmStatic
        fun fromJson(json: String): ToolResult = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): ToolResult =
            ToolResult(
                roundId = obj.optString("round_id", ""),
                toolCallId = obj.optString("tool_call_id", ""),
                status = obj.optString("status", ""),
                output = obj.optString("output", ""),
                error = obj.optJSONObject("error")?.let { ActionError.fromJsonObject(it) },
            )
    }
}

/** 回合最终状态。 */
data class BackgroundTurnFinalState @JvmOverloads constructor(
    val roundId: String,
    val state: String,                   //见 BackgroundTurnState
    val summary: String = "",
    val billableCount: Int = 0,           //计费次数（幂等键去重后）
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("round_id", roundId)
            .put("state", state)
            .put("summary", summary)
            .put("billable_count", billableCount)

    companion object {
        @JvmStatic
        fun fromJson(json: String): BackgroundTurnFinalState = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): BackgroundTurnFinalState =
            BackgroundTurnFinalState(
                roundId = obj.optString("round_id", ""),
                state = obj.optString("state", ""),
                summary = obj.optString("summary", ""),
                billableCount = obj.optInt("billable_count", 0),
            )
    }
}

/** 取消请求。 */
data class BackgroundTurnCancel @JvmOverloads constructor(
    val roundId: String,
    val reason: String = "user",
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("round_id", roundId)
            .put("reason", reason)

    companion object {
        @JvmStatic
        fun fromJson(json: String): BackgroundTurnCancel = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): BackgroundTurnCancel =
            BackgroundTurnCancel(
                roundId = obj.optString("round_id", ""),
                reason = obj.optString("reason", "user"),
            )
    }
}

/** 宿主能力探测结果（兼容旧客户端：不支持时仅回 backgroundTurn=false）。 */
data class ProviderCapabilities @JvmOverloads constructor(
    val backgroundTurn: Boolean = false,
    val protocolVersion: Int = 1,
    val maxToolCallsPerTurn: Int = 0,
    val supportedTools: List<String> = emptyList(),
) {
    fun toJson(): String = toJsonObject().toString()

    fun toJsonObject(): JSONObject =
        JSONObject()
            .put("background_turn", backgroundTurn)
            .put("protocol_version", protocolVersion)
            .put("max_tool_calls_per_turn", maxToolCallsPerTurn)
            .put("supported_tools", JSONArray(supportedTools))

    companion object {
        @JvmStatic
        fun fromJson(json: String): ProviderCapabilities = fromJsonObject(JSONObject(json))

        @JvmStatic
        fun fromJsonObject(obj: JSONObject): ProviderCapabilities =
            ProviderCapabilities(
                backgroundTurn = obj.optBoolean("background_turn", false),
                protocolVersion = obj.optInt("protocol_version", 1),
                maxToolCallsPerTurn = obj.optInt("max_tool_calls_per_turn", 0),
                supportedTools = obj.optJSONArray("supported_tools")?.toStringListSafe() ?: emptyList(),
            )
    }
}

private fun JSONArray.toStringListSafe(): List<String> =
    List(length()) { index -> optString(index) }

private fun JSONObject.toStringMapSafe(): Map<String, String> =
    keys().asSequence().associateWith { key -> optString(key) }
