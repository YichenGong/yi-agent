//! 托管子进程的监督胶水：把清单/开关驱动的进程管理接到宿主生命周期上。
//!
//! 机制本身在 `yi-agent-supervisors`（扫清单、按开关起停子进程）。这里规定
//! **谁**该调用它：成功启动了 daemon 的那个进程。
//!
//! 之所以放在本 crate：`yi-agent`（TUI 与 `daemon serve`）与 `yi-agent-subagent`
//! （桌面路径）都以它为上游依赖，放这里两端能共用且不成环。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use yi_agent_supervisors::supervisor::{Layout, Supervisor};

/// 一轮对账的间隔。与既有 `daemon serve` 的实现保持一致（500ms）。
const RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// 监督循环的句柄。持有它就等于"这个进程在监督"。
pub struct SuperviseHandle {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
    supervising: bool,
}
impl SuperviseHandle {
    /// 本进程是否真的在监督（用于测试与调用点自检）。
    pub fn is_supervising(&self) -> bool {
        self.supervising
    }

    /// 停止监督：先清空转发表（不留指向将死 socket 的路由），再停子进程。
    ///
    /// 幂等：`Drop` 会再调一次，届时 join 已被取走。
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    /// 显式停止。等价于把它 drop 掉，只为让调用点读起来有意图。
    pub fn stop(mut self) {
        self.shutdown();
    }
}

/// 句柄被丢弃即停止监督。
///
/// 生命周期交给 Drop，而不是指望每个调用点都记得写 `stop()`：监督循环与宿主
/// 同生共死是**不变量**，不该靠纪律维持。
impl Drop for SuperviseHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 按"谁起了 daemon"决定是否监督。
///
/// 规则只有一条：`owns_daemon` 为真才监督。两个内嵌路径（TUI、桌面）共用它，
/// 免得各自的 `if` 有一天漂移成两种语义。
///
/// `runtime_dir` 必须是**那个 daemon 实际用的**目录，而不是这里再推导一次：
/// 路由按 runtime 目录分区，推导结果一旦与 daemon 不同，监督线程就会把路由
/// 发布到一个没人读取的分区，表现为"插件在跑却查不到"。
pub fn for_daemon_ownership(
    workdir: &Path,
    runtime_dir: &Path,
    owns_daemon: bool,
) -> SuperviseHandle {
    for_daemon_ownership_with_environment(workdir, runtime_dir, owns_daemon, None, None)
}

/// [`for_daemon_ownership`] 的可注入版本：`flags_path` 覆盖 `flags.json` 的位置，
/// `build_kind` 覆盖进程的构建类型。
///
/// 存在的理由与 [`serve_with_environment`] 逐字相同：集成测试（这里是
/// `yi-agent-subagent` 的 `attach_delegation`）编译的是普通 lib，`#[cfg(test)]`
/// 分支在那里不存在；而测试二进制的构建类型恒为 `release`，`release` 下任何
/// flag 都不生效，想看到子进程被拉起就必须能注入 `dev`。
pub fn for_daemon_ownership_with_environment(
    workdir: &Path,
    runtime_dir: &Path,
    owns_daemon: bool,
    flags_path: Option<std::path::PathBuf>,
    build_kind: Option<&str>,
) -> SuperviseHandle {
    if owns_daemon {
        serve_with_environment(workdir, runtime_dir, flags_path, build_kind)
    } else {
        idle()
    }
}

/// 一个"不监督"的占位句柄——用在借用了别人 daemon 的路径上。
///
/// 明确返回一个句柄而不是 `Option::None`，是为了让调用点无分支：
/// 「我起了 daemon → serve；别人起了 → idle」，两者都得到一个句柄，生命周期处理一致。
pub fn idle() -> SuperviseHandle {
    SuperviseHandle {
        stop: Arc::new(AtomicBool::new(false)),
        join: None,
        supervising: false,
    }
}

