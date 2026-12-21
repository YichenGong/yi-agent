//! 实时预览台（`live_preview`）的开关判定。
//!
//! 形状与 [`crate::lead_gate`] / [`crate::side_gate`] 一致：判定是**闭包**而不是
//! 装配时算一次的 `bool`。用户在「设置 → 特色功能」里拨开关（`preferences.json`
//! 的 `live_stage_enabled`）后，RPC、工具录制钩子与 `turn/start` 的自动回正都必须
//! 按**当前**值生效；若在装配时算一次快照，「关掉开关」在已运行的宿主上会完全
//! 无效——那正是本功能要避免的状态。
//!
//! 实时演播台已从实验开关毕业：不再是 `flags.json` 里的 `live_preview`（实验注册表
//! 中已无此项），而是启动时从 `preferences.json` 载入、经 `ui/settings/write`
//! 热切换的进程级 `AtomicBool` 闸门（[`set_live_preview_enabled`] /
//! [`is_process_live_preview_enabled`]）。生产入口 [`from_process_environment`] 读的
//! 就是它。测试不走它——它们直接给 [`constant`]，避免依赖进程级状态。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

static LIVE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级实时演播台运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_live_preview_enabled(enabled: bool) {
    LIVE_PREVIEW_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级实时演播台运行期闸门当前状态。
pub fn is_process_live_preview_enabled() -> bool {
    LIVE_PREVIEW_ENABLED.load(Ordering::Relaxed)
}

/// 每请求判定实时预览是否可用。
///
/// 是闭包而不是 `bool`：用户在运行中拨开关，装配时算一次的快照会让「关掉」在
/// 已运行的宿主上无效。失败关闭由 [`is_live_preview_enabled`] 的 `None` 兜底。
pub type PreviewGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：每次调用都读进程级运行期闸门，供装配点使用。
///
/// 闸门是进程级 `AtomicBool`（[`set_live_preview_enabled`]），启动时由
/// `preferences.json` 的 `live_stage_enabled` 载入，之后每次 `ui/settings/write`
/// 现改现生效。测试不走它——它们直接给 [`constant`]。
pub fn from_process_environment() -> PreviewGate {
    Arc::new(is_process_live_preview_enabled)
}

/// 固定值闭包，供调用方（尤其是测试）注入一个不变的判定。
pub fn constant(enabled: bool) -> PreviewGate {
    Arc::new(move || enabled)
}

/// 判定入口。`None` = 装配方漏传，**失败关闭**。
///
/// 失败关闭是刻意的：默认打开一个未验证的功能，代价远大于默认关闭。
pub fn is_live_preview_enabled(gate: Option<&PreviewGate>) -> bool {
    gate.is_some_and(|f| f())
}

/// 串行化所有读写 [`LIVE_PREVIEW_ENABLED`] 的测试。
///
/// 该开关是进程级 `AtomicBool`，`cargo test` 的同一个测试进程里多个用例并发
/// 跑时会互相踩；改动它的用例先取此锁。
#[cfg(test)]
pub(crate) static LIVE_PREVIEW_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试结束（包括断言失败 panic）时把进程级闸门复位为 `false`，
    /// 免得把 `true` 泄漏给同一进程里并发的其它用例。
    struct GateReset;

    impl Drop for GateReset {
        fn drop(&mut self) {
            set_live_preview_enabled(false);
        }
    }

    #[test]
    fn gate_closure_reflects_live_flips() {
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
        // 必须失败关闭，不能默认打开一个未验证的功能。
        assert!(!is_live_preview_enabled(None));
    }

    /// 进程级闸门默认关闭，且已装配的闭包与直接读闸门都立即跟随运行时翻转。
    #[tokio::test]
    async fn the_process_gate_reflects_runtime_flips() {
        let _lock = LIVE_PREVIEW_GATE_TEST_LOCK.lock().await;
        let _reset = GateReset;
        set_live_preview_enabled(false);
        let gate = from_process_environment();
        assert!(
            !is_live_preview_enabled(Some(&gate)),
            "the process gate must default to off"
        );
        assert!(!is_process_live_preview_enabled());

        set_live_preview_enabled(true);
        assert!(is_process_live_preview_enabled());
        assert!(
            is_live_preview_enabled(Some(&gate)),
            "a gate built earlier must observe the runtime flip"
        );

        set_live_preview_enabled(false);
        assert!(!is_process_live_preview_enabled());
        assert!(!is_live_preview_enabled(Some(&gate)));
    }
}
