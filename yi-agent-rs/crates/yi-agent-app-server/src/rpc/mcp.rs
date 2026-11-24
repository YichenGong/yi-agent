//! `mcp/*` 域的 RPC 处理函数。
//!
//! 与 `skill/*` 同构:臂体在域内应答后回主循环下一轮,`_` 交回 `serve()` 的原始
//! dispatch。权限档位 `Observe`——只读、不碰凭据值、不落盘,与 `skill/list`、
//! `plugins/list` 同档,故本域**不加**臂内门禁(门禁只落在 `Control`/`Admin`
//! 方法上,见 `serve()` 里的 `ADMIN_METHODS` 与各域内的 `client_scope` 判断)。

use crate::protocol::{RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};
use crate::server::{err_response, ok_response, write_response};

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答,主循环回到下一轮」;
/// [`Flow::Unknown`] 表示方法不在本域内,交回 `serve()` 的原始 dispatch。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        // 设置页「MCP」面板:按项目列出 server 与缓存中的工具清单。
        "mcp/list" => {
            match crate::mcp_rpc::handle_mcp_request(
                state.theme_handle.workdir(),
                req.method.as_str(),
                &req.params,
            ) {
                Ok(value) => {
                    write_response(state.hub, state.client, ok_response(id, value)).await?
                }
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?
                }
            }
        }
        // 改配置与 `flags/set` / `model/upsert` 同档:需要 Control。
        // 只读的 `mcp/list` 保持 `Observe`,手机上也能看。
        "mcp/set" => {
            if state.client_scope < crate::protocol::Scope::Control {
                write_response(
                    state.hub,
                    state.client,
                    err_response(
                        id,
                        crate::protocol::RpcError::insufficient_scope(
                            crate::protocol::Scope::Control,
                        ),
                    ),
                )
                .await?;
                return Ok(Flow::Continue);
            }
            match crate::mcp_rpc::handle_mcp_request(
                state.theme_handle.workdir(),
                req.method.as_str(),
                &req.params,
            ) {
                Ok(value) => {
                    // 配置已落盘。若该请求点名了正在跑的 thread，立刻让它重载，
                    // 否则用户要等到下一次进程重启才看到新工具集。
                    //
                    // 只对**指定的** thread 重载：`mcp.json` 是项目级文件，但
                    // 同一项目下可能开着多个会话，逐个重载会重复探测。
                    //
                    // 重载会真的去 spawn/探测 MCP server（`npx` 首次拉包最坏
                    // 几十秒/个），所以**不能**在这里 await 回包：本函数跑在主循环
                    // 里，占住它就等于读不到任何后续帧——包括审批回执，那会让
                    // 一个等待中的 turn 永远等到超时。发出去即返回，失败只记日志。
                    if let Some(thread_id) = req
                        .params
                        .get("threadId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Some(session) = state.threads.get(thread_id)
                    {
                        let session_tx = session.session_tx.clone();
                        let thread_id = thread_id.to_string();
                        tokio::spawn(async move {
                            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                            if session_tx
                                .send(crate::session::SessionCommand::ReloadMcp { reply: reply_tx })
                                .await
                                .is_err()
                            {
                                return;
                            }
                            // 探测失败不该让写盘回错——写盘已经成功了。
                            if let Ok(Err(cause)) = reply_rx.await {
                                tracing::warn!(
                                    %thread_id,
                                    %cause,
                                    "MCP reload after mcp/set reported probe failures"
                                );
                            }
                        });
                    }
                    write_response(state.hub, state.client, ok_response(id, value)).await?
                }
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?
                }
            }
        }
        // 域内兜底:本模块只实现上面列出的方法。
        _ => return Ok(Flow::Unknown),
    }
    // 臂体走完而**没有** `continue` 的路径,在搬移前同样落到本轮 dispatch 的
    // 末尾、回到主循环下一轮 —— 即与 `continue` 等价,故统一在此收束。
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    /// `mcp/set` 带 `threadId` 时的重载必须**在后台**跑。
    ///
    /// 这个 handler 在主循环里被 await:一旦在这里等 `ReloadMcp` 的回包,整条
    /// 读帧路径就停住——期间任何 RPC(包括审批回执)都进不来。用处是刷新工具集,
    /// 代价却是让一个正在等人的 turn 等到超时,方向完全反了。`ReloadMcp` 会真的
    /// spawn/探测 MCP server(`npx` 首次拉包最坏几十秒/个),所以这条约束不是
    /// 理论洁癖。
    ///
    /// 判据写在源码结构上:`tokio::spawn` 出现在重载块里,且该块内不再直接
    /// `reply_rx.await`(它只能出现在 spawn 的 future 里)。
    #[test]
    fn mcp_set_reloads_on_the_selected_thread_in_the_background() {
        let source = include_str!("mcp.rs");
        let start = source
            .find("if let Some(thread_id) = req")
            .expect("the reload block must exist");
        let end = source[start..]
            .find("write_response(state.hub, state.client, ok_response(id, value))")
            .map(|offset| start + offset)
            .expect("the reload block must be followed by the response");
        let block = &source[start..end];
        assert!(
            block.contains("tokio::spawn"),
            "the reload must be spawned off the main loop: {block}"
        );
        // 回包只能出现在 spawn 的 future 里：截到 `});` 之前，不应再有 await。
        let spawned = &block[block.find("tokio::spawn").expect("spawn")..];
        let future_end = spawned
            .find("});")
            .expect("the spawned future must be closed");
        let outside = format!(
            "{}{}",
            &block[..block.find("tokio::spawn").unwrap()],
            &spawned[future_end..]
        );
        assert!(
            !outside.contains("reply_rx.await"),
            "awaiting the reload reply outside the spawned task would stall the read \
             loop (and approval responses with it): {outside}"
        );
    }
}
