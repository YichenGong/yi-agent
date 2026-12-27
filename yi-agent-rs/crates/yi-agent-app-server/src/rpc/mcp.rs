//! `mcp/*` 域：RPC 分派与设置页「MCP」面板的只读接缝同处一文件。
//!
//! 与 `skill/list` / `plugins/list` 同类：**按项目解析根目录**，缺省回落宿主
//! workdir。差别在于它读的是 `.yi-agent/mcp.json`（配置）与 `.yi-agent/mcp-cache.json`
//! （工具 schema），并把两者合成一份扁平视图。
//!
//! **纯只读**：不起 MCP 子进程、不发网络请求。工具清单来自磁盘缓存——首次调用
//! 某个 server 时才会被真正探测。缓存缺失或指纹不匹配时如实回 `tools: null`
//! （「尚未探测」），绝不假装清单是最新的。
//!
//! 权限档位：`mcp/list` 只需 `Observe`——只读盘、不碰凭据值、不落盘。iOS 设备默认
//! `Control`，故手机端可用；`mcp/set` 触及配置落盘，与 `flags/set` 同档需 `Control`。

use std::path::Path;

use serde_json::{Value, json};
use yi_agent_mcp::{McpConfig, ServerKind};

use crate::protocol::{RequestEnvelope, RequestId, RpcError, Scope};
use crate::rpc::{AppState, Flow};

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
            state
                .respond(
                    id,
                    handle_mcp_request(
                        state.theme_handle.workdir(),
                        req.method.as_str(),
                        &req.params,
                    ),
                )
                .await?;
        }
        // 改配置与 `flags/set` / `model/upsert` 同档:需要 Control。
        // 只读的 `mcp/list` 保持 `Observe`,手机上也能看。
        "mcp/set" => {
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            match handle_mcp_request(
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
                    state.ok(id, value).await?;
                }
                Err(error) => {
                    state.err(id, error).await?;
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

/// 生产入口：宿主 workdir。测试一律用 [`handle_mcp_request_at`]。
fn handle_mcp_request(
    host_workdir: &Path,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    handle_mcp_request_at(host_workdir, method, params)
}

/// 可测核心：作用域由调用方注入（与 `handle_skill_request_at` 同形），
/// 故测试不必改 `HOME` 之类的进程全局量。
fn handle_mcp_request_at(
    host_workdir: &Path,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    match method {
        "mcp/list" => list(host_workdir, params),
        "mcp/set" => set(host_workdir, params),
        _ => Err(RpcError::method_not_found(method)),
    }
}

fn list(host_workdir: &Path, params: &Value) -> Result<Value, RpcError> {
    // 项目作用域与技能面板共用一份实现：两者指的都是「项目目录下的
    // .yi-agent」，各抄一份会让「空白 project 怎么办」这类细节悄悄分叉。
    let project = crate::server::request_project_scope(host_workdir, params);
    let path = yi_agent_mcp::config_path(&project);

    let cfg = match McpConfig::load(&project) {
        Ok(Some(cfg)) => cfg,
        // 没配 MCP 是正常态，不是错误：面板据 `configured: false` 显示空态。
        Ok(None) => {
            return Ok(json!({
                "configured": false,
                "path": path.to_string_lossy(),
                "enabled": false,
                "servers": Vec::<Value>::new(),
            }));
        }
        Err(error) => {
            // 报错必须点名文件，用户才知道去改哪一个。
            return Err(RpcError::invalid_params(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };

    let mut servers: Vec<Value> = Vec::new();
    for (name, sc) in &cfg.mcp_servers {
        let kind = match sc.kind {
            ServerKind::Stdio => "stdio",
            ServerKind::Http => "http",
        };
        // 缓存命中 ⇒ Some(tools)；缺失/指纹不匹配 ⇒ None（尚未探测）。
        let cached = yi_agent_mcp::cached_tools_for(&project, name, sc);
        let (tools, tool_count, read_only_count) = match &cached {
            None => (Value::Null, 0usize, 0usize),
            Some(entries) => {
                let read_only = entries.iter().filter(|t| t.read_only).count();
                let rows: Vec<Value> = entries
                    .iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description.clone().unwrap_or_default(),
                            "read_only": t.read_only,
                        })
                    })
                    .collect();
                (Value::Array(rows), entries.len(), read_only)
            }
        };
        servers.push(json!({
            "name": name,
            "kind": kind,
            "enabled": sc.enabled,
            // stdio 的可执行文件与参数；http 下为 null/空。
            "command": sc.command,
            "args": sc.args,
            // http 的 endpoint；stdio 下为 null。
            "url": sc.url,
            // 只给键名：这些值常是 token，面板没必要把明文摊出来（见 spec 决策 #6）。
            "env_keys": sc.env.keys().collect::<Vec<_>>(),
            "header_keys": sc.headers.keys().collect::<Vec<_>>(),
            "tools": tools,
            "tool_count": tool_count,
            "read_only_count": read_only_count,
        }));
    }

    Ok(json!({
        "configured": true,
        "path": path.to_string_lossy(),
        "enabled": cfg.enabled,
        "servers": servers,
    }))
}

/// 打开/关闭全局开关或某个 server，落盘后返回新的完整视图。
///
/// `scope: "master"` 改顶层 `enabled`；`scope: "server"` 改指定 server 的
/// `enabled`，此时 `name` 必填。
///
/// 返回的是**写盘之后**重新读出来的视图：面板据它更新，避免乐观更新与真实
/// 状态分叉。写盘失败直接报错，不做「内存里改了、磁盘没改」的假成功。
fn set(host_workdir: &Path, params: &Value) -> Result<Value, RpcError> {
    let project = crate::server::request_project_scope(host_workdir, params);
    let enabled = params
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| RpcError::invalid_params("enabled must be a boolean"))?;
    let scope = params
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("scope must be \"master\" or \"server\""))?;

    let path = yi_agent_mcp::config_path(&project);
    let mut cfg = match McpConfig::load(&project) {
        Ok(Some(cfg)) => cfg,
        // 没有配置文件时改开关没有意义：凭空建一个空配置只会让用户困惑
        // （面板会从「未配置」变成「已配置但 0 个 server」）。
        Ok(None) => {
            return Err(RpcError::invalid_params(format!(
                "no MCP config at {}",
                path.display()
            )));
        }
        Err(error) => {
            return Err(RpcError::invalid_params(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };

    match scope {
        "master" => cfg.enabled = enabled,
        "server" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| {
                    RpcError::invalid_params("name is required when scope is \"server\"")
                })?;
            let entry = cfg
                .mcp_servers
                .get_mut(name)
                .ok_or_else(|| RpcError::invalid_params(format!("no MCP server named {name:?}")))?;
            entry.enabled = enabled;
        }
        other => {
            return Err(RpcError::invalid_params(format!(
                "unknown scope {other:?}; expected \"master\" or \"server\""
            )));
        }
    }

    cfg.save(&project).map_err(|error| {
        RpcError::invalid_params(format!("cannot write {}: {error}", path.display()))
    })?;

    // 回读而非复用内存里的 cfg：save 走的是临时文件 + rename，回读能顺带
    // 验证落盘内容可解析，也让面板拿到的一定是磁盘现状。
    list(host_workdir, params)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个项目目录并写入 mcp.json；返回项目根。
    fn project_with_config(raw: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join(".yi-agent");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("mcp.json"), raw).unwrap();
        dir
    }

    /// 读一个项目目录的 `mcp/list` 视图。
    fn list_view(project: &Path) -> Value {
        handle_mcp_request_at(project, "mcp/list", &json!({})).unwrap()
    }

    #[test]
    fn set_toggles_the_master_switch_and_persists_it() {
        let dir = project_with_config(r#"{"enabled":true,"mcpServers":{}}"#);
        let out = handle_mcp_request_at(
            dir.path(),
            "mcp/set",
            &json!({"scope": "master", "enabled": false}),
        )
        .unwrap();
        assert_eq!(out["enabled"], false, "response must reflect the new state");
        // 回读磁盘，确认真的写了，而不是只改了返回值。
        let on_disk = McpConfig::load(dir.path()).unwrap().unwrap();
        assert!(!on_disk.enabled, "flag must be persisted");
    }

    #[test]
    fn set_toggles_one_server_without_touching_others() {
        let dir = project_with_config(
            r#"{"enabled":true,"mcpServers":{"fs":{"command":"npx"},"ws":{"type":"http","url":"https://x/mcp"}}}"#,
        );
        let out = handle_mcp_request_at(
            dir.path(),
            "mcp/set",
            &json!({"scope": "server", "name": "fs", "enabled": false}),
        )
        .unwrap();

        let fs = out["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "fs")
            .unwrap();
        assert_eq!(fs["enabled"], false);
        let ws = out["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "ws")
            .unwrap();
        assert_eq!(ws["enabled"], true, "other servers must be untouched");

        let on_disk = McpConfig::load(dir.path()).unwrap().unwrap();
        assert!(!on_disk.mcp_servers["fs"].enabled);
        assert!(on_disk.mcp_servers["ws"].enabled);
        // 其他字段不能被开关操作弄丢（曾出现过只写 enabled 把 args 清空的写法）。
        assert_eq!(on_disk.mcp_servers["fs"].command.as_deref(), Some("npx"));
    }

    #[test]
    fn set_rejects_a_server_scope_without_a_name() {
        let dir = project_with_config(r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let err = handle_mcp_request_at(
            dir.path(),
            "mcp/set",
            &json!({"scope": "server", "enabled": false}),
        )
        .unwrap_err();
        assert!(err.message.contains("name"), "got {}", err.message);
    }

    #[test]
    fn set_rejects_an_unknown_server() {
        let dir = project_with_config(r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let err = handle_mcp_request_at(
            dir.path(),
            "mcp/set",
            &json!({"scope": "server", "name": "nope", "enabled": false}),
        )
        .unwrap_err();
        assert!(err.message.contains("nope"), "got {}", err.message);
    }

    #[test]
    fn set_refuses_when_there_is_no_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let err = handle_mcp_request_at(
            dir.path(),
            "mcp/set",
            &json!({"scope": "master", "enabled": true}),
        )
        .unwrap_err();
        assert!(err.message.contains("no MCP config"), "got {}", err.message);
        // 不能顺手创建文件。
        assert!(!dir.path().join(".yi-agent/mcp.json").exists());
    }

    #[test]
    fn set_rejects_a_bad_scope_and_a_non_boolean_enabled() {
        let dir = project_with_config(r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        assert!(
            handle_mcp_request_at(
                dir.path(),
                "mcp/set",
                &json!({"scope": "everything", "enabled": true})
            )
            .is_err()
        );
        assert!(handle_mcp_request_at(dir.path(), "mcp/set", &json!({"scope": "master"})).is_err());
    }

    #[test]
    fn reports_not_configured_when_the_file_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let out = list_view(dir.path());
        assert_eq!(out["configured"], false);
        assert_eq!(out["servers"].as_array().unwrap().len(), 0);
        // 路径照实回项目下的解析值，供「如何添加」文案用。
        assert!(
            out["path"]
                .as_str()
                .unwrap()
                .ends_with(".yi-agent/mcp.json")
        );
    }

    #[test]
    fn lists_a_stdio_server_with_command_and_args() {
        let dir = project_with_config(
            r#"{"enabled":true,"mcpServers":{"fs":{"command":"npx","args":["-y","pkg"]}}}"#,
        );
        let out = list_view(dir.path());
        assert_eq!(out["configured"], true);
        assert_eq!(out["enabled"], true);
        let s = &out["servers"][0];
        assert_eq!(s["name"], "fs");
        assert_eq!(s["kind"], "stdio");
        assert_eq!(s["enabled"], true);
        assert_eq!(s["command"], "npx");
        assert_eq!(s["args"], json!(["-y", "pkg"]));
        assert_eq!(s["url"], Value::Null);
        // 没有缓存 ⇒ 尚未探测（null），而不是「没有工具」（[]）。
        assert_eq!(s["tools"], Value::Null);
        assert_eq!(s["tool_count"], 0);
    }

    #[test]
    fn lists_an_http_server_with_url() {
        let dir =
            project_with_config(r#"{"mcpServers":{"ws":{"type":"http","url":"https://x/mcp"}}}"#);
        let out = list_view(dir.path());
        let s = &out["servers"][0];
        assert_eq!(s["kind"], "http");
        assert_eq!(s["url"], "https://x/mcp");
        assert_eq!(s["command"], Value::Null);
    }

    #[test]
    fn reports_only_key_names_never_values() {
        let dir = project_with_config(
            r#"{"mcpServers":{"fs":{"command":"npx","env":{"TOKEN":"secret-token"}},"ws":{"type":"http","url":"https://x/mcp","headers":{"Authorization":"Bearer secret-token"}}}}"#,
        );
        let out = list_view(dir.path());
        // `mcpServers` 是 BTreeMap ⇒ 顺序按名字：fs 在前，ws 在后。
        let by_name = |n: &str| {
            out["servers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == n)
                .unwrap()
                .clone()
        };
        assert_eq!(by_name("fs")["env_keys"], json!(["TOKEN"]));
        assert_eq!(by_name("ws")["header_keys"], json!(["Authorization"]));
        let text = out.to_string();
        assert!(
            !text.contains("secret-token"),
            "env/header values must never leave the server: {text}"
        );
    }

    #[test]
    fn reports_per_server_disabled_state() {
        let dir = project_with_config(
            r#"{"enabled":false,"mcpServers":{"fs":{"command":"npx","enabled":false}}}"#,
        );
        let out = list_view(dir.path());
        assert_eq!(out["enabled"], false);
        assert_eq!(out["servers"][0]["enabled"], false);
    }

    #[test]
    fn surfaces_cached_tools_and_counts() {
        let dir = project_with_config(r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        // 直接用 crate 的缓存写入 API 造命中缓存（指纹由同一份实现算）。
        let sc = yi_agent_mcp::ServerConfig {
            kind: yi_agent_mcp::ServerKind::Stdio,
            command: Some("npx".into()),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            cwd: None,
            url: None,
            headers: std::collections::BTreeMap::new(),
            enabled: true,
        };
        let mut cache = yi_agent_mcp::test_support::cache_with(dir.path());
        cache.put(
            "fs",
            &sc,
            vec![
                yi_agent_mcp::test_support::cached_tool("read_file", true),
                yi_agent_mcp::test_support::cached_tool("write_file", false),
            ],
            yi_agent_mcp::now_unix(),
        );
        cache.save(dir.path()).unwrap();

        let out = list_view(dir.path());
        let s = &out["servers"][0];
        assert_eq!(s["tool_count"], 2);
        assert_eq!(s["read_only_count"], 1);
        assert_eq!(s["tools"][0]["name"], "read_file");
        assert_eq!(s["tools"][0]["read_only"], true);
        // schema 不下发。
        assert!(s["tools"][0].get("input_schema").is_none());
    }

    #[test]
    fn stale_cache_fingerprint_reports_unprobed_instead_of_stale_tools() {
        let dir = project_with_config(r#"{"mcpServers":{"fs":{"command":"npx"}}}"#);
        let other = yi_agent_mcp::ServerConfig {
            kind: yi_agent_mcp::ServerKind::Stdio,
            command: Some("uvx".into()), // 与文件里的 command 不同 ⇒ 指纹不匹配
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            cwd: None,
            url: None,
            headers: std::collections::BTreeMap::new(),
            enabled: true,
        };
        let mut cache = yi_agent_mcp::test_support::cache_with(dir.path());
        cache.put(
            "fs",
            &other,
            vec![yi_agent_mcp::test_support::cached_tool("x", true)],
            yi_agent_mcp::now_unix(),
        );
        cache.save(dir.path()).unwrap();

        let out = list_view(dir.path());
        assert_eq!(
            out["servers"][0]["tools"],
            Value::Null,
            "a stale cache must show as unprobed, never as a fresh tool list"
        );
    }

    #[test]
    fn invalid_json_reports_an_error_naming_the_file() {
        let dir = project_with_config("{ not json");
        let err = handle_mcp_request_at(dir.path(), "mcp/list", &json!({})).unwrap_err();
        assert_eq!(err.code, -32602);
        assert!(
            err.message.contains("mcp.json"),
            "the error must name the file to fix: {}",
            err.message
        );
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let err = handle_mcp_request_at(dir.path(), "mcp/bogus", &json!({})).unwrap_err();
        assert_eq!(err.code, -32601);
    }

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
            .find("state.ok(id, value).await?")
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
