//! `fs/listDir` 的端到端门禁与形状。

use super::*;

/// `fs/listDir` 能把整台机器的目录树枚举给调用方，比 `workspace/*` 这类
/// 「只看已登记项目」的只读方法暴露面大得多。真机上的调用方永远是 stdio 桌面
/// （`Admin`），所以把它提到 `Admin` 不挡正常使用，却挡住配对设备（默认
/// `Control`，手机/局域网/中继）按任意路径扫本机文件系统。
///
/// 门禁在参数解析之前：这条用例连 `path` 都不传，拒绝理由必须是权限而不是
/// 「参数不对」。
#[tokio::test(flavor = "multi_thread")]
async fn a_control_client_may_not_enumerate_the_filesystem() {
    let mut h = Harness::with_scope(Scope::Control).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":7,"method":"fs/listDir","params":{}}"#)
        .await;
    let v = read_response(&mut h, 7).await;
    assert_eq!(
        v["error"]["code"], -32014,
        "Control 客户端不得枚举文件系统: {v}"
    );
    assert!(v.get("result").is_none(), "被拒的调用不能带回目录内容: {v}");
    h.shutdown().await;
}

/// 反例：`Admin`（stdio 桌面）必须能真的拿到目录内容，否则远端目录选择器全废。
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_client_gets_a_directory_listing() {
    let mut h = Harness::with_scope(Scope::Admin).await;
    initialize(&mut h).await;
    h.send(r#"{"jsonrpc":"2.0","id":8,"method":"fs/listDir","params":{}}"#)
        .await;
    let v = read_response(&mut h, 8).await;
    assert!(v.get("error").is_none(), "Admin 必须能列目录: {v}");
    let result = &v["result"];
    assert!(
        result["path"].is_string(),
        "响应必须带回解析后的绝对路径: {v}"
    );
    assert!(
        result["entries"].is_array(),
        "响应必须带回 entries 数组: {v}"
    );
    h.shutdown().await;
}

/// `thread/fs/importExternal` 能把任意外部路径复制进工作区，暴露面与 `fs/listDir`
/// 同类：只对 `Admin`（stdio 桌面）开放，挡住配对设备（默认 `Control`）与只读
/// `Observe`。
///
/// 门禁在参数解析之前：这条用例连 `threadId` 都不传，拒绝理由必须是权限
/// （-32014）而不是「参数不对」（-32602）。
#[tokio::test(flavor = "multi_thread")]
async fn observe_and_control_clients_may_not_import_external_paths() {
    for scope in [Scope::Observe, Scope::Control] {
        let mut h = Harness::with_scope(scope).await;
        initialize(&mut h).await;
        h.send(r#"{"jsonrpc":"2.0","id":9,"method":"thread/fs/importExternal","params":{}}"#)
            .await;
        let v = read_response(&mut h, 9).await;
        assert_eq!(
            v["error"]["code"], -32014,
            "{scope:?} 客户端不得调用 thread/fs/importExternal: {v}"
        );
        assert!(v.get("result").is_none(), "被拒的调用不能带回导入结果: {v}");
        h.shutdown().await;
    }
}

/// 反例：`Admin`（stdio 桌面）必须能把外部文件真的复制进线程 cwd。
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_client_can_import_external_files() {
    let ws = tempfile::TempDir::new().unwrap();
    let ext = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(ws.path().join("inbox")).unwrap();
    std::fs::write(ext.path().join("note.txt"), "external").unwrap();

    let mut cfg = test_config();
    cfg.workdir = ws.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let src = ext.path().join("note.txt").to_string_lossy().into_owned();
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "thread/fs/importExternal",
            "params": {
                "threadId": tid,
                "sourcePaths": [src],
                "targetDir": "inbox",
            }
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 10).await;
    assert!(v.get("error").is_none(), "Admin 必须能导入外部文件: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({
            "importedPaths": ["inbox/note.txt"],
            "skippedPaths": [],
        })
    );
    assert_eq!(
        std::fs::read_to_string(ws.path().join("inbox/note.txt")).unwrap(),
        "external"
    );
    h.shutdown().await;
}

/// `thread/fs/delete` 端到端：删除文件与目录，响应字段为 camelCase
/// `{ deleted, path, isDir }`，磁盘上确实消失。
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_client_can_delete_files_and_directories() {
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("old.txt"), "bye").unwrap();
    std::fs::create_dir_all(ws.path().join("src/sub")).unwrap();
    std::fs::write(ws.path().join("src/sub/a.ts"), "export {}").unwrap();

    let mut cfg = test_config();
    cfg.workdir = ws.path().to_path_buf();
    let mut h = Harness::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "thread/fs/delete",
            "params": { "threadId": tid, "path": "old.txt" }
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 11).await;
    assert!(v.get("error").is_none(), "删除文件必须成功: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "deleted": true, "path": "old.txt", "isDir": false })
    );
    assert!(!ws.path().join("old.txt").exists());

    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "thread/fs/delete",
            "params": { "threadId": tid, "path": "src" }
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 12).await;
    assert!(v.get("error").is_none(), "删除目录必须成功: {v}");
    assert_eq!(
        v["result"],
        serde_json::json!({ "deleted": true, "path": "src", "isDir": true })
    );
    assert!(!ws.path().join("src").exists());

    // 目标不存在时返回 invalid 错误（-32602），不是静默成功。
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "thread/fs/delete",
            "params": { "threadId": tid, "path": "missing.txt" }
        })
        .to_string(),
    )
    .await;
    let v = read_response(&mut h, 13).await;
    assert_eq!(v["error"]["code"], -32602, "缺失目标必须被拒: {v}");
    h.shutdown().await;
}
