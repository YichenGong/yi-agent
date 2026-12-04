//! 项目级常驻清单判定与闲置回收判据。
//!
//! 「后台值守（开机自启）」的安装/卸载已随该功能移除；历史 LaunchAgent 的清理
//! 在 `yi-agent-supervisors::watchman`，启动期由
//! `crate::server::cleanup_legacy_watchman_on_startup` 触发。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 4）。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::IdleFacts;

/// 纯决策：现在能不能回收这个项目的 runtime。
pub(crate) fn should_evict(facts: &IdleFacts, now: Instant, ttl: Duration) -> bool {
    if facts.has_running_turn || facts.has_plugin_manifest || facts.is_resident {
        return false;
    }
    now.duration_since(facts.last_active) >= ttl
}
/// 项目里是否有需要常驻的清单（supervisors 的 manifest 目录，与插件平台无关）。
///
/// 只看「目录里有没有 .json」，不解析内容：损坏的清单仍然意味着有人往这个项目
/// 装了受管进程，回收 daemon 一样会打断它。宁可多留一个项目，也不误停。
pub(crate) fn project_has_plugin_manifest(project: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(yi_agent_supervisors::refresh::manifests_dir(project))
    else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "json")
    })
}
/// 注入版：把 `YI_AGENT_HOME` 归一化成实例状态根。
pub(crate) fn skills_home_from(
    override_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(dir) = override_home.filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        return if dir.file_name() == Some(std::ffi::OsStr::new(".yi-agent")) {
            dir
        } else {
            dir.join(".yi-agent")
        };
    }
    home.map(|h| PathBuf::from(h).join(".yi-agent"))
        .unwrap_or_default()
}
pub(crate) fn agent_trace_row(
    row: yi_agent_store::ipc::IpcTraceRow,
) -> crate::protocol::AgentTraceRow {
    crate::protocol::AgentTraceRow {
        event_id: row.event_id,
        task_id: row.task_id,
        kind: row.kind,
        payload_json: row.payload_json,
    }
}