/// 在后台线程里按固定间隔对账托管子进程，并维护 daemon 的插件转发表。
///
/// 生命周期与调用它的那个 daemon 一致：daemon 在，监督在；`stop()` 之后
/// 转发表被清空、子进程被停止。
///
/// `runtime_dir` 由调用方给出（daemon 建在哪儿就传哪儿），因为转发表按它分区。
pub fn serve(workdir: &Path, runtime_dir: &Path) -> SuperviseHandle {
    serve_with(workdir, runtime_dir, None)
}

/// [`serve`] 的可注入版本：`flags_path` 覆盖 `flags.json` 的位置。
///
/// 存在的理由只有测试，但与 `Supervisor::with_flags_path` 同一条规矩：**不要**
/// 用 `#[cfg(test)]` 分支，集成测试编译的是普通 lib，那种分支在那里不存在。
/// 判定的构建类型仍取自进程（`yi_agent_flags::build_kind()`）——测试二进制恒为
/// `release`，而 `release` 下任何 flag 都不生效，所以调用方若要在测试里看到
/// 子进程被拉起，还须自行注入 dev 构建类型（见
/// [`serve_with_environment`]）。
pub fn serve_with(
    workdir: &Path,
    runtime_dir: &Path,
    flags_path: Option<std::path::PathBuf>,
) -> SuperviseHandle {
    serve_with_environment(workdir, runtime_dir, flags_path, None)
}

/// 最完整的那一层：开关文件位置与构建类型都可注入。
///
/// **默认会先校准清单**——生产语义，不给调用方"悄悄丢掉刷新"的机会。
pub fn serve_with_environment(
    workdir: &Path,
    runtime_dir: &Path,
    flags_path: Option<std::path::PathBuf>,
    build_kind: Option<&str>,
) -> SuperviseHandle {
    serve_inner(
        workdir,
        runtime_dir,
        flags_path,
        build_kind,
        Some(yi_agent_supervisors::refresh::PRODUCTION_DESCRIBE_TIMEOUT),
    )
}

