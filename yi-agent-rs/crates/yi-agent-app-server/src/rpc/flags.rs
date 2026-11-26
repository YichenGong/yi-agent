//! `flags/*` 与 `build/*` 域的 RPC 处理函数。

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
                        let registry = Arc::clone(state.side_registry);
                        tokio::spawn(async move {
                            registry.close_all().await;
                        });
                    }
                    // 开关打开 = 允许看板干活。进程由 supervisor 按清单拉起，
                    // 所以先把清单放到它读的位置。拿不到二进制也不报错
                    // （见 `deploy_for_switch`）。
                    let name = req
                        .params
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let enabled = req
                        .params
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let workdir = state.theme_handle.workdir().to_path_buf();
                    let bin = crate::kanban_rpc::resolve_kanban_binary();
                    // 已登记项目：清单必须落到**每个**项目里，宿主目录只是其中一个
                    // 候选（桌面 sidecar 的 workdir 是用户主目录，不是项目）。
                    let projects: Vec<std::path::PathBuf> = state
                        .workspaces
                        .list()
                        .into_iter()
                        .map(std::path::PathBuf::from)
                        .collect();
                    deploy_for_switch_in_projects(
                        &workdir,
                        projects.iter().map(|p| p.as_path()),
                        &name,
                        enabled,
                        bin.as_deref(),
                    );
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

/// 打开看板开关时把监督清单部署到项目里。
///
/// 只处理「打开」这一个方向：关掉时清单留着，由 `stop_when_disabled` 让
/// supervisor 停进程。删文件会让下次打开多一条排查路径，而它什么也没换来。
///
/// 找不到二进制时**静默跳过**，不把失败回给 `flags/set`：用户点一个开关不该
/// 收到「你的构建缺个文件」。清单缺席会在 `kanban/board` 里如实报 unavailable。
///
/// 只在测试里用：生产路径改为按「宿主目录 + 全部已登记项目」部署
/// （[`deploy_for_switch_in_projects`]）。
#[cfg(test)]
pub(crate) fn deploy_for_switch(
    workdir: &Path,
    name: &str,
    enabled: bool,
    kanban_bin: Option<&Path>,
) {
    deploy_for_switch_in_projects(workdir, std::iter::empty(), name, enabled, kanban_bin);
}

/// [`deploy_for_switch`]，外加**已登记项目**的清单部署。
///
/// # 为什么宿主目录不够
///
/// 清单只对「清单所在的那个项目」有效：supervisor 按项目扫
/// `<项目>/.yi-agent/supervisors/`，看板进程也按项目解析 state_dir。宿主进程
/// 自己的 workdir 是用户主目录（桌面 sidecar 就跑在那里），在它下面部署
/// 只是把清单写进了一个没人当项目看的地方——开关为真，项目里却什么都没有，
/// 界面于是永远 unavailable。
///
/// 所以打开开关时，除了宿主目录（保留给「宿主就是一个项目」的 CLI 用法），
/// 还要把清单落到每个已登记项目。项目列表由调用方注入：这一层不认识
/// workspace 索引，测试也不必伪造整张表。
///
/// 单个项目失败只记日志、继续下一个：一个目录不可写不该让其余项目的看板
/// 一起起不来，更不该把 `flags/set` 报成失败（开关本身已经写盘生效）。
pub(crate) fn deploy_for_switch_in_projects<'a>(
    workdir: &'a Path,
    projects: impl IntoIterator<Item = &'a Path>,
    name: &str,
    enabled: bool,
    kanban_bin: Option<&Path>,
) {
    if !enabled || name != "superpowers_kanban" {
        return;
    }
    let Some(bin) = kanban_bin else {
        return;
    };
    for root in std::iter::once(workdir).chain(projects) {
        if let Err(error) = crate::kanban_rpc::ensure_supervisor_manifest(root, bin) {
            tracing::warn!(%error, project = %root.display(), "cannot deploy the kanban supervisor manifest");
        }
    }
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
    /// 打开看板开关必须让清单落到项目里。清单是 supervisor 拉起进程的唯一依据，
    /// 少了它开关就只是个布尔值。
    #[test]
    fn enabling_the_kanban_switch_deploys_its_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(
            workdir.path(),
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/kanban/superpowers-kanban")),
        );
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(
            path.is_file(),
            "the manifest must exist after enabling: {}",
            path.display()
        );
    }

    /// 关掉开关不动清单：文件留着，进程由 `stop_when_disabled` 停掉。
    /// 删文件会让下一次打开多一条「为什么没起来」的排查路径。
    #[test]
    fn disabling_the_kanban_switch_leaves_the_manifest_alone() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(
            workdir.path(),
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/k")),
        );
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");

        deploy_for_switch(
            workdir.path(),
            "superpowers_kanban",
            false,
            Some(Path::new("/opt/k")),
        );

        assert!(path.is_file(), "disabling must not delete the manifest");
    }

    /// 已登记项目各自的清单都要部署。
    ///
    /// 这是「开关为真、项目里却什么都没有」的第二半根因：桌面 sidecar 的
    /// workdir 是用户主目录，只在它下面部署对项目毫无用处。supervisor 按
    /// **项目**扫 `<项目>/.yi-agent/supervisors/`，清单必须在项目里。
    #[test]
    fn enabling_the_kanban_switch_deploys_to_every_registered_project() {
        let workdir = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();

        deploy_for_switch_in_projects(
            workdir.path(),
            [a.path(), b.path()],
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/kanban/superpowers-kanban")),
        );

        for project in [a.path(), b.path()] {
            let path = yi_agent_supervisors::supervisor::Layout::for_workdir(project)
                .manifests_dir()
                .join("superpowers-kanban.json");
            assert!(
                path.is_file(),
                "every registered project needs its own manifest: {}",
                path.display()
            );
        }
    }

    /// 一个项目写不进去，不连坐其余项目，也不把开关报成失败。
    #[test]
    fn one_unwritable_project_does_not_stop_the_others() {
        let workdir = tempfile::tempdir().unwrap();
        let ok = tempfile::tempdir().unwrap();
        // 用一个「父级是普通文件」的假项目：创建子目录必然失败。
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let blocked_project = blocked.path().join("proj");

        deploy_for_switch_in_projects(
            workdir.path(),
            [blocked_project.as_path(), ok.path()],
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/kanban/superpowers-kanban")),
        );

        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(ok.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(
            path.is_file(),
            "a broken project must not stop the healthy one: {}",
            path.display()
        );
    }

    /// 别的开关不触发部署。
    #[test]
    fn another_switch_does_not_touch_the_kanban_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(
            workdir.path(),
            "lead_agent",
            true,
            Some(Path::new("/opt/k")),
        );
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(
            !path.exists(),
            "an unrelated switch must not deploy the board"
        );
    }

    /// 找不到二进制时静默跳过：开关仍然打开，只是进程起不来。
    /// 这里不能报错——用户打开一个开关不该收到「你的构建缺个文件」。
    #[test]
    fn a_missing_binary_does_not_fail_the_switch() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(workdir.path(), "superpowers_kanban", true, None);
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(
            !path.exists(),
            "with no binary there is nothing to point a manifest at"
        );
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
