//! app-server 重启自动续跑（`auto_resume_on_restart`）的实时开关判定。
//!
//! 形状与 [`crate::persistent_gate`] 一致：判定是闭包而非装配时算一次的 `bool`，
//! 生产从 `flags.json` + 构建类型实时解析，测试注入常量或 `Arc<AtomicBool>`。

use std::path::Path;
use std::sync::Arc;

/// 重启自动续跑总开关名称，与注册表同源。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = yi_agent_flags::registry::AUTO_RESUME_ON_RESTART_FLAG;

/// 实时判定重启自动续跑能力是否可用。
pub type AutoResumeGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 从 `flags.json` + 构建类型解析生效值（不读进程级环境变量）。
pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool {
    matches!(
        yi_agent_flags::store::status_at(flags_path, AUTO_RESUME_ON_RESTART_FLAG, build_kind, None),
        (true, _)
    )
}

/// 生产入口：每次调用从进程真实环境重读。
pub fn from_process_environment() -> AutoResumeGate {
    Arc::new(|| yi_agent_flags::is_enabled(AUTO_RESUME_ON_RESTART_FLAG))
}

/// 固定值闭包，供测试注入。
pub fn constant(enabled: bool) -> AutoResumeGate {
    Arc::new(move || enabled)
}

/// 判定入口：`None` 时 fail-closed 返回 `false`。
pub fn is_auto_resume_enabled(gate: Option<&AutoResumeGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn gate_closure_reflects_live_flips() {
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: AutoResumeGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_auto_resume_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_auto_resume_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_auto_resume_enabled(Some(&gate)));
    }

    #[test]
    fn missing_gate_fails_closed() {
        assert!(!is_auto_resume_enabled(None));
        assert!(is_auto_resume_enabled(Some(&constant(true))));
        assert!(!is_auto_resume_enabled(Some(&constant(false))));
    }

    #[test]
    fn the_flag_name_matches_the_registry() {
        assert_eq!(AUTO_RESUME_ON_RESTART_FLAG, "auto_resume_on_restart");
        assert!(yi_agent_flags::find(AUTO_RESUME_ON_RESTART_FLAG).is_some());
    }

    #[test]
    fn resolve_from_store_respects_build_kind_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        assert!(!resolve_from_store(&path, "dev"));
        // 真实 `flags.json` 格式是 `{"version":1,"flags":{"<name>":true}}`。
        std::fs::write(
            &path,
            r#"{"version":1,"flags":{"auto_resume_on_restart":true}}"#,
        )
        .unwrap();
        assert!(resolve_from_store(&path, "dev"));
        assert!(!resolve_from_store(&path, "stable"));
    }
}
