//! 实时预览台（`live_preview`）的开关判定。
//!
//! 形状与 [`crate::lead_gate`] / [`crate::side_gate`] 一致：判定是**闭包**而不是
//! 装配时算一次的 `bool`。用户在「设置 → 实验功能」里拨开关后，RPC、工具录制钩子
//! 与 `turn/start` 的自动回正都必须按**当前**值生效；若在装配时算一次快照，
//! 「关掉开关」在已运行的宿主上会完全无效——那正是本功能要避免的状态。
//!
//! 与 `lead_gate` 的差别只在默认值来源：`live_preview` 是**实验开关**，生产入口
//! [`from_process_environment`] 读真实 `flags.json` + 构建类型硬闸
//! （`release` 恒关）。测试不走它——它们直接给 [`constant`]，避免依赖进程级
//! `YI_AGENT_HOME` 与恒为 `release` 的 build kind。

use std::sync::Arc;

/// 实时预览台开关的名字。与注册表同源：`the_flag_name_matches_the_registry` 钉住一致。
pub const LIVE_PREVIEW_FLAG: &str = "live_preview";

/// 每请求判定实时预览是否可用。
///
/// 是闭包而不是 `bool`：用户在运行中拨开关，装配时算一次的快照会让「关掉」在
/// 已运行的宿主上无效。失败关闭由 [`is_live_preview_enabled`] 的 `None` 兜底。
pub type PreviewGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：每次调用都从真实环境重读，供装配点使用。
///
/// 这里**刻意**读进程级环境：生产进程里那正是当前 `flags.json` 与 `build_kind`
/// 的权威来源，也是「运行中拨开关即时生效」的落点。测试不走它。
pub fn from_process_environment() -> PreviewGate {
    Arc::new(|| yi_agent_flags::is_enabled(LIVE_PREVIEW_FLAG))
}

/// 固定值闭包，供调用方（尤其是测试）注入一个不变的判定。
pub fn constant(enabled: bool) -> PreviewGate {
    Arc::new(move || enabled)
}

/// 判定入口。`None` = 装配方漏传，**失败关闭**。
///
/// 失败关闭是刻意的：默认打开一个未验证的实验功能，代价远大于默认关闭。
pub fn is_live_preview_enabled(gate: Option<&PreviewGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_closure_reflects_live_flips() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let flag_clone = std::sync::Arc::clone(&flag);
        let gate: PreviewGate = std::sync::Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_live_preview_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_live_preview_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_live_preview_enabled(Some(&gate)));
    }

    #[test]
    fn an_injected_value_wins() {
        assert!(is_live_preview_enabled(Some(&constant(true))));
        assert!(!is_live_preview_enabled(Some(&constant(false))));
    }

    #[test]
    fn a_missing_value_means_off() {
        // 生产路径永远显式给 `Some`；`None` 是「装配方漏传」的兜底，
        // 必须失败关闭，不能默认打开一个未验证的实验功能。
        assert!(!is_live_preview_enabled(None));
    }

    #[test]
    fn the_flag_name_matches_the_registry() {
        assert_eq!(LIVE_PREVIEW_FLAG, "live_preview");
        assert!(
            yi_agent_flags::find(LIVE_PREVIEW_FLAG).is_some(),
            "the gate and the registry must agree on the name"
        );
    }
}
