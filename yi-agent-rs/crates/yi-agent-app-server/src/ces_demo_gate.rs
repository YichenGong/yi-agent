//! CES Demo 模式（`ces_demo_enabled`）的运行期闸门。
//!
//! 启动时从 `preferences.json` 载入，经 `ui/settings/write` 热切换。开启后用于启用
//! CES 现场演示专用限制与约束（例如单并发板卡下推迟首轮自动重命名）。

use std::sync::atomic::{AtomicBool, Ordering};

static CES_DEMO_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级 CES Demo 运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_ces_demo_enabled(enabled: bool) {
    CES_DEMO_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级 CES Demo 运行期闸门当前状态。
pub fn is_process_ces_demo_enabled() -> bool {
    CES_DEMO_ENABLED.load(Ordering::Relaxed)
}

/// 串行化所有读写 [`CES_DEMO_ENABLED`] 的测试，避免并行测试互相踩踏进程级状态。
#[cfg(test)]
pub(crate) static CES_DEMO_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// RAII 守卫：在测试作用域内设置闸门值，离开（含 panic）时复位为 `false`。
#[cfg(test)]
pub(crate) struct CesDemoGateGuard;

#[cfg(test)]
impl CesDemoGateGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        set_ces_demo_enabled(enabled);
        Self
    }
}

#[cfg(test)]
impl Drop for CesDemoGateGuard {
    fn drop(&mut self) {
        set_ces_demo_enabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gate_guard_sets_and_resets_to_false() {
        let _lock = CES_DEMO_GATE_TEST_LOCK.lock().await;
        set_ces_demo_enabled(false);
        assert!(!is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
    }
}
