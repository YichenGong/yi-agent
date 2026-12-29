//! yi-agent GUI app-server:JSON-RPC 2.0 over stdio。

/// App-Server 重启自动续跑的实时运行态账本（`active-sessions.json`）。
pub mod active_session_ledger;
pub mod attachments;
/// 重启自动续跑运行中会话（`auto_resume_on_restart`）的实时开关判定。
pub mod auto_resume_gate;
pub mod broadcast;
pub mod ces_demo_gate;
pub mod device_store;
pub mod group_store;
pub mod image_upload;
pub mod inline_links;
// 「这个项目装过看板」的权威事实：`added.json` 存在即已添加。
pub(crate) mod kanban_install;
/// 看板装配/卸载契约的公开出口：桌面端与 TUI 共用同一份实现，不得各写一遍。
///
/// 底层模块 `kanban_install` 与 `rpc` 仍是 crate 私有，本模块把其中经过测试的
/// 那几个函数重新导出为公开路径。这样「怎么装配看板」只有一个实现，TUI 与
/// 桌面端不可能漂移。
pub mod kanban_ops {
    pub use crate::kanban_install::is_added;
    pub use crate::rpc::kanban::{RemovalPlan, install_project, plan_removal, uninstall_project};
}
// 看板功能开关门禁（生产读 flags.json，测试可注入闭合句柄）。
pub mod kanban_gate;
// 项目看板按需自愈的去重与指数退避登记表。
/// 插件 worktree 的识别（`driver_worktree`）：看板卡片 worktree 不是项目。
pub(crate) mod driver_worktree;
pub(crate) mod kanban_wake;
/// 同局域网直连：局域网监听端口绑定 + 本机私网 IPv4 发现。
pub(crate) mod lan_direct;
pub mod lead;
pub mod lead_gate;
pub(crate) mod lead_index;
pub mod lead_memory;
pub(crate) mod legacy_compat;
pub mod live_sessions;
pub mod pair_uri;
pub mod pairing;
/// 普通会话跨项目互聊（`session_messaging`）的实时开关判定。与 `lead_gate` 同形：每请求现读的闭包。
pub mod peer_gate;
/// 普通会话跨项目互聊（`session_messaging`）的信箱、防循环熔断与模型工具。
pub mod peer_messaging;
/// 主会话持久模式（`persistent_mode`）的实时开关判定。与 `peer_gate` 同形：每请求现读的闭包。
pub mod persistent_gate;
/// 插件被自己的 flag 关掉的判定。与 `lead_gate` 同一手法：构造点算一次。
pub(crate) mod power_busy;
pub(crate) mod power_guard;
/// 实时预览台（`live_preview`）的开关判定。与 `lead_gate` 同形：每请求现读的闭包。
pub mod preview_gate;
/// 会话级增量文件快照：实时预览台的倒带回放与 LIVE 恢复。
pub(crate) mod preview_snapshot;
/// 从托管后台进程输出中提取本机开发服务器 URL（实时预览台用）。
pub(crate) mod preview_urls;
pub mod protocol;
pub mod quotes;
pub(crate) mod rpc;
/// 桌面壳经本地 stdio `initialize` 传入的窄授权。
pub mod server;
pub mod session;
pub(crate) mod session_driver;
pub mod session_sandbox;
pub mod settings_store;
pub(crate) mod streaming_tool;

pub mod side_conversation;
pub mod side_gate;
/// 跨传输复用的测试夹具（`ws.rs` 的 E2E 与 `mod tests` 共用）。
///
/// 放在 `mod tests` 之外，因为 `#[cfg(test)]` 的 `mod tests` 对其它文件不可见；
/// 这里同样只在 test 构建下存在，避免生产构建出现 dead_code。
#[cfg(test)]
pub(crate) mod test_support;
pub mod theme_tool;
/// IM 式会话存储（`<threads_dir>/threads.db`）：展示消息表与 LLM 上下文快照分离。
pub(crate) mod thread_db;
pub mod thread_store;
pub mod translate;
pub mod transport;
pub mod workspace_index;
pub(crate) mod worktree_reclaim;
pub mod ws;

/// 单项目无头宿主(`yi-agent kanban-host`)的入口与契约:桌面端离线时由它在
/// 项目级跑同一套驱动引擎。
pub use server::{SingleProjectDriverConfig, SingleProjectExitReason, serve_single_project_driver};
pub use server::{run, run_with_binding};
// Merged entry for `app-server --listen stdio:// --relay <url>`: the CLI crate
// calls it, so it must be publicly reachable (the underlying core is private).
pub use server::{serve_stdio_with_relay, serve_stdio_with_relay_and_binding};
