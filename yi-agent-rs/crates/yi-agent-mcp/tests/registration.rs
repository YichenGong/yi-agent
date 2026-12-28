//! Registration entry point: config load, cache probe, tool registration.

use yi_agent_core::ToolRegistry;

#[test]
fn no_config_registers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = ToolRegistry::new();
    let mgr = yi_agent_mcp::register_mcp_tools(&mut reg, dir.path()).unwrap();
    assert!(mgr.is_none());
    assert!(reg.is_empty());
}

/// 配置里有探测必失败的 server：注册仍然成功、不 panic，且不注册任何工具。
/// 同时覆盖 `run_blocking` 的两个分支：不在 tokio 运行时内（headless/TUI 启动路径）
/// 与已在 tokio 运行时内（app-server 路径）。
#[test]
fn bad_command_still_succeeds_without_tools_outside_and_inside_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join(".yi-agent");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("mcp.json"),
        r#"{"mcpServers":{"broken":{"command":"/nonexistent/definitely-not-here"}}}"#,
    )
    .unwrap();

    // Outside any tokio runtime: run_blocking builds a runtime on this thread.
    let mut reg = ToolRegistry::new();
    let mgr = yi_agent_mcp::register_mcp_tools(&mut reg, dir.path()).unwrap();
    assert!(
        mgr.is_some(),
        "manager exists even if the server fails to probe"
    );
    assert!(
        reg.is_empty(),
        "a failed probe must not register tools or panic"
    );

    // Inside a tokio runtime: run_blocking must not nest block_on on the ambient runtime.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (mgr, reg) = rt.block_on(async {
        let mut reg = ToolRegistry::new();
        let mgr = yi_agent_mcp::register_mcp_tools(&mut reg, dir.path()).unwrap();
        (mgr, reg)
    });
    assert!(
        mgr.is_some(),
        "manager exists even if the server fails to probe"
    );
    assert!(
        reg.is_empty(),
        "a failed probe must not register tools or panic"
    );
}
