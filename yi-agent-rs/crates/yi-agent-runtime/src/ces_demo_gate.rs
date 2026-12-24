//! CES Demo 模式（`ces_demo_enabled`）的进程级运行期闸门。
//!
//! 由宿主在启动时从 `preferences.json` 载入，并经 `ui/settings/write` 热切换。
//! 下沉到 `yi-agent-runtime` 是为了作为唯一真源同时服务运行期设置解析
//! （如自动将 `vision.max_history_images` 生效上限收窄为 1）与 `app-server`
//! 的演示约束（如推迟首轮自动重命名）。CLI 默认不打开此闸门，保持 `false`。

use std::sync::atomic::{AtomicBool, Ordering};

/// CES Demo 模式开启时，历史图片数量上限（`vision.max_history_images`）的强制生效值。
pub const CES_DEMO_MAX_HISTORY_IMAGES: u32 = 1;

static CES_DEMO_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级 CES Demo 运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_ces_demo_enabled(enabled: bool) {
    CES_DEMO_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级 CES Demo 运行期闸门当前状态。
pub fn is_process_ces_demo_enabled() -> bool {
    CES_DEMO_ENABLED.load(Ordering::Relaxed)
}

/// 计算当前生效的用户历史图片数量上限。
///
/// - CES Demo 开启时：强制返回 `Some(1)`，即便用户曾手动配置更大值也压到 1，
///   且不改写磁盘上的 `settings.json`。
/// - CES Demo 关闭时：原样返回用户配置 `configured`。
pub fn effective_max_history_images(configured: Option<u32>) -> Option<u32> {
    if is_process_ces_demo_enabled() {
        Some(CES_DEMO_MAX_HISTORY_IMAGES)
    } else {
        configured
    }
}

/// 串行化所有读写 [`CES_DEMO_ENABLED`] 的测试，避免并行测试互相踩踏进程级状态。
#[cfg(test)]
pub(crate) static CES_DEMO_GATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

    #[test]
    fn gate_guard_sets_and_resets_to_false() {
        let _lock = CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_ces_demo_enabled(false);
        assert!(!is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
    }

    #[test]
    fn effective_max_history_images_caps_to_one_only_when_ces_demo_is_enabled() {
        let _lock = CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_ces_demo_enabled(false);
        assert_eq!(effective_max_history_images(None), None);
        assert_eq!(effective_max_history_images(Some(5)), Some(5));

        {
            let _guard = CesDemoGateGuard::set(true);
            assert_eq!(effective_max_history_images(None), Some(1));
            assert_eq!(effective_max_history_images(Some(5)), Some(1));
            assert_eq!(effective_max_history_images(Some(1)), Some(1));
        }

        // 离开作用域自动恢复关闭状态
        assert_eq!(effective_max_history_images(None), None);
        assert_eq!(effective_max_history_images(Some(5)), Some(5));
    }
}
