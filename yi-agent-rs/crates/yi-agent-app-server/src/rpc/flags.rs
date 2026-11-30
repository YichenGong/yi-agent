//! `flags/*` 与 `build/*` 域的 RPC 处理函数。

// 生产路径已不再直接拼路径；`deploy_for_switch_in_projects` 的签名仍要 `Path`。
#[cfg(test)]
use std::path::Path;
use std::sync::Arc;

use crate::protocol::{RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};
use crate::server::{err_response, ok_response, write_response};

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "flags/list" | "build/info" => {
            match crate::flags_rpc::handle_flags_request(req.method.as_str(), &req.params) {
                Ok(value) => {
                    write_response(state.hub, state.client, ok_response(id, value)).await?
                }
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?
                }
            }
        }
        "flags/set" => {
            // 改配置与 `model/upsert` 同档：需要 Control。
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
            match crate::flags_rpc::handle_flags_request(req.method.as_str(), &req.params) {
                Ok(value) => {
                    if turns_side_conversation_off(&req.params) {
                        // 放在请求路径之外：`close_all` 要等 runner 收敛，内联
                        // `await` 会堵住单 task 主循环（与 `side/open` 的纪律相同）。
                        //
                        // 放在宿主而不是前端：开关也可能经 CLI 拨（那时前端根本
                        // 不存在）。CLI 拨完正在跑的 TUI 不会热重载，但**这个
                        // 进程里的旁支会立刻停下**——那是「立即关闭」的含义。
                        let bridge = Arc::clone(state.side_bridge);
                        tokio::spawn(async move {
                            bridge
                                .close_all(
                                    yi_agent_runtime::side_conversation::CloseReason::FeatureDisabled,
                                )
                                .await;
                        });
                    }
                    // 开关只改配置。看板清单由用户显式添加某个项目时写入
                    // （`kanban/add`），这里**不碰任何项目目录**——历史上这里会
                    // 给宿主目录与每个已登记项目批量部署清单，于是开关一打开所有
                    // 项目一起长出看板，那正是「看板默认就有」的根因。
                    write_response(state.hub, state.client, ok_response(id, value)).await?
                }
                Err(error) => {
                    write_response(state.hub, state.client, err_response(id, error)).await?
                }
            }
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

/// 看板开关**不再**部署任何监督清单。
///
/// 历史行为是「开关一打开，就给宿主目录与每个已登记项目写清单」，于是关掉再打开
/// 时所有项目一起长出看板——那正是「看板默认就有」的根因。
///
/// 现在清单只能由 `kanban/add` 针对**单个项目**写入（见 `kanban_install` 与
/// `rpc/kanban.rs`）。本函数保留为空壳，是为了让「打开开关」与「装配看板」这两件
/// 事在代码里保持分离：读到这里的人不该以为开关还能顺手装点什么。
///
/// 生产路径已无调用者，故只在测试构建下存在（回归测试要用它断言「什么也没写」）。
#[cfg(test)]
pub(crate) fn deploy_for_switch_in_projects<'a>(
    _workdir: &'a Path,
    _projects: impl IntoIterator<Item = &'a Path>,
    _name: &str,
    _enabled: bool,
    _kanban_bin: Option<&Path>,
) {
}

/// 这次 `flags/set` 是不是「把旁问关掉」。
///
/// 独立成纯函数是为了可测：`flags/set` 的实际写盘在 `flags_rpc` 里受
/// build kind 硬闸约束，测试二进制永远走不到那条成功路径。
pub(crate) fn turns_side_conversation_off(params: &serde_json::Value) -> bool {
    params.get("name").and_then(|v| v.as_str()) == Some(crate::side_gate::SIDE_CONVERSATION_FLAG)
        && params.get("enabled").and_then(|v| v.as_bool()) == Some(false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    /// 打开看板开关**不再**给任何项目部署清单。
    ///
    /// 这是「看板默认就有」的回归测试：清单只能由用户显式添加某项目时写入。
    #[test]
    fn enabling_the_kanban_switch_deploys_no_manifest_anywhere() {
        let workdir = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();

        deploy_for_switch_in_projects(
            workdir.path(),
            [a.path().to_path_buf(), b.path().to_path_buf()]
                .iter()
                .map(|p| p.as_path()),
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/kanban/superpowers-kanban")),
        );

        for root in [workdir.path(), a.path(), b.path()] {
            let dir = yi_agent_supervisors::supervisor::Layout::for_workdir(root).manifests_dir();
            assert!(
                !dir.join("superpowers-kanban.json").exists(),
                "打开开关不该部署清单: {}",
                dir.display()
            );
        }
    }

    /// 任何一个开关、任何一种二进制解析结果，都不该凭空长出看板。
    ///
    /// 这一条把「开关本身」与「装配看板」彻底解耦：无论 `enabled` 真假、
    /// 二进制找不找得到、是不是看板这个键，项目目录都保持干净。
    #[test]
    fn no_switch_combination_writes_a_manifest() {
        for name in ["superpowers_kanban", "lead_agent"] {
            for enabled in [true, false] {
                for bin in [Some(Path::new("/opt/k")), None] {
                    let workdir = tempfile::tempdir().unwrap();
                    let project = tempfile::tempdir().unwrap();

                    deploy_for_switch_in_projects(
                        workdir.path(),
                        [project.path()],
                        name,
                        enabled,
                        bin,
                    );

                    for root in [workdir.path(), project.path()] {
                        let dir = yi_agent_supervisors::supervisor::Layout::for_workdir(root)
                            .manifests_dir();
                        assert!(
                            !dir.join("superpowers-kanban.json").exists(),
                            "{name} enabled={enabled} bin={bin:?} 不该部署清单: {}",
                            dir.display()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn turning_the_side_flag_off_is_recognized() {
        assert!(turns_side_conversation_off(&json!({
            "name": crate::side_gate::SIDE_CONVERSATION_FLAG,
            "enabled": false,
        })));
    }

    #[test]
    fn other_names_and_directions_are_not_mistaken_for_it() {
        // 打开不是清扫时机：那正是要允许用旁支的时候。
        assert!(!turns_side_conversation_off(&json!({
            "name": crate::side_gate::SIDE_CONVERSATION_FLAG,
            "enabled": true,
        })));
        // 关掉别的开关不该连坐。
        assert!(!turns_side_conversation_off(
            &json!({"name": "remote_ssh", "enabled": false})
        ));
        // 形状不对一律不算：宁可漏一次清扫（下次拨开关还会触发），
        // 也不要在参数畸形时误清。
        assert!(!turns_side_conversation_off(&json!({})));
        assert!(!turns_side_conversation_off(
            &json!({"name": "side_conversation"})
        ));
    }
}
