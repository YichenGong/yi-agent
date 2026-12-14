//! `resident-daemons.json` 的落点必须与宿主逐字一致。
//!
//! # 这条测试在防什么
//!
//! 插件的 `resident::default_dir()` 与宿主的 `yi_agent_store::resident::default_dir()`
//! 指向**同一个文件**，是常驻登记这条契约成立的前提：插件写、宿主的值守者读。
//! 曾经插件那份只读 `HOME`、忽略 `YI_AGENT_HOME`，于是多实例并存（开发版与
//! 正式版各一个）时插件把登记写进 `$HOME/.yi-agent`，而宿主去实例根找——登记
//! 等于没写，看板想拉的 daemon 从来没起来。
//!
//! 因此这里调用的是**生产入口** `resident::default_dir()` 本身（而不是它的纯函数
//! 内核）：环境变量名写错、参数顺序接反这类缺陷只有真跑入口才抓得到。
//!
//! # 为什么放在 `tests/`（独立进程）
//!
//! 本 crate 的 lib 测试里 `cli.rs` 的用例会临时 `set_var(YI_AGENT_HOME, …)` 再
//! 复原。放到独立的集成测试二进制里，这里改环境就不会和它们互相干扰。
//! 本文件内涉及环境变量的用例**共享一把静态锁**串行执行：它们都会写这两个环境
//! 变量，且都要读它们（宿主的 `default_dir()` 直接读进程环境），不串行就是
//! `getenv`/`setenv` 的数据竞争。

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use yi_agent_kanban_runner::resident;

/// 串行化本文件内所有涉及进程环境的用例。
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    // 用例 panic 会让锁中毒；恢复内部值即可，poisoned 状态本身没有额外语义。
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 把一个环境变量改成指定值（`None` = 移除），离开作用域时恢复原值。
///
/// 用 `Drop` 而不是在手写路径末尾复原：断言失败时 panic 会展开，只有这样才不会
/// 把改过的环境泄漏给同一二进制里的下一个用例。
struct EnvVar {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVar {
    /// 调用方必须在整个作用域内持有 [`ENV_LOCK`]，否则 `setenv` 会与其他用例竞争。
    fn set(key: &'static str, value: Option<&OsStr>) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: 调用方持有 ENV_LOCK，进程内没有别的线程并发读写环境变量。
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        Self { key, previous }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        // SAFETY: 本结构体比调用方持有的 ENV_LOCK 先析构（锁先声明、后析构），
        // 因此此刻仍在锁的保护下，进程内没有并发读写环境变量的线程。
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

/// 覆盖存在时，生产入口必须跟实例根走，且与宿主落在同一个目录。
#[test]
fn resident_dir_matches_the_host_under_a_yi_agent_home_override() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let override_home = dir.path().join("dev-a");
    let plain_home = dir.path().join("home");
    std::fs::create_dir_all(&plain_home).unwrap();

    let _home = EnvVar::set("HOME", Some(plain_home.as_os_str()));
    let _instance = EnvVar::set("YI_AGENT_HOME", Some(override_home.as_os_str()));

    let plugin = resident::default_dir();
    let host = yi_agent_store::resident::default_dir();

    assert_eq!(
        plugin,
        Some(override_home.join(".yi-agent")),
        "the plugin must follow YI_AGENT_HOME, not $HOME"
    );
    assert_eq!(
        plugin, host,
        "the plugin and the host must resolve resident-daemons.json to the same directory"
    );
}

/// 没有覆盖时两者一起退化到 `$HOME/.yi-agent`——修复不能把常规布局弄坏。
#[test]
fn resident_dir_falls_back_to_home_for_both_sides() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let plain_home = dir.path().join("home");
    std::fs::create_dir_all(&plain_home).unwrap();

    let _instance = EnvVar::set("YI_AGENT_HOME", None);
    let _home = EnvVar::set("HOME", Some(plain_home.as_os_str()));

    let plugin = resident::default_dir();
    let host = yi_agent_store::resident::default_dir();

    assert_eq!(
        plugin,
        Some(plain_home.join(".yi-agent")),
        "without an override both sides live under $HOME/.yi-agent"
    );
    assert_eq!(
        plugin, host,
        "both sides must fall back to the same $HOME/.yi-agent"
    );
}

/// 覆盖值已经叫 `.yi-agent` 时不重复追加，宿主同样如此。
///
/// 空串 / 未设置 / 两者都缺失的纯函数分支由 `src/resident.rs` 的
/// `default_dir_respects_yi_agent_home_override` 覆盖；这里补的是**生产入口**
/// 在带后缀覆盖下的落点。
#[test]
fn resident_dir_does_not_double_the_suffix_under_an_explicit_instance_dir() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let override_home = dir.path().join("dev-a").join(".yi-agent");
    let plain_home = dir.path().join("home");
    std::fs::create_dir_all(&plain_home).unwrap();

    let _home = EnvVar::set("HOME", Some(plain_home.as_os_str()));
    let _instance = EnvVar::set("YI_AGENT_HOME", Some(override_home.as_os_str()));

    let plugin = resident::default_dir();
    let host = yi_agent_store::resident::default_dir();

    assert_eq!(
        plugin,
        Some(PathBuf::from(&override_home)),
        "an override already named .yi-agent must not get a second suffix"
    );
    assert_eq!(
        plugin, host,
        "both sides must agree on the un-suffixed path"
    );
}
