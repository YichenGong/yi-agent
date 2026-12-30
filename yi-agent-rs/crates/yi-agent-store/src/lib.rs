//! yi-agent-store: daemon & subagent runtime state store (`runtime.db`).
//!
//! 负责 daemon / subagent 运行时任务状态持久化（SQLite `runtime.db`，schema v21）、
//! `RuntimeCoordinator` 任务编排与本地 Unix socket IPC。
//!
//! 对话/线程历史持久化（`threads.db`、`<id>.meta.json`、`<id>.partial.json`、`<id>.lock`）
//! 属于正交业务域，位于 `yi-agent-app-server::thread_store`。

pub mod activity;
pub mod deadline;
pub mod flock;
pub mod ipc;
pub mod paths;
pub mod repository;
pub mod resident;
pub mod runtime;
pub mod schedule;
pub mod schema_compat;
pub mod scope;
pub mod terminal;
