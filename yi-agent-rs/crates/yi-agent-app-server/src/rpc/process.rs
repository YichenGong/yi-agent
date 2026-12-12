//! `process/*` 域的 RPC 处理函数。
//!
//! 从 `server.rs` 的 `serve()` dispatch 逐字搬出(Task 3 batch 2)。按 thread 的进程管理器(list/read/kill);kill 仍是 admin 门禁(门禁在主循环、未随域搬移)。
//!
//! 臂体保持原样,只有两处改名:主循环局部量改走 [`AppState`] 字段(`hub` ->
//! `state.hub` 等;字段本身已是引用,故冗余的 `&` 一并去掉),以及 `continue`
//! 换成 `return Ok(Flow::Continue)`——后者的语义由 `serve()` 翻回 `continue`,
//! 与搬移前逐字一致。

use serde_json::json;
use std::sync::Arc;

use crate::protocol::{RequestEnvelope, RequestId, RpcError};
use crate::rpc::{AppState, Flow};
use crate::server::{err_response, ok_response, write_response};

/// 把一个进程快照的 JSON 值补上 `detected_urls`（从输出里解析出的本机 dev
/// server 地址）。空则整个键省略：旧客户端不认识它，省略比塞一个空数组更贴近
/// 「本进程没有可预览地址」的实情。
fn attach_detected_urls(mut value: serde_json::Value, combined_output: &str) -> serde_json::Value {
    let urls = crate::preview_urls::extract_local_urls(combined_output);
    if let (false, Some(object)) = (urls.is_empty(), value.as_object_mut()) {
        object.insert(
            "detected_urls".to_string(),
            serde_json::Value::Array(urls.into_iter().map(serde_json::Value::String).collect()),
        );
    }
    value
}

