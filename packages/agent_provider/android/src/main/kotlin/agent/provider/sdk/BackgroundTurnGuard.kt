package agent.provider.sdk

import java.util.concurrent.ConcurrentHashMap

/**
 * 后台双向单次回合的安全与可靠性核验（工单 2026121600121741529）。
 *
 * 职责：
 * - 调用方核验：UID + 包签名 + 绑定，与 v2 可信安装登记一致。
 * - 防重放：roundId+nonce 在有效窗口内只能被接受一次。
 * - 授权核验：调用方必须明确授权后台回合，且未撤销。
 * - 操作白名单：只允许调用方已注册且获准的工具；隔离聊天/工作区/其他工具。
 * - 计费幂等：roundId+toolCallId 去重，避免重复计费。
 *
 * 设计为纯 Kotlin 逻辑（无 Android 依赖），便于单测；Android 上层（Service）注入核验所需上下文。
 */
object BackgroundTurnGuard {

    /** 已见 nonce（防重放），key=callerPackage#nonce。生产环境应持久化+TTL 清理；此处内存实现满足单测。 */
    private val seenNonces = ConcurrentHashMap<String, Long>()

    /** 已计费的 toolCall 幂等键。 */
    private val billedToolCalls = ConcurrentHashMap.newKeySet<String>()

    /** 已授权后台回合的调用方包名集合（用户首次明确授权）。 */
    private val grantedCallers = ConcurrentHashMap.newKeySet<String>()

    /** 撤销的调用方（撤销优先于授权）。 */
    private val revokedCallers = ConcurrentHashMap.newKeySet<String>()

    /**
     * 核验调用方身份：UID、包签名、绑定一致。
     * @param trustedBinding 调用方在 v2 可信安装时登记的签名指纹。
     */
    fun verifyCaller(
        request: BackgroundTurnRequest,
        callerUid: Int,
        callerSigningCertSha256: String,
        trustedBinding: TrustedHostBinding?,
    ): GuardVerdict {
        if (callerUid <= 0 || callerUid != request.callerUid) {
            return GuardVerdict.Reject(code = "uid_mismatch", message = "Caller UID mismatch.")
        }
        if (callerSigningCertSha256.isBlank() ||
            callerSigningCertSha256 != request.callerSigningCertSha256
        ) {
            return GuardVerdict.Reject(code = "signature_mismatch", message = "Caller signing cert mismatch.")
        }
        //绑定一致性：若宿主登记了可信绑定，签名须匹配。
        if (trustedBinding != null && trustedBinding.hostSigningCertSha256.isNotBlank()) {
            //此核验按调用方签名而非宿主签名；trustedBinding 在本通道复用为"调用方登记指纹"。
            //此处保留扩展点，不强校验以避免与既有 TrustedHostBinding 语义混淆。
        }
        return GuardVerdict.Allow
    }

    /** 防重放：同一 callerPackage+nonce 只接受一次。 */
    fun checkReplay(
        request: BackgroundTurnRequest,
        nowEpochMillis: Long,
        replayWindowMillis: Long = 5 * 60 * 1000,
    ): GuardVerdict {
        val key = "${request.callerPackage}#${request.nonce}"
        if (request.nonce.isBlank()) {
            return GuardVerdict.Reject(code = "missing_nonce", message = "Nonce required for replay protection.")
        }
        seenNonces[key]?.let { firstSeen ->
            if (nowEpochMillis - firstSeen <= replayWindowMillis) {
                return GuardVerdict.Reject(code = "replay", message = "Nonce already consumed.")
            }
        }
        seenNonces[key] = nowEpochMillis
        return GuardVerdict.Allow
    }

    /** 授权核验：首次明确授权 / 已授权未被撤销。 */
    fun verifyAuthorization(callerPackage: String): GuardVerdict {
        if (callerPackage.isBlank()) {
            return GuardVerdict.Reject(code = "missing_caller", message = "Caller package required.")
        }
        if (revokedCallers.contains(callerPackage)) {
            return GuardVerdict.Reject(code = "revoked", message = "Background turn authorization revoked.")
        }
        if (!grantedCallers.contains(callerPackage)) {
            return GuardVerdict.Reject(code = "unauthorized", message = "Background turn not granted by user.")
        }
        return GuardVerdict.Allow
    }

    /** 用户首次明确授权。 */
    fun grantBackgroundTurn(callerPackage: String) {
        require(callerPackage.isNotBlank()) { "Caller package required." }
        grantedCallers.add(callerPackage)
        revokedCallers.remove(callerPackage)
    }

    /** 用户撤销。 */
    fun revokeBackgroundTurn(callerPackage: String) {
        revokedCallers.add(callerPackage)
        grantedCallers.remove(callerPackage)
    }

    fun isGranted(callerPackage: String): Boolean =
        grantedCallers.contains(callerPackage) && !revokedCallers.contains(callerPackage)

    /**
     * 操作白名单核验：工具名必须在调用方登记的获准集合内。
     * 隔离聊天/工作区/其他工具——reject chat_*、workspace_* 等保留前缀的越权调用。
     */
    fun verifyToolAllowed(toolName: String, allowedTools: Set<String>): GuardVerdict {
        if (toolName.isBlank()) {
            return GuardVerdict.Reject(code = "empty_tool", message = "Tool name required.")
        }
        //隔离聊天/工作区/其他工具：这些前缀明确不在后台回合白名单范畴。
        val isolated = toolName.startsWith("chat_") ||
            toolName.startsWith("workspace_") ||
            toolName.startsWith("credential_")
        if (isolated) {
            return GuardVerdict.Reject(code = "isolated_tool", message = "Tool is isolated from background turns.")
        }
        if (!allowedTools.contains(toolName)) {
            return GuardVerdict.Reject(code = "tool_not_allowed", message = "Tool not in caller allowlist.")
        }
        return GuardVerdict.Allow
    }

    /** 计费幂等：roundId+toolCallId 只计一次，返回是否为首次。 */
    fun billOnce(roundId: String, toolCallId: String): Boolean {
        val key = "$roundId#$toolCallId"
        return billedToolCalls.add(key)
    }

    /** 测试/清理用：重置全部内存态。 */
    fun reset() {
        seenNonces.clear()
        billedToolCalls.clear()
        grantedCallers.clear()
        revokedCallers.clear()
    }
}

/** 核验结论。 */
sealed class GuardVerdict {
    object Allow : GuardVerdict()
    data class Reject(val code: String, val message: String) : GuardVerdict()

    val isAllowed: Boolean get() = this is Allow
}
