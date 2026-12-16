package agent.provider.sdk

object AgentProviderContract {
    const val ACTION_INSTALL_AGENT = "agent.provider.action.INSTALL_AGENT"
    const val ACTION_HANDLE_PROPOSAL = "agent.provider.action.HANDLE_PROPOSAL"
    const val ACTION_GET_DIAGNOSTICS = "agent.provider.action.GET_DIAGNOSTICS"
    const val ACTION_RESULT = "agent.provider.action.RESULT"
    const val ACTION_HOST_INSTALL_PROVIDER_AGENT = "agent.host.action.INSTALL_PROVIDER_AGENT"
    const val ACTION_HOST_TRIGGER_AGENT = "agent.host.action.TRIGGER_AGENT"

    const val EXTRA_INSTALL_REQUEST_JSON = "agent.provider.extra.INSTALL_REQUEST_JSON"
    const val EXTRA_INSTALL_RESULT_JSON = "agent.provider.extra.INSTALL_RESULT_JSON"
    const val EXTRA_TRIGGER_REQUEST_JSON = "agent.provider.extra.TRIGGER_REQUEST_JSON"
    const val EXTRA_PROPOSAL_JSON = "agent.provider.extra.PROPOSAL_JSON"
    const val EXTRA_PACKAGE_JSON = "agent.provider.extra.PACKAGE_JSON"
    const val EXTRA_ACTION_JSON = "agent.provider.extra.ACTION_JSON"
    const val EXTRA_RESULT_JSON = "agent.provider.extra.RESULT_JSON"
    const val EXTRA_DIAGNOSTICS_REQUEST_JSON =
        "agent.provider.extra.DIAGNOSTICS_REQUEST_JSON"
    const val EXTRA_DIAGNOSTICS_RESULT_JSON =
        "agent.provider.extra.DIAGNOSTICS_RESULT_JSON"

    // 后台双向单次回合（工单 2026121600121741529）
    const val ACTION_BACKGROUND_TURN = "agent.provider.action.BACKGROUND_TURN"
    const val EXTRA_BACKGROUND_TURN_REQUEST_JSON = "agent.provider.extra.BACKGROUND_TURN_REQUEST_JSON"
    const val EXTRA_BACKGROUND_TURN_ACCEPT_JSON = "agent.provider.extra.BACKGROUND_TURN_ACCEPT_JSON"
    const val EXTRA_BACKGROUND_TURN_FINAL_STATE_JSON = "agent.provider.extra.BACKGROUND_TURN_FINAL_STATE_JSON"
}

object ActionRisk {
    const val LOW = "low"
    const val MEDIUM = "medium"
    const val HIGH = "high"
    const val CRITICAL = "critical"
}

object ConfirmationPolicy {
    const val NONE = "none"
    const val PROVIDER_REQUIRED = "provider_required"
}

object ExecutionMode {
    const val APP_HANDOFF = "app_handoff"
    const val BACKEND_API = "backend_api"
    const val ANDROID_ACTIVITY_RESULT = "android_activity_result"
}

object ActionResultStatus {
    const val SUCCEEDED = "succeeded"
    const val FAILED = "failed"
    const val CANCELED = "canceled"
}

object AgentInstallStatus {
    const val SUCCEEDED = "succeeded"
    const val FAILED = "failed"
    const val CANCELED = "canceled"
}

object DiagnosticsOperation {
    const val LIST = "list"
    const val ACK = "ack"
    const val CONFIGURE = "configure"
}

object DiagnosticLogLevel {
    const val DEBUG = "debug"
    const val INFO = "info"
    const val WARNING = "warning"
    const val ERROR = "error"
    const val CRASH = "crash"
}
