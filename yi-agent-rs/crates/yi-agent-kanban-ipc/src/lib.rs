//! Superpowers 看板的插件查询服务端与插件 socket 路径解析。
//!
//! 这里不再承载任何业务线格式：宿主 daemon 的探活与业务调用统一走
//! `yi-agent-store::ipc`（[`send_status_until`] 等）。本 crate 拥有
//! `plugin.query` 的插件查询服务端（[`server`]）、客户端（[`query_client`]）
//! 与插件通道的 socket 落点规则（[`socket`]），传输层复用 `yi-agent-store`
//! 的 [`LocalListener`] / [`LocalStream`]（Unix 上是 Unix domain socket，
//! Windows 上是 Named Pipe）。
//!
//! [`send_status_until`]: yi_agent_store::ipc::send_status_until

pub mod query_client;
pub mod server;
pub mod socket;

pub use yi_agent_store::ipc::transport::{LocalListener, LocalStream};