/// 与 [`serve_with_environment`] 相同，但**跳过**启动时的清单校准。
///
/// 只给测试用，而且测试确实需要它：测试里的"插件"是个忽略 argv、写完 marker
/// 就睡的假脚本。把它当 `<command> manifest` 调一次，会立刻写出 marker（制造
/// 假阳性），再干等满 `DESCRIBE_TIMEOUT`（拖慢每条用例五秒）。真正要验证
/// 校准行为的地方有它自己的用例（`refresh::tests` 与 supervisor 集成测试），
/// 那里用的是会自述的脚本。
pub fn serve_without_manifest_refresh(
    workdir: &Path,
    runtime_dir: &Path,
    flags_path: Option<std::path::PathBuf>,
    build_kind: Option<&str>,
) -> SuperviseHandle {
    serve_inner(workdir, runtime_dir, flags_path, build_kind, None)
}
/// [`serve_with_environment`], but with the startup description budget spelled out.
///
/// Same rule as [`serve_without_manifest_refresh`]: a seam for tests, not a
/// `#[cfg(test)]` branch, because the tests that need it are integration tests of
/// this crate compiled against the ordinary library.
///
/// The one caller uses it to prove that a slow plugin holds up only itself. With
/// the production budget that test also graded how fast this machine starts a
/// plugin: under a full parallel run the *second* plugin's description was the one
/// that ran past 15 s, and the assertion failed on a situation the test was not
/// about (observed 2026-11-04).
pub fn serve_with_manifest_budget(
    workdir: &Path,
    runtime_dir: &Path,
    flags_path: Option<std::path::PathBuf>,
    build_kind: Option<&str>,
    describe_timeout: std::time::Duration,
) -> SuperviseHandle {
    serve_inner(
        workdir,
        runtime_dir,
        flags_path,
        build_kind,
        Some(describe_timeout),
    )
}
fn serve_inner(
    workdir: &Path,
    runtime_dir: &Path,
    flags_path: Option<std::path::PathBuf>,
    build_kind: Option<&str>,
    // The startup description budget; `None` means "do not refresh at all".
    describe_timeout: Option<std::time::Duration>,
) -> SuperviseHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let layout = Layout::for_workdir(workdir);
    // 路由按项目分区：daemon 用它的 runtime 目录作为身份，监督线程必须发布到
    // 同一个 key 下。同一个进程可能同时监督多个项目（桌面 app-server 就是如此），
    // 所以这里的数据结构不能再假定"一个进程只有一个 daemon"。
    let scope = runtime_dir.to_path_buf();
    let kind = build_kind
        .map(str::to_string)
        .unwrap_or_else(|| yi_agent_flags::build_kind().to_string());
    let join = std::thread::spawn(move || {
        drive_supervision_file(layout, &scope, kind, flags_path, &flag, |dir, stop| {
            // 先校准清单再进循环。
            //
            // 清单是**安装那一刻**的快照，插件升级后没有任何东西会刷新它。旧快照
            // 会让新逻辑读旧结论（`stop_when_disabled` 就是这样：用户关掉开关、进程
            // 却还在跑，界面上也看不出原因）。放在循环外只做一次：自述要起子进程，
            // 每 500ms 跑一遍是浪费；而"装完就改清单"的窗口由安装路径自己覆盖。
            //
            // 停止请求必须传进去：一次卡住的自述会让 handle 的 join 白等满
            // 15 秒（后代持写端时更久）。刷新在 catch 之内，所以它在展开路上
            // 留下的资源也由执行器的 guard 收口。
            if let Some(describe_timeout) = describe_timeout {
                yi_agent_supervisors::refresh::refresh_and_log_with_budget(
                    dir,
                    describe_timeout,
                    || stop.load(Ordering::SeqCst),
                );
            }
        });
    });
    SuperviseHandle {
        stop,
        join: Some(join),
        supervising: true,
    }
}

/// 监督线程的主体：刷新（可注入，便于测 panic 路由）→ 对账循环 → 收口。
///
/// `catch_unwind` 的位置**不在测试分支里**：真实刷新和生产对账循环共用同一条
/// 展开保护，所以「刷新 panic 时监督线程不拖垮宿主」不是只在测试里成立的行为。
/// The supervision thread: refresh, reconcile on a timer, then clean up.
fn drive_supervision_file(
    layout: Layout,
    // 项目作用域。转发表已随插件平台删除，本线程不再发布路由，但参数保留是为了
    // 让调用点与测试的 intent（「这个线程服务哪个项目」）一目了然。
    _scope: &Path,
    kind: String,
    flags_path: Option<std::path::PathBuf>,
    flag: &AtomicBool,
    refresh: impl FnOnce(&Path, &AtomicBool),
) {
    // 监督线程的 panic 不得拖垮宿主（TUI/桌面）——记录后结束，
    // `stop()` 仍能安全 join 到这个已结束的线程。
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        refresh(&layout.manifests_dir(), flag);
        let mut supervisor = Supervisor::new(layout, kind);
        if let Some(path) = flags_path {
            supervisor = supervisor.with_flags_path(path);
        }
        while !flag.load(Ordering::SeqCst) {
            supervisor.reconcile();
            std::thread::sleep(RECONCILE_INTERVAL);
        }
        supervisor.stop_all();
    }));
    if outcome.is_err() {
        tracing::error!("supervision loop panicked; supervised processes are no longer managed");
    }
}

