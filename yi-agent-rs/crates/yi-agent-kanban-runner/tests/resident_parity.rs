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
//! # 为什么放在 `tests/`（独立进程）
//!
//! 本 crate 的 lib 测试里 `cli.rs` 的用例会临时 `set_var(YI_AGENT_HOME, …)` 再
//! 复原。放到独立的集成测试二进制里，这里改环境就不会和它们互相干扰。
//! 本文件内的两个用例**共享一把静态锁**串行执行：其中一个会写这两个环境变量，
//! 另一个要读它们（宿主的 `default_dir()` 直接读进程环境），不串行就是
//! `getenv`/`setenv` 的数据竞争。

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use yi_agent_kanban_runner::resident;

/// 串行化本文件内所有涉及进程环境的用例。
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    // 用例 panic 会让锁中毒；恢复内部值即可， poisoned 状态本身没有额外语义。
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 插件侧（纯函数）与宿主侧必须得出同一个目录。
#[test]
fn resident_dir_matches_the_host_under_a_yi_agent_home_override() {
    let _guard = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let override_home = dir.path().join("dev-a");
    let plain_home = dir.path().join("home");
    std::fs::create_dir_all(&plain_home).unwrap();

    let previous_override = std::env::var_os("YI_AGENT_HOME");
    let previous_home = std::env::var_os("HOME");
    // SAFETY: 本文件内的用例都先取 ENV_LOCK，进程内无人并发读写这两个变量；
    // 且下面立即复原。
    unsafe {
        std::env::set_var("YI_AGENT_HOME", &override_home);
        std::env::set_var("HOME", &plain_home);
    }

    let plugin =
        resident::default_dir_from(Some(override_home.as_os_str()), Some(plain_home.as_path()));
    let host = yi_agent_store::resident::default_dir();

    unsafe {
        match previous_override {
            Some(value) => std::env::set_var("YI_AGENT_HOME", value),
            None => std::env::remove_var("YI_AGENT_HOME"),
        }
        match previous_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
    }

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

    let plugin = resident::default_dir_from(None, Some(plain_home.as_path()));
    assert_eq!(
        plugin,
        Some(plain_home.join(".yi-agent")),
        "without an override both sides live under $HOME/.yi-agent"
    );

    // 空覆盖与"未设置"同义（宿主同样把空串视作未设置）。
    let empty = resident::default_dir_from(Some(OsStr::new("")), Some(plain_home.as_path()));
    assert_eq!(empty, plugin, "an empty override must be treated as unset");

    // 覆盖值已经叫 `.yi-agent` 时不重复追加。
    let suffixed = resident::default_dir_from(
        Some(OsStr::new("/tmp/dev-a/.yi-agent")),
        Some(plain_home.as_path()),
    );
    assert_eq!(suffixed, Some(PathBuf::from("/tmp/dev-a/.yi-agent")));

    // 解析不出任何来源时返回 `None`，不猜。
    assert_eq!(resident::default_dir_from(None, None), None);

    // 宿主侧同环境下的结果（`HOME` 一定存在，故不会是 `None`）。
    assert!(yi_agent_store::resident::default_dir().is_some());
}
