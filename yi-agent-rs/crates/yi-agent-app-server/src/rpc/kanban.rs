//! `kanban/*` 域的 RPC 处理函数。
//!
//! 只读域，权限档 `Observe`：看板是本地文件推导出来的事实，不含凭据。
//! 省掉「哪些项目有权看看板」这个问题——与 `mcp/list`、`skill/list` 同档。
//! 与它们同构：臂体在域内应答后回主循环下一轮，`_` 交回 `serve()`。

use crate::protocol::{RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};
use crate::server::{ok_response, write_response};

/// 读看板的超时。短是刻意的：调用方是桌面面板的一次刷新，等太久不如先显示
/// 「不可用」——那是一个正常状态，不是失败。
const BOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// 处理本域的一个 RPC 请求。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        // 会话页看板面板：一次取全部卡片，列映射交给前端。
        //
        // 应答永远是 `ok` 信封，`state` 字段区分 `ok` / `unavailable`：
        // 「没有板可看」不是错误，当错误会让会话页在正常启停中闪红。
        "kanban/board" => {
            let workdir = state.theme_handle.workdir();
            let payload = crate::kanban_rpc::board_payload(workdir, BOARD_TIMEOUT);
            write_response(state.hub, state.client, ok_response(id, payload)).await?;
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    /// 没有清单时回答 unavailable，且确实是 `ok` 信封——不是错误帧。
    #[test]
    fn an_unregistered_board_answers_unavailable_not_an_error() {
        let workdir = tempfile::tempdir().unwrap();
        let payload =
            crate::kanban_rpc::board_payload(workdir.path(), std::time::Duration::from_millis(100));
        assert_eq!(payload["state"], "unavailable");
    }
}
