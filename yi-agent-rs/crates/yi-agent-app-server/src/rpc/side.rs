//! `side/*` 域：旁支会话的四个方法（spec §5.2）。
//!
//! 三条硬规则：
//!
//! 1. **门禁顺序固定。** 先过实验开关（关掉时 `-32601 method_not_found`，客户端
//!    据此区分「本版本没有旁支」与「你没有权限」），再查认证与 `Scope::Control`。
//!    四个方法全部要求 `Control`：旁支会花真钱、读父会话内容，Observe 掩码级
//!    只读视图不得触碰它。
//! 2. **慢活不在请求路径上。** `open` 要解析父来源（冷父还要同步读盘）、
//!    `close` 要等 runner 收敛。这些都 spawn 成独立 task，主循环只做参数校验与
//!    派发。主循环是单 task，内联 `await` 会把所有连接一起堵住。
//! 3. **不借 `AppState<'a>` 跨 spawn。** 那个结构按请求借用主循环的局部量，
//!    move 进 task 就是悬空引用。派发前只把 `SideAppBridge` 与 `SideResponseSender`
//!    克隆成 owned。
//!
//! 日志只记 method / request id / 稳定 reason。**不记**正文与 item。

use std::sync::Arc;

use crate::protocol::{
    RequestEnvelope, RequestId, RpcError, Scope, SideCloseParams, SideCloseResult,
    SideCloseStateWire, SideOpenParams, SideTurnInterruptParams, SideTurnStartParams,
};
use crate::rpc::{AppState, Flow};
use crate::server::{SideResponseSender, err_response, write_response};
use yi_agent_runtime::side_conversation::{CloseOutcome, CloseReason, SideError, SideErrorReason};

/// 本域认领的方法（与 `side_methods_baseline.txt` 一一对应）。
pub(crate) fn owns(method: &str) -> bool {
    matches!(
        method,
        "side/open" | "side/turnStart" | "side/turnInterrupt" | "side/close"
    )
}

/// 该方法要求的最低权限档。
///
/// 四个方法一律 `Control`：没有只读的旁支方法（旧的 `list` / `readItems` 已删），
/// 旁支的通知也只定向发给打开它的那条连接。
fn required_scope(_method: &str) -> Scope {
    Scope::Control
}

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    let method = req.method.as_str();
    if !owns(method) {
        return Ok(Flow::Unknown);
    }
    // 功能不存在时，权限档不构成回答：客户端要能区分「本版本没有旁支」与
    // 「你没有权限」，否则会渲染一个必然失败的面板。
    if !(state.side_gate)() {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::method_not_found(method)),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    if state.client_scope < required_scope(method) {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::insufficient_scope(required_scope(method))),
        )
        .await?;
        return Ok(Flow::Continue);
    }

    // 参数在请求路径上解：「形状不对」必须立刻回给调用方，且不能占一个 task
    // 名额。读盘、装 runner、等收敛都在后面 spawn 出去。
    let bridge = Arc::clone(state.side_bridge);
    let owner = state.client.as_str().to_string();
    let responder = SideResponseSender::new(Arc::clone(state.hub), state.client.clone());

    match method {
        "side/open" => {
            let params: SideOpenParams = match parse(&req.params) {
                Ok(params) => params,
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?;
                    return Ok(Flow::Continue);
                }
            };
            let id_for_task = id.clone();
            state.side_tasks.spawn(async move {
                let result = bridge
                    .open(&owner, &params.parent_thread_id, params.request_id)
                    .await;
                responder.send(id_for_task, result).await;
            });
        }
        "side/turnStart" => {
            let params: SideTurnStartParams = match parse(&req.params) {
                Ok(params) => params,
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?;
                    return Ok(Flow::Continue);
                }
            };
            let id_for_task = id.clone();
            state.side_tasks.spawn(async move {
                let result = bridge
                    .turn_start(&owner, &params.side_id, params.request_id, params.text)
                    .await;
                responder.send(id_for_task, result).await;
            });
        }
        "side/turnInterrupt" => {
            let params: SideTurnInterruptParams = match parse(&req.params) {
                Ok(params) => params,
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?;
                    return Ok(Flow::Continue);
                }
            };
            let id_for_task = id.clone();
            state.side_tasks.spawn(async move {
                let result = bridge
                    .interrupt(&owner, &params.side_id, params.turn_id.as_deref())
                    .await
                    .map(|()| serde_json::json!({ "ok": true }));
                responder.send(id_for_task, result).await;
            });
        }
        "side/close" => {
            let params: SideCloseParams = match parse(&req.params) {
                Ok(params) => params,
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?;
                    return Ok(Flow::Continue);
                }
            };
            // 组合校验：形状合法不代表组合合法。至少给一个定位字段。
            if params.side_id.is_none() && params.parent_thread_id.is_none() {
                write_response(
                    state.hub,
                    state.client,
                    err_response(
                        id,
                        RpcError::side(&SideError::new(
                            SideErrorReason::InvalidParams,
                            "需要 sideId 或 parentThreadId",
                        )),
                    ),
                )
                .await?;
                return Ok(Flow::Continue);
            }
            let id_for_task = id.clone();
            state.side_tasks.spawn(async move {
                let result = bridge
                    .close(
                        &owner,
                        params.side_id.as_deref(),
                        params.parent_thread_id.as_deref(),
                        CloseReason::UserClosed,
                    )
                    .await
                    .map(close_result);
                responder.send(id_for_task, result).await;
            });
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

/// 把关闭结论映射成线上形状。
///
/// `failed` 不是「没关」：它表示 runner 没能证明排空（资源仍被隔离占位），
/// 客户端可以重试；`closed` 才是终态。
fn close_result(outcome: CloseOutcome) -> SideCloseResult {
    match outcome {
        CloseOutcome::Closed => SideCloseResult {
            state: SideCloseStateWire::Closed,
            message: None,
        },
        CloseOutcome::Failed(message) => SideCloseResult {
            state: SideCloseStateWire::Failed,
            message: Some(message),
        },
    }
}

/// 解请求参数,把 serde 的报错压成 `invalid_params`。
///
/// serde 的原文会带上字段名与类型,足以让客户端定位问题,且不含用户正文;
/// `deny_unknown_fields` 触发的「未知字段」也走这里。
fn parse<T: serde::de::DeserializeOwned>(params: &serde_json::Value) -> Result<T, RpcError> {
    serde_json::from_value(params.clone()).map_err(|error| {
        RpcError::side(&SideError::new(
            SideErrorReason::InvalidParams,
            format!("参数不合法：{error}"),
        ))
    })
}

#[cfg(test)]
mod tests;
