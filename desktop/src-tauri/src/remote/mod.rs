//! 远程 SSH 执行：配置、命令行拼装、安装。
//!
//! 模型是「按服务器」而不是「按项目」：`remote.json` 只描述主机，项目目录由
//! 用户在远端自己挑。依据 `docs/superpowers/specs/2026-12-02-remote-ssh-server-model-design.md`。

pub mod arch;
pub mod argv;
pub mod cache;
pub mod config;
pub mod dev_build;
pub mod fetch;
pub mod install;
pub mod probe;
pub mod profile;
pub mod rpc;
pub mod transfer;

pub use install::{is_host_key_error, run_remote, trust_host_key};
