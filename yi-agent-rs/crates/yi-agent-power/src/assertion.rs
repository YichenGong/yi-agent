//! 平台电源断言。
//!
//! 注意这里**不**要求 `Send`：Windows 的 `SetThreadExecutionState` 是线程级
//! 状态，`WindowsAssertion` 必须是 `!Send`，由 `yi-agent-power` 专用 OS 线程
//! 就地构造、就地释放。去掉 `Send` supertrait 后 `Box<dyn Assertion>` 本身
//! 也是 `!Send`，编译器会挡住任何跨线程搬运断言的尝试——这正是线程亲和性的
//! 编译期保证；`MacAssertion` 与测试替身仍是 `Send` 的，只是不再被强制。
pub trait Assertion {
    fn acquire(&mut self) -> bool;
    fn release(&mut self);
    fn is_held(&self) -> bool;
}

pub fn platform_assertion(label: &str) -> Box<dyn Assertion> {
    #[cfg(target_os = "macos")]
    {
        Box::new(MacAssertion::new(label))
    }
    #[cfg(windows)]
    {
        Box::new(WindowsAssertion::new(label))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = label;
        Box::new(NoopAssertion)
    }
}

pub struct NoopAssertion;

impl Assertion for NoopAssertion {
    fn acquire(&mut self) -> bool {
        true
    }
    fn release(&mut self) {}
    fn is_held(&self) -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
pub use mac::MacAssertion;

#[cfg(windows)]
pub use windows_impl::WindowsAssertion;

/// Windows 防休眠断言：`SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`。
///
/// 该 API 是**线程级**状态：必须由同一个线程持续持有并在 Drop 时恢复
/// `ES_CONTINUOUS`。`SetThreadExecutionState` 返回上一次的状态，0 表示失败。
#[cfg(windows)]
mod windows_impl {
    use super::Assertion;
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    /// 单次调用：`ES_SYSTEM_REQUIRED` 阻止系统空闲睡眠，`ES_CONTINUOUS` 让该
    /// 状态保持到下一次调用显式清除。
    const ACQUIRE_FLAGS: u32 = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
    /// 清除请求：只保留 `ES_CONTINUOUS`，允许系统恢复正常空闲睡眠。
    const RELEASE_FLAGS: u32 = ES_CONTINUOUS;

    pub struct WindowsAssertion {
        held: bool,
        /// `*const ()` 是 `!Send` + `!Sync` 的；用它把结构体钉在创建线程上，
        /// 编译期保证 `SetThreadExecutionState` 的 acquire/release 永远在同一条
        /// `yi-agent-power` OS 线程上发生。
        _thread_affine: std::marker::PhantomData<*const ()>,
    }

    impl WindowsAssertion {
        pub fn new(label: &str) -> Self {
            // 标签只用于日志/调试：SetThreadExecutionState 没有命名字段。
            let _ = label;
            Self {
                held: false,
                _thread_affine: std::marker::PhantomData,
            }
        }
    }

    impl Assertion for WindowsAssertion {
        fn acquire(&mut self) -> bool {
            // SAFETY: 无指针参数；失败返回 0。
            let previous = unsafe { SetThreadExecutionState(ACQUIRE_FLAGS) };
            if previous != 0 {
                self.held = true;
                true
            } else {
                self.held = false;
                false
            }
        }

        fn release(&mut self) {
            if !self.held {
                return;
            }
            // SAFETY: 无指针参数；恢复为 ES_CONTINUOUS 释放本线程的阻止请求。
            let _ = unsafe { SetThreadExecutionState(RELEASE_FLAGS) };
            self.held = false;
        }

        fn is_held(&self) -> bool {
            self.held
        }
    }

    impl Drop for WindowsAssertion {
        fn drop(&mut self) {
            self.release();
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Assertion;
    use std::ffi::{CString, c_char, c_void};

    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type IOPMAssertionID = u32;
    type IOReturn = i32;

    const UTF8: u32 = 0x0800_0100;
    const LEVEL_ON: u32 = 255;
    const SUCCESS: IOReturn = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            s: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            ty: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut IOPMAssertionID,
        ) -> IOReturn;
        fn IOPMAssertionRelease(id: IOPMAssertionID) -> IOReturn;
    }