/// 源码级共享假插件：与 supervisors 的测试用同一份 fixture 源文件。
///
/// 不是运行时依赖，也不是给 supervisors 开的测试 API：只在 cfg(test) 里按路径
/// 编进本 crate 的测试模块。fixture 本身只依赖 std/tempfile/serde_json。
#[cfg(all(test, unix))]
#[allow(dead_code)] // Shared fixture: each test crate uses a different subset of fields.
#[path = "../../yi-agent-supervisors/src/refresh/describe/fixture.rs"]
mod refresh_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Several supervisors **do** share the process in production (the desktop
    /// app-server hosts one daemon per project), and these tests start real child
    /// processes. Running them in parallel would let one test's `exclusive` fixture
    /// directory disappear under another's reconcile pass, so they take turns.
    static TABLE: Mutex<()> = Mutex::new(());

    fn exclusive() -> std::sync::MutexGuard<'static, ()> {
        TABLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 一个假子进程：把 pid 写进 marker 后睡到被杀。与 supervisors 的测试同款，
    /// 免得这条测试依赖真实插件二进制。
    #[cfg(unix)]
    fn write_fake_child(dir: &Path, marker: &Path) -> PathBuf {
        let script = dir.join("child.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho $$ > {}\nsleep 30\n", marker.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    /// 就位一个"开关打开 + 清单指向假子进程"的项目目录。
    ///
    /// 开关落在**全局** `flags.json`（`Supervisor::desired_on` 只看这一层）：
    /// 项目层的 `preferences.json` 是插件自己写的，进程起停不再读它。
    /// 键必须是注册表里的名字——未注册的一律读成关。
    ///
    /// 返回 `(child, flags_path)`，后者供 [`serve_armed`] 注入。
    #[cfg(unix)]
    fn armed_project(workdir: &Path, marker: &Path) -> (PathBuf, PathBuf) {
        let child = write_fake_child(workdir, marker);
        let manifests = workdir.join(".yi-agent").join("supervisors");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(
            manifests.join("demo.json"),
            format!(
                r#"{{"name":"demo","command":"{}","args":[],"switch_key":"example_plugin_switch","restart_backoff_ms":50,"restart_backoff_max_ms":200,"query_socket":"{{state_dir}}/demo.sock"}}"#,
                child.display()
            ),
        )
        .unwrap();
        let flags = workdir.join("flags.json");
        std::fs::write(
            &flags,
            r#"{"version":1,"flags":{"example_plugin_switch":true}}"#,
        )
        .unwrap();
        (child, flags)
    }

    /// 起一个监督线程，注入测试自己的 `flags.json` 与 `dev` 构建类型。
    ///
    /// **两处注入都不可省**：测试二进制的 `build_kind()` 恒为 `release`，
    /// `release` 下任何 flag 都不生效；不注入 dev 就永远看不到子进程起来，
    /// 这些测试会静默变成"断言一条死路径"。
    #[cfg(unix)]
    fn serve_armed(workdir: &Path, flags: &Path) -> SuperviseHandle {
        // 不刷新清单：这里的"插件"是忽略 argv 的假脚本，把它当 `manifest`
        // 调会写出 marker（假阳性）并空等满超时。校准行为另有专门用例。
        serve_without_manifest_refresh(
            workdir,
            &scope_of(workdir),
            Some(flags.to_path_buf()),
            Some("dev"),
        )
    }

    /// 观测「子进程已就绪」这类异步事实的预算。**宽预算，不是期望值。**
    ///
    /// 这里的几个用例原先各自写死 3s。实测（2026-11-01，nextest 全量并发）它们
    /// 全部恰好在 3.03s 处失败：`nextest` 每测试一个进程，同一 crate 的 261 个
    /// 单元测试并发跑，被测的 daemon 线程几秒内根本拿不到调度。断言写的是
    /// 「子进程会被拉起」，固定 3s 却把「机器有多空」写了进去。20s 是 backstop：
    /// 正常情况毫秒级返回，只有真的永不成立才会走满。
    #[cfg(unix)]
    const SETTLE_BUDGET: Duration = Duration::from_secs(20);

    /// 观测「被测进程已按前置条件启动」的预算，只用于**前置条件**，不用于被测性质。
    ///
    /// 与 [`SETTLE_BUDGET`] 同一类问题、更极端的一档：`stopping/dropping_during_
    /// manifest_refresh_joins_promptly` 要先证明插件真的进了自述阶段，再去测
    /// 「停止能在 2s 内 join 回来」。前置条件要拉起一个 `python3` 子进程，而全量
    /// nextest 是每测试一进程 + 三个 crate 二进制并发，实测（2026-11-04）两个 crate
    /// 一起跑时恰好 20.03s 走满，单跑同一条只要 0.44s。失败信息会指向
    /// 「插件没进自述阶段」，与被测的停机语义无关。
    ///
    /// 不能用「宽一点」糊过去：把被测性质也放进同一个预算，就等于又按机器速度打分。
    /// 所以这里只放宽前置条件，`recv_timeout(2s)` 保持原样——停止必须立即生效，
    /// 那条断言本身就是被测属性。
    #[cfg(unix)]
    const SPAWN_BUDGET: Duration = Duration::from_secs(120);

    #[cfg(unix)]
    fn wait_for(path: &Path, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// 本项目的 runtime 目录：`serve` 拿它当监督线程的项目身份。
    fn scope_of(workdir: &Path) -> PathBuf {
        Layout::for_workdir(workdir).runtime_dir
    }

    /// 子进程是否还活着。`kill(pid, 0)` 只探存在性，不发信号。
    #[cfg(unix)]
    fn pids_alive(marker: &Path) -> bool {
        let Ok(raw) = std::fs::read_to_string(marker) else {
            return false;
        };
        let Ok(pid) = raw.trim().parse::<i32>() else {
            return false;
        };
        // SAFETY: signal 0 performs the permission/existence check only.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    #[cfg(unix)]
    fn a_served_project_starts_its_switched_on_child() {
        let _guard = exclusive();
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child.pid");
        let (_child, flags) = armed_project(dir.path(), &marker);

        let handle = serve_armed(dir.path(), &flags);
        assert!(handle.is_supervising());
        assert!(
            wait_for(&marker, SETTLE_BUDGET),
            "a switched-on manifest must have its child started"
        );
        handle.stop();
    }
    #[test]
    #[cfg(unix)]
    fn an_idle_handle_does_not_supervise() {
        let _guard = exclusive();
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child.pid");
        let (_child, _flags) = armed_project(dir.path(), &marker);

        let handle = idle();
        assert!(
            !handle.is_supervising(),
            "an idle handle must report that it supervises nothing"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !marker.exists(),
            "idle must not start anything: borrowing another daemon means not supervising"
        );
        handle.stop();
    }

    #[test]
    #[cfg(unix)]
    fn the_rule_supervises_only_what_this_process_started() {
        let _guard = exclusive();
        let owned_dir = tempfile::tempdir().unwrap();
        let owned_marker = owned_dir.path().join("child.pid");
        let (_owned_child, owned_flags) = armed_project(owned_dir.path(), &owned_marker);

        // 我起的 daemon → 我监督，子进程起来。
        let owned = serve_armed(owned_dir.path(), &owned_flags);
        assert!(owned.is_supervising());
        assert!(
            wait_for(&owned_marker, SETTLE_BUDGET),
            "the process that owns the daemon must supervise"
        );
        owned.stop();

        let borrowed_dir = tempfile::tempdir().unwrap();
        let borrowed_marker = borrowed_dir.path().join("child.pid");
        let (_borrowed_child, _borrowed_flags) =
            armed_project(borrowed_dir.path(), &borrowed_marker);

        // 借用的 daemon → 不监督，什么也不起（监督者应是那个真正拥有 daemon 的进程）。
        let borrowed =
            for_daemon_ownership(borrowed_dir.path(), &scope_of(borrowed_dir.path()), false);
        assert!(!borrowed.is_supervising());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !borrowed_marker.exists(),
            "borrowing another process's daemon must not start anything"
        );
        borrowed.stop();
    }

    #[test]
    #[cfg(unix)]
    fn dropping_the_handle_stops_supervision() {
        let _guard = exclusive();
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child.pid");
        let (_child, flags) = armed_project(dir.path(), &marker);

        {
            let handle = serve_armed(dir.path(), &flags);
            assert!(wait_for(&marker, SETTLE_BUDGET));
            assert!(pids_alive(&marker), "the supervised child must be running");
            drop(handle); // 不调用 stop()，只靠 Drop
        }

        // Drop 之后子进程必须已经不在：生命周期不依赖调用点的纪律。
        let deadline = Instant::now() + SETTLE_BUDGET;
        while Instant::now() < deadline && pids_alive(&marker) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !pids_alive(&marker),
            "dropping the handle must stop the supervised child"
        );
    }

    #[test]
    fn a_project_without_manifests_is_harmless() {
        let _guard = exclusive();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();

        let handle = serve(dir.path(), &scope_of(dir.path()));
        assert!(handle.is_supervising());
        std::thread::sleep(Duration::from_millis(150));
        handle.stop();
    }
    // -----------------------------------------------------------------------
    // 真实刷新入口的停机验收（Task 3）
    // -----------------------------------------------------------------------

    /// 自述已开始运行时的停止：必须在 2 秒 backstop 内 join 回来。
    ///
    /// 走真实 `serve_with_environment`（不是 `serve_without_manifest_refresh`），
    /// 所以这里检验的是生产接线，而不是某条测试专用捷径。
    #[cfg(unix)]
    fn assert_refresh_shutdown(use_drop: bool) {
        let _guard = exclusive();
        let fixture = super::refresh_fixture::PluginFixture::new();
        let a = fixture.plugin("a", "hang", 0, 0);
        let b = fixture.plugin("b", "small", 0, 0);
        let flags = fixture.arm_flags();
        let before = std::fs::read(&a.stored).unwrap();
        let scope = scope_of(fixture.workdir());
        let handle = serve_with_environment(fixture.workdir(), &scope, Some(flags), Some("dev"));
        // 先证明 child 真的进入了自述阶段，再要求停止——否则这条用例可能在
        // 「还没来得及卡住」就通过。
        assert!(
            wait_for(&a.manifest_marker, SPAWN_BUDGET),
            "the plugin must reach its manifest phase before we stop"
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let join = std::thread::spawn(move || {
            if use_drop {
                drop(handle);
            } else {
                handle.stop();
            }
            let _ = tx.send(());
        });
        let stopped = rx.recv_timeout(std::time::Duration::from_secs(2));
        if stopped.is_err() {
            // 失败分支不 join：fixture 目录消失是测试 child 自己的回收 backstop，
            // 不是产品取消的替代品。在这里无限等待只会让整条测试挂死。
            drop(fixture);
            panic!("stopping did not cancel a running manifest description");
        }
        join.join().unwrap();
        assert_eq!(
            std::fs::read(&a.stored).unwrap(),
            before,
            "a cancelled description must leave the stored manifest alone"
        );
        assert!(!b.manifest_marker.exists(), "later plugins must not start");
        assert!(!b.run_marker.exists());
    }

    #[test]
    #[cfg(unix)]
    fn stopping_during_manifest_refresh_joins_promptly() {
        assert_refresh_shutdown(false);
    }

    #[test]
    #[cfg(unix)]
    fn dropping_during_manifest_refresh_joins_promptly() {
        assert_refresh_shutdown(true);
    }

    /// 一个慢插件只该拖住它自己：生产 15 秒预算走完后，后面的插件正常起跑并可查询。
    #[test]
    #[cfg(unix)]
    fn a_slow_description_does_not_block_later_supervision() {
        let _guard = exclusive();
        let fixture = super::refresh_fixture::PluginFixture::new();
        let a = fixture.plugin("a", "hang", 0, 0);
        let b = fixture.plugin("b", "small", 0, 0);
        let flags = fixture.arm_flags();
        let a_before = std::fs::read(&a.stored).unwrap();
        let b_before = std::fs::read(&b.stored).unwrap();
        let scope = scope_of(fixture.workdir());
        // The shipped number is a separate fact from this test's budget: pin it so
        // tightening the clock below can never quietly move the production default.
        assert_eq!(
            yi_agent_supervisors::refresh::PRODUCTION_DESCRIBE_TIMEOUT,
            Duration::from_secs(15),
            "the production describe budget must stay 15s"
        );
        // A budget that is short enough to keep this test quick, but still expires:
        // the slow plugin has to run out of it before the second one starts. The
        // production 15 s made this test also grade how fast a plugin cold-starts
        // here -- under a full parallel run the *second* plugin's description was the
        // one that went over, and the failure said nothing about the ordering being
        // checked.
        //
        // 5 s, not less: this budget also pays for describing *b*, and the two
        // plugins share it. Measured on a loaded machine with the whole crate running
        // concurrently (2027-01-02, `cargo nextest run -p yi-agent-runtime`):
        // describing the `sh`-only second plugin took over 1 s, so a 1 s budget
        // failed this test 3/3 runs and 2 s failed it 1/2 -- both times with `b`'s
        // description timing out, not with the ordering being wrong. 5 s passes 2/2
        // full-suite runs and keeps the test at ~6 s (was ~30 s, the old budget spent
        // in full). Under *external* load (sibling cargo builds on the same box) a
        // 5 s budget was exceeded once in 12 runs, the same way the production 15 s
        // is calibrated -- see `PRODUCTION_DESCRIBE_TIMEOUT`.
        let handle = serve_with_manifest_budget(
            fixture.workdir(),
            &scope,
            Some(flags),
            Some("dev"),
            Duration::from_secs(5),
        );

        // Outer ceiling: the slow description must run out of its 5 s, plus room
        // for the second plugin's description and a reconcile pass.
        let outer = Instant::now() + Duration::from_secs(90);
        assert!(
            wait_for(&b.run_marker, Duration::from_secs(90)),
            "the later plugin must still be started after a slow description"
        );
        assert!(Instant::now() < outer);

        // b 的清单被正常刷新，a 的原字节不变。
        let b_after = std::fs::read(&b.stored).unwrap();
        assert_ne!(b_after, b_before, "b must have been refreshed");
        let parsed = yi_agent_supervisors::manifest::SupervisorManifest::parse(
            std::str::from_utf8(&b_after).unwrap(),
        )
        .expect("b's refreshed manifest parses");
        assert!(parsed.stop_when_disabled);
        assert_eq!(std::fs::read(&a.stored).unwrap(), a_before);

        // 必须真的可查询：连上去发一条请求，而不是只看 marker 存在。
        assert_eq!(
            probe_plugin(&b.query_socket),
            serde_json::json!({"ok": true}),
            "the route must answer a real request"
        );

        handle.stop();
    }

    /// 连到插件 socket 发一行请求，读回一行 JSON。
    #[cfg(unix)]
    fn probe_plugin(socket: &Path) -> serde_json::Value {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        // 先等 socket 出现再连：`run` verb 是「先写 run marker、再 bind」，两步之间
        // 有真实窗口，机器被压满时 connect 会先撞上 ENOENT（2027-01-02 全量并发下
        // 复现过一次）。这里只是宽 backstop，不改变断言——连上之后照样要真的答一句
        // `{"ok":true}`。
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match UnixStream::connect(socket) {
                Ok(stream) => break stream,
                Err(error) if Instant::now() >= deadline => {
                    panic!("connect to the plugin socket {socket:?}: {error}")
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(b"{\"method\":\"ping\"}\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).expect("the plugin answers JSON")
    }
}