/// Optional pagination fields are typed rather than silently defaulting malformed input.
/// Parse the whole params object, deliberately ignoring thread/process metadata and
/// unknown fields; optional null values retain the semantics of omitted fields.
#[derive(serde::Deserialize)]
struct ProcessReadOptions {
    cursor: Option<u64>,
    max_bytes: Option<usize>,
}

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答,主循环回到下一轮」(等价于搬移前臂
/// 里的 `continue`);[`Flow::Unknown`] 表示方法不在本域内,交回 `serve()` 的原始
/// dispatch(走既有的 `method_not_found`),响应形状与搬移前一致。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "process/list" => {
            let Some(thread_id) = req
                .params
                .get("thread_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::invalid_params("missing thread_id")),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            // 未知 thread 返回空表而非错误:切走再切回、thread 已删除
            // 都是正常路径,报错只会弹一条无意义的红条。
            //
            // 先克隆进程管理器的 `Arc` 再 await:遍历时每个进程要 `read` 一次输出
            // 缓冲(非破坏性快照),若直接持有 `state.threads` 的借用会跨 await,
            // 与 `&mut AppState` 冲突。
            let manager = state
                .threads
                .get(&thread_id)
                .map(|s| Arc::clone(&s.process_manager));
            let processes = match &manager {
                Some(manager) => {
                    let mut decorated = Vec::new();
                    for snapshot in manager.list() {
                        let value = match serde_json::to_value(&snapshot) {
                            Ok(value) => value,
                            Err(_) => continue,
                        };
                        // `read` 失败(进程刚退出等)只意味着这一步没有可解析的输出,
                        // 不该让整个 `process/list` 报错。
                        let combined = match manager
                            .read(
                                yi_agent_tools::ProcessSelector::Id(snapshot.process_id.clone()),
                                None,
                                64 * 1024,
                            )
                            .await
                        {
                            Ok(result) => format!("{}\n{}", result.stdout, result.stderr),
                            Err(_) => String::new(),
                        };
                        decorated.push(attach_detected_urls(value, &combined));
                    }
                    decorated
                }
                None => Vec::new(),
            };
            write_response(
                state.hub,
                state.client,
                ok_response(id, json!({ "processes": processes })),
            )
            .await?;
        }
        "process/read" => {
            let Some(thread_id) = req
                .params
                .get("thread_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::invalid_params("missing thread_id")),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            let Some(process_id) = req
                .params
                .get("process_id")
                .and_then(|v| v.as_str())
                .filter(|value| !value.trim().is_empty())
                .map(str::to_string)
            else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::invalid_params("missing process_id")),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            let Some(session) = state.threads.get(&thread_id) else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::unknown_thread(&thread_id)),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            let options: ProcessReadOptions = match serde_json::from_value(req.params.clone()) {
                Ok(options) => options,
                Err(err) => {
                    write_response(
                        state.hub,
                        state.client,
                        err_response(
                            id,
                            RpcError::invalid_params(format!("invalid read arguments: {err}")),
                        ),
                    )
                    .await?;
                    return Ok(Flow::Continue);
                }
            };
            let cursor = options.cursor;
            let max_bytes = options.max_bytes.unwrap_or(64 * 1024);
            match session
                .process_manager
                .read(
                    yi_agent_tools::ProcessSelector::Id(process_id),
                    cursor,
                    max_bytes,
                )
                .await
            {
                Ok(result) => {
                    write_response(
                        state.hub,
                        state.client,
                        ok_response(
                            id,
                            serde_json::to_value(result).unwrap_or(serde_json::Value::Null),
                        ),
                    )
                    .await?
                }
                Err(message) => {
                    write_response(
                        state.hub,
                        state.client,
                        err_response(id, RpcError::invalid_params(message)),
                    )
                    .await?
                }
            }
        }
        "process/kill" => {
            let Some(thread_id) = req
                .params
                .get("thread_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::invalid_params("missing thread_id")),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            let Some(process_id) = req
                .params
                .get("process_id")
                .and_then(|v| v.as_str())
                .filter(|value| !value.trim().is_empty())
                .map(str::to_string)
            else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::invalid_params("missing process_id")),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            let Some(session) = state.threads.get(&thread_id) else {
                write_response(
                    state.hub,
                    state.client,
                    err_response(id, RpcError::unknown_thread(&thread_id)),
                )
                .await?;
                return Ok(Flow::Continue);
            };
            match session
                .process_manager
                .kill(yi_agent_tools::ProcessSelector::Id(process_id))
                .await
            {
                Ok(()) => {
                    write_response(
                        state.hub,
                        state.client,
                        ok_response(id, json!({ "ok": true })),
                    )
                    .await?
                }
                Err(message) => {
                    write_response(
                        state.hub,
                        state.client,
                        err_response(id, RpcError::invalid_params(message)),
                    )
                    .await?
                }
            }
        }
        // 域内兜底:本模块只实现上面列出的方法。若 `domain_for` 把别的同前缀
        // 方法也划给本域,交回 `serve()` 原始 dispatch,而不是在这里自行编造响应。
        _ => return Ok(Flow::Unknown),
    }
    // 臂体走完而**没有** `continue` 的路径,在搬移前同样落到本轮 dispatch 的
    // 末尾、回到主循环下一轮 —— 即与 `continue` 等价,故统一在此收束。
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 有本机地址时以数组挂上；`0.0.0.0` 归一化后也照常出现。
    #[test]
    fn attaches_detected_urls_when_present() {
        let value = json!({ "process_id": "p1", "status": "running" });
        let decorated = attach_detected_urls(value, "VITE ready http://0.0.0.0:5173/\n");
        assert_eq!(
            decorated["detected_urls"],
            json!(["http://localhost:5173/"])
        );
        assert_eq!(decorated["process_id"], "p1");
    }

    /// 没有本机地址时整个键省略，而不是 `[]`。
    #[test]
    fn omits_detected_urls_when_absent() {
        let value = json!({ "process_id": "p1" });
        let decorated = attach_detected_urls(value, "no server here");
        assert!(decorated.get("detected_urls").is_none());
    }
}
