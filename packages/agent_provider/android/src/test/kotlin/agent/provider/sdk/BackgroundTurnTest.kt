package agent.provider.sdk

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * 后台双向单次回合内核单测（工单 2026121600121741529）。
 * 覆盖：状态机单调性、防重放、授权/撤销、操作白名单隔离、计费幂等、凭据脱敏、能力探测往返。
 */
class BackgroundTurnTest {

    @Before
    fun setUp() {
        BackgroundTurnGuard.reset()
    }

    @Test
    fun stateMachine_monotonic_noRollback() {
        assertEquals(BackgroundTurnState.RUNNING, BackgroundTurnState.next(BackgroundTurnState.INIT, BackgroundTurnState.RUNNING))
        assertEquals(BackgroundTurnState.TOOL_CALLING, BackgroundTurnState.next(BackgroundTurnState.RUNNING, BackgroundTurnState.TOOL_CALLING))
        assertEquals(BackgroundTurnState.RUNNING, BackgroundTurnState.next(BackgroundTurnState.TOOL_CALLING, BackgroundTurnState.RUNNING))
        assertEquals(BackgroundTurnState.DONE, BackgroundTurnState.next(BackgroundTurnState.RUNNING, BackgroundTurnState.DONE))
        // 终态不回退
        assertEquals(null, BackgroundTurnState.next(BackgroundTurnState.DONE, BackgroundTurnState.RUNNING))
        assertEquals(null, BackgroundTurnState.next(BackgroundTurnState.CANCELED, BackgroundTurnState.DONE))
        // 不重复迁移
        assertEquals(null, BackgroundTurnState.next(BackgroundTurnState.RUNNING, BackgroundTurnState.RUNNING))
    }

    @Test
    fun stateMachine_terminalFlags() {
        assertTrue(BackgroundTurnState.isTerminal(BackgroundTurnState.DONE))
        assertTrue(BackgroundTurnState.isTerminal(BackgroundTurnState.CANCELED))
        assertTrue(BackgroundTurnState.isTerminal(BackgroundTurnState.TIMEOUT))
        assertTrue(BackgroundTurnState.isTerminal(BackgroundTurnState.REVOKED))
        assertFalse(BackgroundTurnState.isTerminal(BackgroundTurnState.RUNNING))
    }

    @Test
    fun replay_protection_consumesNonceOnce() {
        val req = sampleRequest(nonce = "n1")
        val now = 1_000_000L
        assertEquals(GuardVerdict.Allow, BackgroundTurnGuard.checkReplay(req, now))
        val second = BackgroundTurnGuard.checkReplay(req, now + 1_000)
        assertTrue(second is GuardVerdict.Reject)
        assertEquals("replay", (second as GuardVerdict.Reject).code)
    }

    @Test
    fun replay_missingNonceRejected() {
        val req = sampleRequest(nonce = "")
        val verdict = BackgroundTurnGuard.checkReplay(req, 1L)
        assertTrue(verdict is GuardVerdict.Reject)
        assertEquals("missing_nonce", (verdict as GuardVerdict.Reject).code)
    }

    @Test
    fun authorization_grantRevoke() {
        assertFalse(BackgroundTurnGuard.isGranted("com.caller"))
        assertTrue(BackgroundTurnGuard.verifyAuthorization("com.caller") is GuardVerdict.Reject)

        BackgroundTurnGuard.grantBackgroundTurn("com.caller")
        assertTrue(BackgroundTurnGuard.isGranted("com.caller"))
        assertTrue(BackgroundTurnGuard.verifyAuthorization("com.caller").isAllowed)

        BackgroundTurnGuard.revokeBackgroundTurn("com.caller")
        assertFalse(BackgroundTurnGuard.isGranted("com.caller"))
        val revoked = BackgroundTurnGuard.verifyAuthorization("com.caller")
        assertTrue(revoked is GuardVerdict.Reject)
        assertEquals("revoked", (revoked as GuardVerdict.Reject).code)
    }

    @Test
    fun authorization_missingCallerRejected() {
        val verdict = BackgroundTurnGuard.verifyAuthorization("")
        assertTrue(verdict is GuardVerdict.Reject)
        assertEquals("missing_caller", (verdict as GuardVerdict.Reject).code)
    }

    @Test
    fun toolAllowlist_isolatesChatWorkspaceCredential() {
        val allowed = setOf("screenshot", "tap", "text_input")
        assertTrue(BackgroundTurnGuard.verifyToolAllowed("tap", allowed).isAllowed)
        assertTrue(BackgroundTurnGuard.verifyToolAllowed("screenshot", allowed).isAllowed)

        val chat = BackgroundTurnGuard.verifyToolAllowed("chat_send", allowed)
        assertTrue(chat is GuardVerdict.Reject)
        assertEquals("isolated_tool", (chat as GuardVerdict.Reject).code)

        val ws = BackgroundTurnGuard.verifyToolAllowed("workspace_open", allowed)
        assertTrue((ws as GuardVerdict.Reject).code == "isolated_tool")

        val cred = BackgroundTurnGuard.verifyToolAllowed("credential_read", allowed)
        assertTrue((cred as GuardVerdict.Reject).code == "isolated_tool")

        val notAllowed = BackgroundTurnGuard.verifyToolAllowed("dangerous_tool", allowed)
        assertTrue(notAllowed is GuardVerdict.Reject)
        assertEquals("tool_not_allowed", (notAllowed as GuardVerdict.Reject).code)

        val empty = BackgroundTurnGuard.verifyToolAllowed("", allowed)
        assertTrue((empty as GuardVerdict.Reject).code == "empty_tool")
    }

