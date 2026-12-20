//! Superpowers 看板的 IPC 线格式客户端。
//!
//! 协议结构手写，传输层复用 `yi-agent-store` 的 [`LocalListener`] /
//! [`LocalStream`]：Unix 上是 Unix domain socket，Windows 上是 Named Pipe。
//! 协议版本在信封里校验，不匹配即报错，不做兼容猜测。

pub mod client;
/// 宿主业务 daemon 的 socket 地址解析（与本 crate 的查询通道规则分开）。
pub mod daemon_socket;
pub mod server;
pub mod socket;
/// Status 探活的有界 IO（crate 私有）。
#[cfg(unix)]
mod status_io;
#[cfg(windows)]
#[path = "status_io_windows.rs"]
mod status_io;

pub use yi_agent_store::ipc::transport::{LocalListener, LocalStream};
pub mod wire;