    fn cfstring(text: &str) -> CFStringRef {
        let c = CString::new(text).unwrap_or_default();
        // SAFETY: `c` 是有效 NUL 结尾字符串，allocator 传 null 用默认分配器。
        unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) }
    }

    pub struct MacAssertion {
        ty: CFStringRef,
        name: CFStringRef,
        id: IOPMAssertionID,
        held: bool,
    }

    // SAFETY: 字段只是 CF 句柄与整数；FFI 调用在 `&mut self` 下串行。
    unsafe impl Send for MacAssertion {}

    impl MacAssertion {
        pub fn new(label: &str) -> Self {
            Self {
                ty: cfstring("PreventUserIdleSystemSleep"),
                name: cfstring(label),
                id: 0,
                held: false,
            }
        }
    }

    impl Assertion for MacAssertion {
        fn acquire(&mut self) -> bool {
            let mut id: IOPMAssertionID = 0;
            // SAFETY: 两个 CFString 在 `new` 里创建；`&mut id` 指向本地可写变量。
            let rc = unsafe { IOPMAssertionCreateWithName(self.ty, LEVEL_ON, self.name, &mut id) };
            if rc == SUCCESS {
                self.id = id;
                self.held = true;
                true
            } else {
                self.held = false;
                false
            }
        }

        fn release(&mut self) {
            if !self.held {
                return;
            }
            // SAFETY: `self.id` 是 acquire 成功后由 IOKit 写入的有效 id，held 守卫保证只释放一次。
            let _ = unsafe { IOPMAssertionRelease(self.id) };
            self.held = false;
            self.id = 0;
        }

        fn is_held(&self) -> bool {
            self.held
        }
    }

    impl Drop for MacAssertion {
        fn drop(&mut self) {
            self.release();
            // SAFETY: 两个 CFString 由 Create 规则创建（+1），这里各 release 一次。
            unsafe {
                CFRelease(self.ty);
                CFRelease(self.name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeAssertion {
        held: bool,
        acquires: usize,
        releases: usize,
        fail_next: bool,
    }

    impl FakeAssertion {
        fn new() -> Self {
            Self {
                held: false,
                acquires: 0,
                releases: 0,
                fail_next: false,
            }
        }
    }

    impl Assertion for FakeAssertion {
        fn acquire(&mut self) -> bool {
            self.acquires += 1;
            if self.fail_next {
                self.fail_next = false;
                self.held = false;
                return false;
            }
            self.held = true;
            true
        }
        fn release(&mut self) {
            self.releases += 1;
            self.held = false;
        }
        fn is_held(&self) -> bool {
            self.held
        }
    }

    #[test]
    fn acquire_then_release_flips_state() {
        let mut a = FakeAssertion::new();
        assert!(!a.is_held());
        assert!(a.acquire());
        assert!(a.is_held());
        a.release();
        assert!(!a.is_held());
    }

    #[test]
    fn release_is_idempotent_when_guarded_by_is_held() {
        let mut a = FakeAssertion::new();
        assert!(a.acquire());
        if a.is_held() {
            a.release();
        }
        if a.is_held() {
            a.release();
        }
        assert_eq!(a.releases, 1);
    }

    #[test]
    fn acquire_after_release_works_again() {
        let mut a = FakeAssertion::new();
        assert!(a.acquire());
        a.release();
        assert!(a.acquire());
        assert!(a.is_held());
        assert_eq!(a.acquires, 2);
    }

    /// 编译期证明 `WindowsAssertion` 是 `!Send`（线程亲和性的关键半边）。
    ///
    /// `static_assertions` 的消歧惯用法：若类型实现了 `Send`，两个
    /// `AmbiguousIfSend` 实现都适用，`_` 无法推断 → 编译失败。能编译就是证明。
    #[cfg(windows)]
    #[test]
    fn windows_assertion_is_not_send() {
        trait AmbiguousIfSend<A> {
            fn some_item() {}
        }
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}
        let _ = <WindowsAssertion as AmbiguousIfSend<_>>::some_item;
    }

    /// 与 `Send` 分开独立检查 `!Sync`：若把这两项合并成一个 `Send + Sync`
    /// 约束，重新引入 `unsafe impl Send` 而类型仍 `!Sync` 时会漏检。
    #[cfg(windows)]
    #[test]
    fn windows_assertion_is_not_sync() {
        trait AmbiguousIfSync<A> {
            fn some_item() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
        let _ = <WindowsAssertion as AmbiguousIfSync<_>>::some_item;
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_assertion_can_be_acquired_and_released() {
        let mut a = platform_assertion("yi-agent: smoke test");
        assert!(
            a.acquire(),
            "IOPMAssertionCreateWithName must return kIOReturnSuccess"
        );
        assert!(a.is_held());
        let listing = std::process::Command::new("pmset")
            .args(["-g", "assertions"])
            .output()
            .expect("pmset must run");
        let text = String::from_utf8_lossy(&listing.stdout);
        assert!(
            text.contains("yi-agent: smoke test"),
            "assertion must be named after our label"
        );
        a.release();
        assert!(!a.is_held());
    }
}
