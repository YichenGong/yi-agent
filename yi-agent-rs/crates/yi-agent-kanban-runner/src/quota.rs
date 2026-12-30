//! 整机共享配额域（重导出自 `yi_agent_store::activity`）。
//!
//! 活动表由宿主进程发布、由看板读取；实现下沉至 `yi-agent-store` 以保证读写双方
//! 共用同一套落盘路径、`flock` 探活与 owner 文件名投影。

pub use yi_agent_store::activity::*;
