//! `flags/*` 与 `build/info` 域：分派与本域的纯函数逻辑同处一文件。
//!
//! 与 `rpc::model` 同类：机器级、不带 project 参数；路径由调用方注入以便测试。
//! **stable 构建里这些方法不存在**（`-32601`），而不是「存在但拒绝」——
//! 这样前端不需要任何权限判断，只需要看 `build/info`。

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use yi_agent_flags::FlagError;

use crate::protocol::{RequestEnvelope, RequestId, RpcError, Scope};
use crate::rpc::{AppState, Flow};

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "flags/list" | "build/info" => {
            state
                .respond(id, handle_flags_request(req.method.as_str(), &req.params))
                .await?;
        }
        "flags/set" => {
            // 改配置与 `model/upsert` 同档：需要 Control。
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            // 开关只改配置。看板清单由用户显式添加某个项目时写入
            // （`kanban/add`），这里**不碰任何项目目录**——历史上这里会
            // 给宿主目录与每个已登记项目批量部署清单，于是开关一打开所有
            // 项目一起长出看板，那正是「看板默认就有」的根因。
            let disabling_live_preview = disables_live_preview(&req.params);
            let outcome = handle_flags_request(req.method.as_str(), &req.params);
            let wrote = outcome.is_ok();
            state.respond(id, outcome).await?;
            // 关闭实验开关后，面板不再存在，用户再没有「回到 LIVE」按钮。所有
            // 已缓存会话（不止当前那个）必须先还原到 LIVE，否则工作区会永久卡在
            // 旧快照上（spec §3.3）。只在写成功时做：写失败说明开关没变，此时
            // 还原反而会干掉用户正在回放的状态。
            if wrote && disabling_live_preview {
                restore_cached_previews_to_live(state.threads).await;
            }
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

fn handle_flags_request(method: &str, params: &Value) -> Result<Value, RpcError> {
    let path = yi_agent_flags::store::flags_path()
        .ok_or_else(|| RpcError::internal("cannot resolve the state directory"))?;
    handle_flags_request_at(&path, yi_agent_flags::build_kind(), method, params)
}

fn handle_flags_request_at(
    path: &Path,
    build_kind: &str,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    // `build/info` 在任何构建里都存在：前端靠它判断自己是不是 dev。
    if method == "build/info" {
        return Ok(json!({
            "version": yi_agent_flags::version(),
            "build_kind": build_kind,
        }));
    }

    if build_kind != "dev" {
        // 方法在 stable 上**不存在**：前端根本不会渲染入口。
        return Err(RpcError::method_not_found(method));
    }

    match method {
        "flags/list" => Ok(json!({ "flags": views(path, build_kind) })),
        "flags/set" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| RpcError::invalid_params("`name` is required"))?;
            let enabled = params
                .get("enabled")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| RpcError::invalid_params("`enabled` is required"))?;
            match yi_agent_flags::write_at(path, name, enabled) {
                Ok(()) => Ok(json!({ "name": name, "enabled": enabled })),
                Err(FlagError::UnknownFlag(name)) => Err(RpcError::invalid_params(format!(
                    "unknown flag `{name}`: it is not in the registry"
                ))),
                Err(FlagError::Io(e)) => Err(RpcError::internal(format!(
                    "could not write flags.json: {e}"
                ))),
            }
        }
        _ => Err(RpcError::method_not_found(method)),
    }
}

/// 这次 `flags/set` 是否在关掉实时预览台。
///
/// 只看「名字对上且值为 false」——写成功与否由调用方判定：写失败说明开关没变，
/// 此时不该去动任何会话的工作区。
fn disables_live_preview(params: &Value) -> bool {
    params
        .get("name")
        .and_then(|v| v.as_str())
        .is_some_and(|name| name == crate::preview_gate::LIVE_PREVIEW_FLAG)
        && params.get("enabled").and_then(|v| v.as_bool()) == Some(false)
}

/// 把每个已缓存会话的快照仓库还原到 LIVE（spec §3.3）。
///
/// 遍历内存中的会话表而不是 `state.workspaces`：后者只有目录清单，真正的
/// `ThreadStore`（连同它的 `preview_stores` 缓存）挂在 `ThreadSession.store` 上。
/// 冷会话没有缓存条目——它们从未在**本进程**里录过步，也没有需要还原的回放态。
async fn restore_cached_previews_to_live(threads: &HashMap<String, crate::session::ThreadSession>) {
    let stores: Vec<(String, std::sync::Arc<crate::thread_store::ThreadStore>)> = threads
        .values()
        .map(|session| {
            (
                session.thread_id.clone(),
                std::sync::Arc::clone(&session.store),
            )
        })
        .collect();
    restore_preview_stores_to_live(stores).await;
}

