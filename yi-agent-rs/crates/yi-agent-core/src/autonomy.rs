//! 运行时可翻转的 yolo 开关,由权限层与沙箱层共享。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// SeqCst: 与代码库其它标志位保持一致;这是安全敏感闸门,刻意用最强序,勿降级为 Relaxed。
/// 单一事实来源:permission 与 sandbox 读同一个原子标志。
#[derive(Clone, Debug)]
pub struct YoloSwitch(Arc<AtomicBool>);

impl YoloSwitch {
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }

    /// 读取当前开关值;读到的是最近一次 `set` 的结果,非阻塞。
    pub fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// 写入开关值;所有共享同一开关的克隆都会立即看到新值。
    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yolo_switch_flag_semantics() {
        let s = YoloSwitch::new(false);
        assert!(!s.get());
        s.set(true);
        assert!(s.get());
        s.set(false);
        assert!(!s.get());

        let a = YoloSwitch::new(true);
        assert!(a.get(), "constructing with true starts on");
        let b = a.clone();
        b.set(false);
        assert!(!a.get(), "clones share one flag");

        let distinct = YoloSwitch::new(false);
        a.set(true);
        assert!(!distinct.get(), "distinct instances are independent");
    }
}