    @Test
    fun billing_idempotent_oncePerToolCall() {
        assertTrue(BackgroundTurnGuard.billOnce("r1", "t1"))
        assertFalse(BackgroundTurnGuard.billOnce("r1", "t1"))
        assertTrue(BackgroundTurnGuard.billOnce("r1", "t2"))
        assertFalse(BackgroundTurnGuard.billOnce("r1", "t2"))
    }

    @Test
    fun toolResult_credentialRedaction() {
        val result = ToolResult(roundId = "r1", toolCallId = "t1", status = ToolResult.OK, output = "user_apikey=sk-secret123")
        val json = result.toJson(redact = true)
        assertTrue(json.contains("<redacted>"))
        assertFalse(json.contains("sk-secret123"))
        assertFalse(json.contains("apikey"))

        // 关闭脱敏（仅内部信任通道）保留原文
        val plain = result.toJson(redact = false)
        assertTrue(plain.contains("sk-secret123"))
    }

    @Test
    fun toolResult_isCredentialLike_heuristic() {
        assertTrue(ToolResult.isCredentialLike("Bearer token=xyz"))
        assertTrue(ToolResult.isCredentialLike("user_password=abc"))
        assertTrue(ToolResult.isCredentialLike("credential_blob"))
        assertTrue(ToolResult.isCredentialLike("apikey=..."))
        assertTrue(ToolResult.isCredentialLike("api_key=..."))
        assertFalse(ToolResult.isCredentialLike("plain text payload"))
    }

    @Test
    fun models_requestRoundTrip() {
        val req = sampleRequest(roundId = "r2", nonce = "n2")
        val parsed = BackgroundTurnRequest.fromJson(req.toJson())
        assertEquals(req.roundId, parsed.roundId)
        assertEquals(req.nonce, parsed.nonce)
        assertEquals(req.callerPackage, parsed.callerPackage)
        assertEquals(req.allowedTools, parsed.allowedTools)
        assertEquals(req.modelId, parsed.modelId)
        assertEquals(req.timeoutMillis, parsed.timeoutMillis)
    }

    @Test
    fun models_acceptRoundTrip() {
        val accept = BackgroundTurnAccept(BackgroundTurnAccept.ACCEPTED, "r3", "ok")
        val parsed = BackgroundTurnAccept.fromJson(accept.toJson())
        assertEquals("accepted", parsed.status)
        assertEquals("r3", parsed.roundId)
    }

    @Test
    fun models_capabilitiesRoundTrip() {
        val caps = ProviderCapabilities(backgroundTurn = true, protocolVersion = 1, maxToolCallsPerTurn = 16, supportedTools = listOf("tap", "screenshot"))
        val parsed = ProviderCapabilities.fromJson(caps.toJson())
        assertTrue(parsed.backgroundTurn)
        assertEquals(16, parsed.maxToolCallsPerTurn)
        assertEquals(listOf("tap", "screenshot"), parsed.supportedTools)
    }

    @Test
    fun models_finalStateAndCancelRoundTrip() {
        val final = BackgroundTurnFinalState("r4", BackgroundTurnState.DONE, "completed", billableCount = 3)
        val parsed = BackgroundTurnFinalState.fromJson(final.toJson())
        assertEquals(BackgroundTurnState.DONE, parsed.state)
        assertEquals(3, parsed.billableCount)

        val cancel = BackgroundTurnCancel("r4", "user")
        val parsedCancel = BackgroundTurnCancel.fromJson(cancel.toJson())
        assertEquals("user", parsedCancel.reason)
    }

    @Test
    fun contract_constantsDefined() {
        assertEquals("agent.provider.action.BACKGROUND_TURN", AgentProviderContract.ACTION_BACKGROUND_TURN)
        assertEquals("agent.provider.extra.BACKGROUND_TURN_REQUEST_JSON", AgentProviderContract.EXTRA_BACKGROUND_TURN_REQUEST_JSON)
    }

    @Test
    fun callerVerify_uidAndSignatureMismatch() {
        val req = sampleRequest(roundId = "r5", nonce = "n5")
        // UID 不匹配
        val uidBad = BackgroundTurnGuard.verifyCaller(req, callerUid = req.callerUid + 1, callerSigningCertSha256 = req.callerSigningCertSha256, trustedBinding = null)
        assertTrue((uidBad as GuardVerdict.Reject).code == "uid_mismatch")
        // 签名不匹配
        val sigBad = BackgroundTurnGuard.verifyCaller(req, callerUid = req.callerUid, callerSigningCertSha256 = "deadbeef", trustedBinding = null)
        assertTrue((sigBad as GuardVerdict.Reject).code == "signature_mismatch")
        // 一致 → allow
        val ok = BackgroundTurnGuard.verifyCaller(req, callerUid = req.callerUid, callerSigningCertSha256 = req.callerSigningCertSha256, trustedBinding = null)
        assertTrue(ok.isAllowed)
    }

    private fun sampleRequest(
        roundId: String = "r0",
        nonce: String = "n0",
        callerPackage: String = "com.caller",
    ): BackgroundTurnRequest =
        BackgroundTurnRequest(
            protocolVersion = 1,
            roundId = roundId,
            nonce = nonce,
            callerPackage = callerPackage,
            callerUid = 10042,
            callerSigningCertSha256 = "abc123sha256",
            modelId = "model-selected",
            intent = "打开设置并切换开关",
            allowedTools = listOf("screenshot", "tap", "text_input"),
            createdAt = "2026-12-16T12:00:00Z",
            expiresAt = "2026-12-16T12:05:00Z",
            timeoutMillis = 30_000,
        )
}
