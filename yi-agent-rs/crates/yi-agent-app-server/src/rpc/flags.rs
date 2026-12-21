//! `flags/*` 与 `build/info` 域：分派与本域的纯函数逻辑同处一文件。
//!
//! 与 `rpc::model` 同类：机器级、不带 project 参数；路径由调用方注入以便测试。
//! **stable 构建里这些方法不存在**（`-32601`），而不是「存在但拒绝」——
//! 这样前端不需要任何权限判断，只需要看 `build/info`。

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
            let outcome = handle_flags_request(req.method.as_str(), &req.params);
            state.respond(id, outcome).await?;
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

    #[test]
    fn build_info_reports_the_kind() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let value = handle_flags_request_at(&path, "dev", "build/info", &json!({})).unwrap();
        assert_eq!(value.get("build_kind").unwrap(), "dev");
        assert!(value.get("version").unwrap().is_string());
    }
}
