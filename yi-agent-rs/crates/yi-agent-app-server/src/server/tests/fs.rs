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
