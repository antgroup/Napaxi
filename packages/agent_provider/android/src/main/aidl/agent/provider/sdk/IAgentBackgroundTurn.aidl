//Napaxi Android Agent Provider —— 后台双向单次回合通道
//工单 2026121600121741529：请求/反向工具调用/工具结果/最终状态/取消都走同一条后台 binder，不打开 Activity。
package agent.provider.sdk;

import agent.provider.sdk.IBackgroundTurnCallback;

/**
 * 宿主侧承载完整一轮多步工具调用的后台 Service binder。
 * 调用方（已授权的前台第三方应用）bind 后：
 *   1. submitTurn 提交回合请求，获得 roundId；
 *   2. 通过 [IBackgroundTurnCallback] 接收反向工具调用请求(onToolCall)与最终状态(onFinalState)；
 *   3. returnToolResult 回传工具结果；
 *   4. cancel 取消回合。
 * 全程不打开 Activity，不依赖剪贴板/通知点击。
 */
interface IAgentBackgroundTurn {
    /** 提交一个后台单次回合请求；返回回合接受结果 JSON（含 roundId/status）。 */
    String submitTurn(String requestJson);

    /** 回传工具结果 JSON；幂等键=roundId+toolCallId。 */
    String returnToolResult(String resultJson);

    /** 取消回合；幂等。 */
    String cancel(String cancelJson);

    /** 能力探测：返回宿主能力 JSON（是否支持后台双向回合等），兼容旧客户端。 */
    String detectCapabilities();
}
