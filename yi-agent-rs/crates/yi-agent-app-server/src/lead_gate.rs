//! 组长功能的开关判定。
//!
//! 组长是一整套跨层能力（工具、1 个 RPC、惰性建会话）。它们必须由**同一个**判定
//! 控制——散落各处各写一遍 `is_enabled("lead_agent")` 时，抄错一个字符串就是静默
//! 失效，而且没有任何测试会失败。
//!
//! 形状与 [`crate::side_gate`] 一致：判定是**闭包**而不是装配时算一次的 `bool`。
//! 用户在设置页拨开关时，装配快照会让「关掉」在已运行的宿主上完全无效；闭包在
//! 每个消费点现读，于是 RPC、列表下发、新会话与 `thread/resume` 都按当前值生效。
//!
//! 生产入口 [`from_process_environment`] 每次调用重读真实环境（`flags.json` +
//! 构建类型硬闸）。测试不走它——它们直接给 [`constant`] 或注入
//! `Arc<AtomicBool>`，在并行测试里不必碰进程级 `YI_AGENT_HOME`。

use std::path::Path;
use std::sync::Arc;

/// 组长总开关的名字。与注册表同源：`the_flag_name_matches_the_registry` 钉住一致。
pub const LEAD_AGENT_FLAG: &str = "lead_agent";

/// 每请求判定组长能力是否可用。
///
/// 是闭包而不是 `bool`：用户的开关值可能在运行中改变，装配时算一次的快照会让
/// 「关掉开关」在已运行的宿主上完全无效——那正是本功能要消除的状态。
pub type LeadGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 从 `flags.json` + 构建类型解析生效值。**不读环境变量**：那是进程级的，会让
/// 并行测试互相污染。
///
/// 不叫 `is_enabled` 是为了避免与 `yi_agent_flags::is_enabled` 混淆：后者读进程
/// 级 `YI_AGENT_HOME`，本函数只读调用方给的路径。
pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool {
    // 复用库的取值链（默认 → 文件 → 构建类型硬闸），但不走它的环境变量层。
    matches!(
        yi_agent_flags::store::status_at(flags_path, LEAD_AGENT_FLAG, build_kind, None),
        (true, _)
    )
}

/// 生产入口：每次调用都从真实环境重读，供 `RuntimeAttachments` 的构造点使用。
///
/// 这里**刻意**读进程级环境（与 [`resolve_from_store`] 相反）：生产进程里那正是
/// 当前 `flags.json` 与 `build_kind` 的权威来源，也是「运行中拨开关即时生效」
/// 的落点。测试不走它——它们直接给 [`constant`] 或注入自己的闭包。
pub fn from_process_environment() -> LeadGate {
    Arc::new(|| yi_agent_flags::is_enabled(LEAD_AGENT_FLAG))
}

/// 固定值闭包，供调用方（尤其是测试）注入一个不变的判定。
pub fn constant(enabled: bool) -> LeadGate {
    Arc::new(move || enabled)
}

/// 判定入口。`None` = 装配方漏传，**失败关闭**。
///
/// 失败关闭是刻意的：默认打开一个未验证的功能，代价远大于默认关闭。
pub fn is_lead_agent_enabled(gate: Option<&LeadGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_closure_reflects_live_flips() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: LeadGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_lead_agent_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_lead_agent_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_lead_agent_enabled(Some(&gate)));
    }

    #[test]
    fn an_injected_value_wins() {
        assert!(is_lead_agent_enabled(Some(&constant(true))));
        assert!(!is_lead_agent_enabled(Some(&constant(false))));
    }

    #[test]
    fn a_missing_value_means_off() {
        // 生产路径永远显式给 `Some`；`None` 是「装配方漏传」的兜底，
        // 必须失败关闭，不能默认打开一个未验证的功能。
        assert!(!is_lead_agent_enabled(None));
    }

    #[test]
    fn the_flag_name_matches_the_registry() {
        assert_eq!(LEAD_AGENT_FLAG, "lead_agent");
        assert!(
            yi_agent_flags::find(LEAD_AGENT_FLAG).is_some(),
            "the gate and the registry must agree on the name"
        );
    }

    #[test]
    fn a_stable_build_always_reports_off() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(&path, r#"{"version":1,"flags":{"lead_agent":true}}"#).unwrap();
        assert!(
            !resolve_from_store(&path, "release"),
            "a stable build must ignore the file entirely"
        );
        assert!(
            resolve_from_store(&path, "dev"),
            "a dev build honors an explicit on"
        );
    }

    #[test]
    fn a_dev_build_without_the_file_reports_off() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        assert!(!resolve_from_store(&path, "dev"));
    }
}
