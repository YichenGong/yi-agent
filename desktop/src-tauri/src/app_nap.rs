//! macOS App Nap 抑制守护。
//!
//! 桌面壳在后台或屏幕被遮挡时若被 macOS App Nap 节流，会拖慢 `bridge.rs`
//! 消费 sidecar stdout 管道的速度，进而反压 `app-server` 出口队列。
//! 这里声明 `NSActivityUserInitiatedAllowingIdleSystemSleep`：
//! - 禁止 App Nap 与定时器合并，保证 sidecar stdio 转发实时；
//! - 显式 `AllowingIdleSystemSleep`，不越权阻止系统空闲休眠（系统休眠策略
//!   仍由 `app-server` 侧的 `PowerGuard` 统一管理）。

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::{ns_string, NSActivityOptions, NSObjectProtocol, NSProcessInfo};

    /// 进程级 App Nap 抑制令牌；随 Tauri App 生命周期存活并在 Drop 时释放。
    pub struct AppNapGuard {
        // `Retained<ProtocolObject<dyn NSObjectProtocol>>` 不是 Send+Sync，
        // 但 macOS 的 `endActivity:` 线程安全且仅在进程退出 Drop 时调用一次。
        activity: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    }

    // SAFETY: `beginActivityWithOptions:reason:` 返回的 opaque activity token
    // 仅保存并在 Drop 时传回 `NSProcessInfo.processInfo.endActivity:`，
    // Apple Foundation 文档保证 `NSProcessInfo` activity API 线程安全。
    unsafe impl Send for AppNapGuard {}
    unsafe impl Sync for AppNapGuard {}

    impl AppNapGuard {
        pub fn acquire() -> Self {
            let info = NSProcessInfo::processInfo();
            let reason = ns_string!("yi-agent desktop sidecar IPC");
            let activity = info.beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                reason,
            );
            Self {
                activity: Some(activity),
            }
        }
    }

    impl Drop for AppNapGuard {
        fn drop(&mut self) {
            if let Some(activity) = self.activity.take() {
                let info = NSProcessInfo::processInfo();
                // SAFETY: `activity` 由同进程的 `beginActivityWithOptions_reason` 返回。
                unsafe {
                    info.endActivity(&activity);
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct AppNapGuard;

    impl AppNapGuard {
        pub fn acquire() -> Self {
            Self
        }
    }
}

pub use imp::AppNapGuard;

#[cfg(test)]
mod tests {
    use super::AppNapGuard;

    #[test]
    fn acquire_and_drop_succeeds() {
        let guard = AppNapGuard::acquire();
        drop(guard);
    }
}
