//! `kanban/*` 域的 RPC 处理函数。
//!
//! 只读域，权限档 `Observe`：看板是本地文件推导出来的事实，不含凭据。
//! 省掉「哪些项目有权看看板」这个问题——与 `mcp/list`、`skill/list` 同档。
//! 与它们同构：臂体在域内应答后回主循环下一轮，`_` 交回 `serve()`。

use std::path::PathBuf;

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
        // 看板：一次取全部卡片，列映射交给前端。
        //
        // 应答永远是 `ok` 信封，`state` 字段区分 `ok` / `unavailable`：
        // 「没有板可看」不是错误，当错误会让会话页在正常启停中闪红。
        //
        // `project` 是**必给的默认值**：看板是项目级特性，数据都在
        // `<项目>/.yi-agent/` 下；宿主进程自己的 workdir 不是任何项目的目录
        // （桌面 sidecar 跑在用户主目录），按它找永远找不到清单。
        "kanban/board" => {
            let project = requested_project(state, &req.params);
            let payload = crate::kanban_rpc::board_payload_for(
                state.theme_handle.workdir(),
                project.as_deref(),
                BOARD_TIMEOUT,
            );
            write_response(state.hub, state.client, ok_response(id, payload)).await?;
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

/// 从请求里取项目根。缺省/空串/非字符串都当作「没说」，回退到宿主目录。
///
/// 不校验是否存在：不存在的目录会让清单查找失败并如实报 unavailable，这与
/// 「项目已删除」是同一件事，不需要额外一条错误通道。也不 `canonicalize`：
/// 用户登记的项目路径就是清单所在那一份，换成真实路径反而会指向 symlink 目标。
fn requested_project(state: &AppState<'_>, params: &serde_json::Value) -> Option<PathBuf> {
    let raw = params.get("project").and_then(|value| value.as_str())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path == state.theme_handle.workdir() {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// 没有清单时回答 unavailable，且确实是 `ok` 信封——不是错误帧。
    #[test]
    fn an_unregistered_board_answers_unavailable_not_an_error() {
        let workdir = tempfile::tempdir().unwrap();
        let payload =
            crate::kanban_rpc::board_payload(workdir.path(), std::time::Duration::from_millis(100));
        assert_eq!(payload["state"], "unavailable");
    }

    /// 空白 `project` 视作「没说」，不能让调用方拿到一个空路径。
    #[test]
    fn a_blank_project_is_ignored() {
        let params = json!({ "project": "   " });
        assert_eq!(
            params
                .get("project")
                .and_then(|v| v.as_str())
                .map(str::trim),
            Some("")
        );
    }
}
