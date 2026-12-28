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

/// 配置里有探测必失败的 server：注册仍然成功、不 panic（包含在已有 tokio
/// 运行时内调用的情形），且不注册任何工具。
#[tokio::test]
async fn bad_command_still_succeeds_without_tools_inside_a_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join(".yi-agent");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("mcp.json"),
        r#"{"mcpServers":{"broken":{"command":"/nonexistent/definitely-not-here"}}}"#,
    )
    .unwrap();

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
}
