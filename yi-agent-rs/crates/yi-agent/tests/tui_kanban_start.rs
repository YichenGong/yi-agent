#![cfg(unix)]

//! `kanban-host` 生命周期的进程级回归:真二进制、真 socket、真 flock。
//!
//! # 这些测试在防什么
//!
//! `/kanban start` 在没有桌面端时拉起的是 `yi-agent kanban-host`:一个独立会话
//! 里的无头宿主,负责推进看板卡片。它的「该走了」判据全部来自文件锁,所以这些
//! 判据只有在**真进程**之间才有意义——单测里同一进程同时扮演 TUI、宿主和桌面端,
//! flock 的语义(按打开文件描述而非按进程)会让它永远绿。
//!
//! 三条退出路径各一个场景:
//!
//! 1. **最后一个 TUI 退出**(`tui-kanban.lease` 全放)→ 宿主停 daemon 并退出。
//!    多 TUI 共存时任何一个退出都不能中断卡片会话,所以要先验证「还剩一个就继续跑」。
//! 2. **看板被卸载**(`added.json` 消失)→ 宿主自行退出,不需要 TUI 配合。
//! 3. **桌面端上线**(`app-server.lock` 被占)→ 宿主排空让位:登记 resident、
//!    释放 `session-driver.lock`,自己退出但**不动** daemon。
//!
//! # 隔离:为什么用 `HOME` 而不是 `YI_AGENT_HOME`
//!
//! 实例根用 `HOME=<tempdir>` 隔离,于是 `paths::instance_home()` 解析到
//! `<tempdir>/.yi-agent`,而不是真实 `~/.yi-agent`。`YI_AGENT_RUNTIME_DIR` 单独
//! 钉到另一个 tempdir:`scope::default_runtime_directory` 会把 linked worktree
//! 解析回主检出,不设它就会和开发机共用 `session-driver.lock`。
//!
//! **不能**在这里设 `YI_AGENT_HOME`。看板 runner 的受管上下文判定
//! (`kanban-runner::managed::context_from_env`)把 `YI_AGENT_HOME` /
//! `YI_AGENT_PLUGIN_INSTANCE` / `YI_AGENT_PLUGIN_BINDING` 视作一组:只要出现
//! 其中一个而其余缺失,就按「半套受管上下文」拒绝启动。真实桌面端从不注入
//! `YI_AGENT_HOME`,runner 跑的是 standalone 分支;测试若只设 `YI_AGENT_HOME`,
//! 拉起的 runner 会立刻以 `YI_AGENT_PLUGIN_INSTANCE is not set` 退出,看板永远
//! 上不了线。所以这里照生产的方式跑:用 `HOME` 做实例隔离,并显式清掉宿主保留
//! 的三个受管变量,让 runner 走 standalone。
//!
//! # 清理
//!
//! 宿主会通过 `daemon::ensure_running` 拉起一个 `setsid` 的项目 daemon,它**故意**
//! 活得比宿主久。单靠杀子进程碰不到它,所以每个用例结束都向本用例
//! `<YI_AGENT_RUNTIME_DIR>` 下的 daemon socket 直接发一条 `Stop`(路径显式算出,
//! 不依赖测试进程自己的环境变量),停掉的只会是本用例自己起的那个。

#[path = "support/kanban_daemon.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use support::TestLayout;

use yi_agent_app_server::kanban_ops::{install_project, uninstall_project};
use yi_agent_store::flock;
use yi_agent_store::ipc::{IpcRequest, send_request};
use yi_agent_supervisors::query_client::{QueryError, query};

/// 等看板 socket 应答的预算。首次装配要建库、起 daemon、加载插件,冷启动实测
/// 数秒;满载机器上留足余量,但仍是**轮询**:一旦应答就立刻返回。
const ONLINE_BUDGET: Duration = Duration::from_secs(45);

/// 等宿主退出的预算。生命周期拍是 1s,退出后还要停 daemon(最长 10s),
/// 按「宿主进程消失」计时,不把 daemon 收尾算进去。满载时给足余量;轮询一旦
/// 观察到退出就立刻返回,绿灯不会等满。
const HOST_EXIT_BUDGET: Duration = Duration::from_secs(20);

/// 单次 `board/list` 的超时。与 TUI 客户端同值,够一次正常应答,又不会把
/// 「进程已经没了」拖成慢测试。
const QUERY_TIMEOUT: Duration = Duration::from_millis(1500);

/// 轮询间隔。10ms 与 `ChildGuard::wait_before` 一致,保证绿灯不会白等预算。
const POLL: Duration = Duration::from_millis(10);

// ---------------------------------------------------------------------------
// 布局与环境
// ---------------------------------------------------------------------------