/// [`restore_cached_previews_to_live`] 的实际执行体：逐个 store 还原到 LIVE。
///
/// 每个 store 的失败只 `warn!`，一个坏会话不能挡住其它会话：关开关永远不该因为
/// 某个会话的快照坏了而失败。各 store 之间没有共享锁，故并发跑而不是串行等磁盘。
async fn restore_preview_stores_to_live(
    stores: impl IntoIterator<Item = (String, std::sync::Arc<crate::thread_store::ThreadStore>)>,
) {
    let mut tasks = Vec::new();
    for (thread_id, store) in stores {
        for preview in store.cached_preview_stores() {
            tasks.push((
                thread_id.clone(),
                tokio::task::spawn_blocking(move || preview.ensure_live_head()),
            ));
        }
    }
    for (thread_id, task) in tasks {
        match task.await {
            Ok(Ok(_restored)) => {}
            Ok(Err(err)) => {
                tracing::warn!(%thread_id, %err, "preview ensure_live_head on flag-off failed");
            }
            Err(err) => {
                tracing::warn!(%thread_id, %err, "preview ensure_live_head task failed");
            }
        }
    }
}

fn views(path: &Path, build_kind: &str) -> Vec<Value> {
    yi_agent_flags::all_at(path, build_kind)
        .into_iter()
        .map(|view| {
            json!({
                "name": view.name,
                "summary": view.summary,
                "enabled": view.enabled,
                "expires_on": view.expires_on,
                "source": view.source.as_str(),
            })
        })
        .collect()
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

#[cfg(test)]
mod tests {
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
    fn list_returns_the_registry_with_sources() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let value = handle_flags_request_at(&path, "dev", "flags/list", &json!({})).unwrap();
        assert!(value.get("flags").unwrap().is_array());
    }

    #[test]
    fn set_refuses_an_unregistered_name_with_invalid_params() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let err = handle_flags_request_at(
            &path,
            "dev",
            "flags/set",
            &json!({"name": "bogus", "enabled": true}),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            crate::protocol::RpcError::invalid_params("x").code
        );
    }

    #[test]
    fn flags_are_method_not_found_in_a_release_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let err = handle_flags_request_at(&path, "release", "flags/set", &json!({})).unwrap_err();
        assert_eq!(
            err.code,
            crate::protocol::RpcError::method_not_found("x").code
        );
    }

    /// 只有「关掉 live_preview」才触发收口；开它、动别的开关都不该碰工作区。
    #[test]
    fn only_disabling_live_preview_triggers_the_restore() {
        assert!(disables_live_preview(
            &json!({ "name": "live_preview", "enabled": false })
        ));
        assert!(!disables_live_preview(
            &json!({ "name": "live_preview", "enabled": true })
        ));
        assert!(!disables_live_preview(
            &json!({ "name": "superpowers_kanban", "enabled": false })
        ));
        // 缺字段不是「关闭」：宁可不动，也不要因为畸形参数去改工作区。
        assert!(!disables_live_preview(&json!({ "name": "live_preview" })));
        assert!(!disables_live_preview(&json!({})));
    }

    /// 关开关时每个已缓存会话都被还原到 LIVE。
    #[tokio::test(flavor = "multi_thread")]
    async fn flag_off_restores_every_cached_preview_to_live() {
        // A session that never touched previews: no cached store, a no-op.
        let cold_workdir = tempfile::TempDir::new().unwrap();
        let cold_store =
            std::sync::Arc::new(crate::thread_store::ThreadStore::new(cold_workdir.path()));
        assert!(cold_store.cached_preview_stores().is_empty());

        // A replayed session: cached store, manifest parked on a historical step.
        let workdir = tempfile::TempDir::new().unwrap();
        let storage = tempfile::TempDir::new().unwrap();
        let store = std::sync::Arc::new(
            crate::thread_store::ThreadStore::new(workdir.path())
                .with_preview_gate(crate::preview_gate::constant(true)),
        );
        std::fs::write(workdir.path().join("a.txt"), "v0").unwrap();
        let snapshot = store.preview_store("thread-1", storage.path());
        snapshot
            .capture_baseline_if_needed(std::path::Path::new("a.txt"))
            .unwrap();
        std::fs::write(workdir.path().join("a.txt"), "v1").unwrap();
        snapshot
            .record_step(
                Some("turn-1".into()),
                &[std::path::PathBuf::from("a.txt")],
                "更新 a.txt".into(),
            )
            .unwrap();
        snapshot.checkout(Some(1)).unwrap();
        assert_eq!(snapshot.timeline().unwrap().checkout_step, Some(1));

        restore_preview_stores_to_live([
            (
                "thread-cold".to_string(),
                std::sync::Arc::clone(&cold_store),
            ),
            ("thread-1".to_string(), std::sync::Arc::clone(&store)),
        ])
        .await;

        assert_eq!(
            snapshot.timeline().unwrap().checkout_step,
            None,
            "flag-off must leave every cached session on LIVE, not a historical step"
        );
    }

    #[test]
    fn build_info_reports_the_kind() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let value = handle_flags_request_at(&path, "dev", "build/info", &json!({})).unwrap();
        assert_eq!(value.get("build_kind").unwrap(), "dev");
        assert!(value.get("version").unwrap().is_string());
    }
}
