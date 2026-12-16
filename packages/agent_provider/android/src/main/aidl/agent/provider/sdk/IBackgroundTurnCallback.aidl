//Napaxi 后台双向回合 —— 调用方回调（反向工具调用与最终状态）
//工单 2026121600121741529：工具调用请求与最终状态走同一条后台通道。
package agent.provider.sdk;

/**
 * 调用方实现并注册的回调 binder：
 *   onToolCall —— 宿主反向请求工具调用（调用方在自己的进程执行，不切屏）；
 *   onFinalState —— 回合终态（DONE/CANCELED/TIMEOUT/ERROR/REVOKED）；
 *   onCancelAck —— 取消确认。
 * 全部经后台 binder，不打开 Activity。
 */
interface IBackgroundTurnCallback {
    /** 宿主请求调用方执行某工具；返回调用方应尽快通过 IAgentBackgroundTurn.returnToolResult 回传结果。 */
    void onToolCall(String toolCallJson);

    /** 回合最终状态 JSON。 */
    void onFinalState(String stateJson);

    /** 取消确认。 */
    void onCancelAck(String ackJson);
}