/// 一个隔离项目:短根 tempdir、已 `git init` 的项目、以及指向它的两个 env。
struct Harness {
    layout: TestLayout,
    repo: PathBuf,
    /// `<layout.home>/.yi-agent`:子进程以 `HOME=<layout.home>` 解析到的实例根。
    home: PathBuf,
    runtime: PathBuf,
    /// 宿主子进程。`Drop` 负责 kill/wait 并停掉孤儿 daemon。
    host: Option<Child>,
}

impl Harness {
    fn new() -> Harness {
        let layout = TestLayout::new();
        let repo = layout.project.clone();
        // 宿主会把 project 交给 `canonicalize` 与 `git` 相关解析:没有提交的仓库
        // 在部分版本里连 `rev-parse --show-toplevel` 都不算工作树。空提交即可。
        run_git(&repo, &["init", "-q", "."]);
        run_git(
            &repo,
            &[
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "user.name=test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );

        // 子进程看到的是 `HOME=<layout.home>` 时的实例根,而不是我们传进去的
        // `YI_AGENT_HOME` 字符串。断言与清理都用这条解析后的路径。
        let home = yi_agent_store::scope::instance_home_from_env(None, Some(&layout.home))
            .expect("instance home resolves from the isolated HOME");
        std::fs::create_dir_all(&home).unwrap();

        // 空实例根会让项目 daemon 在**绑定 socket 之前**停在「模型未配置」:
        // 它先走引导流程,而不是先服务看板。这里写一份与 `subagent_real_e2e`
        // 同形的 fixture 清单——`api_url` 故意指向一个没人监听的端口,
        // 这些测试要的是「看板服务活着」,不是一次 LLM 应答。
        std::fs::write(
            home.join("models.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "models": [{
                    "name": "fixture",
                    "provider": "openai",
                    "api_url": "http://127.0.0.1:9",
                    "model": "gpt-4o",
                    "api_key": "test-key"
                }],
                "default_model": "fixture"
            }))
            .expect("serialise the fixture catalog"),
        )
        .expect("write the fixture catalog");
        std::fs::write(
            home.join("preferences.json"),
            br#"{"onboarding_dismissed":true}"#,
        )
        .expect("write the fixture preferences");

        let runtime = layout.runtime.clone();
        std::fs::create_dir_all(&runtime).unwrap();

        Harness {
            layout,
            repo,
            home,
            runtime,
            host: None,
        }
    }

    /// 装配看板:`added.json` + supervisor 清单。宿主靠 `is_added` 才不立刻退出。
    fn install(&self) {
        install_project(&self.repo, Path::new(env!("CARGO_BIN_EXE_yi-agent")))
            .expect("install the project kanban");
    }

    /// 取一把 TUI 共享租约。必须在 spawn 宿主**之前**调用:宿主的首拍若看不到
    /// 任何 TUI,会按 `AllTuisExited` 直接退出,测试就只是和一场竞速赛跑。
    fn tui_lease(&self) -> flock::FileLock {
        flock::acquire_shared(&flock::tui_kanban_lease_path(&self.runtime))
            .expect("acquire the TUI shared lease")
    }

    /// 拉起 `yi-agent kanban-host --project <repo>`。
    ///
    /// 环境**照生产**构造:继承父环境,把实例根隔离到 `HOME`,runtime 钉到
    /// `YI_AGENT_RUNTIME_DIR`,并清掉三个宿主保留变量——只要留下 `YI_AGENT_HOME`
    /// 而缺其它两个,看板 runner 就会拒绝启动(见文件头「隔离」)。
    fn spawn_host(&mut self) {
        debug_assert!(self.host.is_none(), "one host per harness");
        let mut command = Command::new(env!("CARGO_BIN_EXE_yi-agent"));
        command
            .args(["kanban-host", "--project"])
            .arg(&self.repo)
            .env("HOME", &self.layout.home)
            .env("YI_AGENT_RUNTIME_DIR", &self.runtime)
            // 显式清掉受管上下文:父进程(开发机 / 卡片会话)可能带着它们,
            // 半套保留变量会让 runner 判定为「宿主管了一半」而拒绝启动。
            .env_remove("YI_AGENT_HOME")
            .env_remove("YI_AGENT_INSTANCE_HOME")
            .env_remove("YI_AGENT_PLUGIN_INSTANCE")
            .env_remove("YI_AGENT_PLUGIN_BINDING")
            .env_remove("SUPERPOWERS_KANBAN_STATE_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.host = Some(command.spawn().expect("spawn kanban-host"));
    }

    /// 宿主进程是否还活着。`try_wait` 顺手回收僵尸,避免它挡住后续判断。
    fn host_alive(&mut self) -> bool {
        match self.host.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// 轮询到宿主退出(返回 `Some(status)`),或预算耗尽返回 `None`。
    ///
    /// 有界轮询而非 `sleep` 满预算:宿主通常在 1~2s 内就走完,绿灯不该等满。
    fn wait_host_exit(&mut self, budget: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + budget;
        let child = self.host.as_mut()?;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(error) => panic!("try_wait on kanban-host failed: {error}"),
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(POLL);
        }
    }

    /// 在 `window` 内持续观察宿主**没有**退出。
    ///
    /// 这是「证明它仍在跑」的负向等待:必须让至少一个生命周期拍发生才有意义。
    /// 但一旦观察到退出就立刻失败,并把 trace 打出来——不等满窗口。
    fn observe_still_running_for(&mut self, window: Duration) {
        let deadline = Instant::now() + window;
        loop {
            if !self.host_alive() {
                panic!(
                    "kanban-host exited before {window:?} elapsed, though a TUI lease was still held; host log:\n{}",
                    self.host_log()
                );
            }
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(POLL);
        }
    }

    /// 等下一位持有者能拿到 `session_driver.lock` 的排他锁(即宿主已释放)。
    fn wait_session_driver_released(&self, budget: Duration) -> bool {
        let path = self.session_driver_lock();
        let deadline = Instant::now() + budget;
        loop {
            if !flock::is_exclusive_held(&path).expect("probe session-driver.lock") {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }

    /// 等宿主**拿到** `session-driver.lock`(排他持有一段时间后,别的进程探到 held)。
    fn wait_session_driver_held(&self, budget: Duration) -> bool {
        let path = self.session_driver_lock();
        let deadline = Instant::now() + budget;
        loop {
            if flock::is_exclusive_held(&path).expect("probe session-driver.lock") {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }

    /// 等看板 query socket 能答 `board/list`。
    fn wait_board_online(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            if self.board_query().is_ok() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }

    /// 等看板 query socket 不再应答(进程已走、socket 已删或拒绝连接)。
    fn wait_board_offline(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            match self.board_query() {
                // 连不上 / 对端拒绝 = 已经下线。
                Err(QueryError::Connect { .. }) | Err(QueryError::Refused(_)) => return true,
                // 还在应答,或应答形态异常:继续等到预算耗尽。
                Ok(_) | Err(_) => {}
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }

    fn board_query(&self) -> Result<serde_json::Value, QueryError> {
        let socket = yi_agent_kanban_ipc::server::socket_path(&self.layout.state)
            .expect("the board socket path resolves for a short tempdir");
        query(&socket, "board/list", &serde_json::json!({}), QUERY_TIMEOUT)
    }

    fn app_server_lock(&self) -> PathBuf {
        flock::app_server_lock_path(&self.home)
    }

    fn session_driver_lock(&self) -> PathBuf {
        flock::session_driver_lock_path(&self.runtime)
    }

    /// 宿主日志:定位失败原因用。
    ///
    /// `tracing_init` 把 JSONL 写到 `<instance_home>/trace/session-*.jsonl`,
    /// 且宿主的 stdio 是 `/dev/null`——失败时这份文件是唯一线索。取最新那份。
    fn host_log(&self) -> String {
        let trace_dir = self.home.join("trace");
        let Ok(entries) = std::fs::read_dir(&trace_dir) else {
            return String::new();
        };
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            if newest.as_ref().is_none_or(|(seen, _)| modified > *seen) {
                newest = Some((modified, path));
            }
        }
        newest
            .and_then(|(_, path)| std::fs::read_to_string(path).ok())
            .unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut child) = self.host.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // 宿主拉起的项目 daemon 是 `setsid` 的孤儿,`kill` 子进程碰不到它。
        // 直接向本用例 runtime 下的 daemon socket 发 `Stop`:路径显式算出,
        // 不依赖测试进程自己的 `YI_AGENT_RUNTIME_DIR`(它不属于这个隔离实例),
        // 因此停掉的只会是本用例自己起的 daemon。
        let socket = yi_agent_store::scope::daemon_socket(&self.runtime, &self.home);
        let _ = send_request(&socket, IpcRequest::Stop);
    }
}

fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must be installed to run the kanban-host lifecycle tests");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

// ---------------------------------------------------------------------------
// 场景 1:多 TUI 共存 → 最后一个退出才收尾
// ---------------------------------------------------------------------------

/// 两个 TUI 各持一把共享租约。放掉一个之后宿主必须继续跑、看板继续在线(否则
/// 第二个窗口的卡片会话会被另一个窗口的关闭打断);两个都放掉,内核才让宿主的
/// `LOCK_EX` 探测成功,它才停 daemon 并退出。
#[test]
fn kanban_host_stays_alive_across_multiple_tui_leases_and_exits_when_last_drops() {
    let mut harness = Harness::new();
    harness.install();

    let lease_one = harness.tui_lease();
    let lease_two = harness.tui_lease();

    harness.spawn_host();
    assert!(
        harness.wait_board_online(ONLINE_BUDGET),
        "the board must come online while two TUI leases are held; host log:\n{}",
        harness.host_log()
    );

    drop(lease_one);
    // 第二个租约还在:宿主不该走。给足两拍生命周期的时间让它有机会犯错;
    // 一旦退出立刻失败,不等满窗口。
    harness.observe_still_running_for(Duration::from_secs(2));
    assert!(
        harness.board_query().is_ok(),
        "the board must stay online while one TUI still holds a lease; host log:\n{}",
        harness.host_log()
    );

    drop(lease_two);
    let status = harness.wait_host_exit(HOST_EXIT_BUDGET);
    assert!(
        status.is_some(),
        "the host must exit within {HOST_EXIT_BUDGET:?} once the last lease is released; host log:\n{}",
        harness.host_log()
    );
    assert!(
        harness.wait_board_offline(HOST_EXIT_BUDGET),
        "the board must go offline after the host exits; host log:\n{}",
        harness.host_log()
    );
}

// ---------------------------------------------------------------------------
// 场景 2:看板被卸载 → 宿主自行退出
// ---------------------------------------------------------------------------

/// `/kanban stop` 只删清单与 `added.json`。宿主下一拍就该发现「看板没了」并
/// 自己走掉,不需要 TUI 放租约——用户可能是在另一个窗口执行的停止。
#[test]
fn kanban_host_exits_when_uninstalled_via_added_json_removal() {
    let mut harness = Harness::new();
    harness.install();

    // 租约活到用例结束也不释放:退出必须由 `added.json` 消失驱动,而不是租约。
    let _lease = harness.tui_lease();

    harness.spawn_host();
    assert!(
        harness.wait_board_online(ONLINE_BUDGET),
        "the board must come online before it is uninstalled; host log:\n{}",
        harness.host_log()
    );

    uninstall_project(&harness.repo, None).expect("uninstall the project kanban");

    let status = harness.wait_host_exit(HOST_EXIT_BUDGET);
    assert!(
        status.is_some(),
        "the host must exit within {HOST_EXIT_BUDGET:?} after added.json is removed; host log:\n{}",
        harness.host_log()
    );
}

// ---------------------------------------------------------------------------
// 场景 3:桌面端上线 → 排空让位
// ---------------------------------------------------------------------------

/// 桌面端启动时持有 `app-server.lock`。宿主看到它就该让位:把项目写进
/// `resident-daemons.json`(桌面端靠它认出「这个项目要常驻驱动」),释放
/// `session-driver.lock`(桌面端下一拍才能接手),自己退出但**不杀** daemon
/// (看板服务零中断地交给桌面端)。
#[test]
fn kanban_host_yields_to_desktop_and_registers_resident() {
    let mut harness = Harness::new();
    harness.install();

    let _lease = harness.tui_lease();

    harness.spawn_host();
    assert!(
        harness.wait_board_online(ONLINE_BUDGET),
        "the board must come online before the desktop appears; host log:\n{}",
        harness.host_log()
    );
    assert!(
        harness.wait_session_driver_held(HOST_EXIT_BUDGET),
        "the host must hold session-driver.lock while it is the driver; host log:\n{}",
        harness.host_log()
    );

    // 模拟桌面端上线:排他持有 app-server.lock,活到用例结束。
    let desktop_lock = flock::try_acquire_exclusive(&harness.app_server_lock())
        .expect("probe app-server.lock")
        .expect("the desktop must be able to take app-server.lock");

    let status = harness.wait_host_exit(HOST_EXIT_BUDGET);
    assert!(
        status.is_some(),
        "the host must yield within {HOST_EXIT_BUDGET:?} once the desktop holds app-server.lock; host log:\n{}",
        harness.host_log()
    );

    assert!(
        yi_agent_store::resident::list(&harness.home).contains(&harness.repo),
        "yielding must register the project in resident-daemons.json; host log:\n{}",
        harness.host_log()
    );
    assert!(
        harness.wait_session_driver_released(HOST_EXIT_BUDGET),
        "the host must release session-driver.lock so the desktop can drive"
    );

    // 让位不是停止:daemon 与看板进程必须留在原地,桌面端才能无缝接手。
    assert!(
        harness.board_query().is_ok(),
        "the board must stay online after yielding; killing it would interrupt the handover"
    );

    drop(desktop_lock);
}
