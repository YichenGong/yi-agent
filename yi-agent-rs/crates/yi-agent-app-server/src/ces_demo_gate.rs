//! CES Demo 模式（`ces_demo_enabled`）的运行期闸门。
//!
//! 底层状态唯一真源位于 [`yi_agent_runtime::ces_demo_gate`]：此处重导出供
//! `app-server` 内各模块调用，保证 `ui/settings/write` 翻转闸门后，
//! `yi-agent-runtime`（历史图片上限自动收窄为 1）与 `app-server`（首轮重命名延迟）
//! 读到的是同一份原子状态。

pub use yi_agent_runtime::ces_demo_gate::{
    CES_DEMO_MAX_HISTORY_IMAGES, effective_max_history_images, is_process_ces_demo_enabled,
    set_ces_demo_enabled,
};

/// 串行化所有读写进程级 CES Demo 闸门的测试，避免并行测试互相踩踏状态。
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
        assert!(!yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
            assert!(yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
        assert!(!yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
    }
}
