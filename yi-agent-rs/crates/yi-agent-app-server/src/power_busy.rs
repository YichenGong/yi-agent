//! busy 的三路并集与独立采样任务。
//!
//! `busy` 由三个来源并起来，缺一个就会漏掉一整类活：
//!
//! (a) **本进程的会话**：`threads` 表里非 `Idle` 或有 `active_turn_id` 的；
//! (b) **项目 daemon 里的子 agent / 看板 / 定时任务**：它们不出现在 `threads`
//!     表里，只按 (a) 判会让「看板在后台推进卡片」被判成无活；
//! (c) **远端近期交互**：非 local 客户端在 5 分钟内发过请求。
//!
//! 两处实现约束（plan 偏差 1/2）：
//!
//! - (b) 读句柄必须用 `current_handle_no_touch()`。`current()` 会刷新
//!   `last_active`，每 10s 探一次等于让 `evict_idle_runtimes` 永不触发。
//! - (b) 是同步阻塞 IPC，**只能**在独立 task 里跑。主循环拿到的是上一拍的结果。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use yi_agent_power::clock::{Clock, Stamp};
use yi_agent_subagent::binding::RuntimeBinding;

use crate::protocol::ThreadStatus;
use crate::server::ProjectRuntimes;
use crate::session::ThreadSession;

/// 远端交互窗口的历史默认值，仅测试与文档引用。
///
/// **生产代码不再读它**：窗口由设置下发（`power.remote_touch_minutes` × 60），
/// 装配点见 `server.rs` 的 `PowerGuard::spawn` 与 `power_ticker` 分支。
/// 保留常量是为了让「默认语义没被悄悄改掉」有一条可断言的锚点——
/// 它与 `yi_agent_runtime::settings::POWER_REMOTE_TOUCH_MINUTES_DEFAULT`
/// 必须一致，由 `remote_touch_expires_after_five_minutes` 钉住。
#[cfg(test)]
const REMOTE_TOUCH_WINDOW: Duration = Duration::from_secs(5 * 60);

/// 保活策略的三个输入值，取自**同一份**设置。
///
/// 拆成三次读取会让主循环读到「新开关 + 旧宽限」，那一拍输入从未真实存在过。
/// 所以解析放在一个纯函数里，一次取一份 `Settings` 全部算完，调用方没有机会
/// 中途换版。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PowerInputs {
    pub(crate) enabled: bool,
    pub(crate) grace_secs: u64,
    pub(crate) remote_secs: u64,
}

/// 从一份设置里读出保活策略的三个输入。
pub(crate) fn power_inputs(settings: &yi_agent_runtime::settings::Settings) -> PowerInputs {
    let (grace_min, remote_min) = yi_agent_runtime::settings::power_windows_minutes(settings);
    PowerInputs {
        enabled: yi_agent_runtime::settings::prevent_idle_sleep_enabled(settings),
        grace_secs: grace_min * 60,
        remote_secs: remote_min * 60,
    }
}

/// 查 daemon 的回复截止时间。**必须**远小于 10s tick。
pub(crate) const DAEMON_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// 一轮 `daemon_sample` 覆盖**全部** binding 的总预算（P2-2）。
///
/// 单 binding 的上限仍是 `DAEMON_PROBE_TIMEOUT`（500ms），但已挂载项目多时
/// 逐个累加会拖慢 10s tick 与退出流程；超过总预算后立即返回已汇总结果。
pub(crate) const DAEMON_SAMPLE_BUDGET: Duration = Duration::from_millis(1000);

/// 一个任务状态是否意味着「会自己继续推进」。
///
/// 口径是「**非终态 且 非 `queued`/`paused`**」，落在数据上就是只保留
/// `running` / `waiting_for_*`。
///
/// **不要手抄终态清单**：`yi_agent_store::repository` 的 `TERMINAL_TASK_STATES`
/// 与 `yi_agent_core::subagent::task::TaskState::is_terminal` 是那份权威清单，
/// 且两者被 `prune_treats_only_terminal_states_as_finished` 钉住一致。这里按
/// **白名单**写（只认四个在推进的状态），于是未知新状态自动落到「不算」——这正是
/// 想要的方向：判错的代价是睡了一觉（醒来可续），反过来是整夜不睡且无人察觉。
pub(crate) fn state_counts_as_busy(state: &str) -> bool {
    matches!(
        state,
        "running" | "waiting_for_resource" | "waiting_for_permission" | "waiting_for_children"
    )
}

/// (a) 本进程会话：与 `driver_tick` 的 idle 快照同一口径，只取反。
///
/// 判据是「非 `Idle`」而不是「`Running`」：`AwaitingApproval` 也算有活——
/// 那一刻 turn 没结束、上下文都在，机器睡了用户回来点批准，这条 turn 已经随
/// 睡眠死掉了。`active_turn_id.is_some()` 与它并列，覆盖「turn 已挂上但状态还
/// 没切成 Running」的短暂窗口。
///
/// 第三条来源是**会话托管的后台进程**：进程显式请求了 `prevent_idle_sleep`、
/// 且仍在 `Starting`/`Running`/`Ready` 时，即使该会话 `Idle`、没有活跃 turn，
/// 也算有活（有限的后台工作在跑，机器不该在这时睡）。它只是本函数的内部新增
/// 一路，调用方签名与「三路 busy」的语义都不变；主循环仍是 10 秒采样一次，
/// 最后一路 busy 消失后的宽限从**观察到终态**那拍开始算。
///
/// 锁边界：状态锁在 `any` 的每个元素内即取即放，绝不跨到 `has_sleep_...`
/// 的进程表遍历（两者是不同的锁，嵌套会引入不必要的耦合）。
pub(crate) fn local_busy(threads: &HashMap<String, ThreadSession>) -> bool {
    threads.values().any(|session| {
        if session.active_turn_id.is_some() {
            return true;
        }
        // 先算成 `bool` 再比较：写成 `!matches!(*status.lock()... , Idle) || ...`
        // 时，锁 guard 作为操作数的临时值会活到**整条语句**结束，于是下面那次
        // 进程表遍历仍持着状态锁——正是上面说的嵌套。显式作用域让 guard 在这里
        // 结束。
        let status_busy = {
            let status = session
                .status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            !matches!(*status, ThreadStatus::Idle)
        };
        status_busy || session.process_manager.has_sleep_preventing_processes()
    })
}

/// (c) 远端近期交互。
///
/// 时间戳必须走 `clock` 的睡眠感知时钟：睡 8 小时后 `since()` 就是 8 小时，
/// 远超窗口，`remote_touch` 自动失效。**不能**用 `Instant::now()`——那只前进
/// 几分钟，会让一条早已失效的交互记录继续算作「刚刚有过交互」，使保活窗口
/// 形同虚设。
///
/// `window` 由设置下发（`power.remote_touch_minutes` × 60），生产路径上
/// 没有任何硬编码窗口；`REMOTE_TOUCH_WINDOW` 只剩测试引用。
pub(crate) fn remote_touch_busy(
    last_remote_touch: Option<Stamp>,
    clock: &dyn Clock,
    window: Duration,
) -> bool {
    last_remote_touch.is_some_and(|stamp| clock.since(stamp) < window)
}

/// 一次 daemon 采样的汇总结果：防休眠用的 `busy` 与侧栏展示用的 `running_subagents`
/// 共享同一轮 `ListTaskSummaries` IPC，不增加额外往返。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DaemonSample {
    pub(crate) busy: bool,
    pub(crate) running_subagents: usize,
}

/// 统计严格处于 `running` 态的非 root 子任务数。
///
/// 与主会话的 `countRunningSessions` 同一口径：只数正在干活的，不数
/// `waiting_for_*`、`queued`、`paused` 或终态。
pub(crate) fn count_running_subagents(tasks: &[yi_agent_store::ipc::IpcTaskSummary]) -> usize {
    tasks
        .iter()
        .filter(|task| !task.is_root && task.state == "running")
        .count()
}

/// (b) 项目 daemon 里是否有在推进的任务，并顺带统计运行中的 subagent。
///
/// **同步阻塞**，**每个已挂载项目**最长 `DAEMON_PROBE_TIMEOUT`（遍历全部 binding，
/// 不短路）；只能从 `spawn_blocking` 调。
/// 任一项目有 running 类任务即 `busy = true`。
///
/// 已知盲区（刻意）：`runtimes` 只含**已挂载过**的项目。看板在某个用户从没在
/// 本进程打开过的项目上推卡片时查不到——那种情况下判成「无活」让机器睡是正确
/// 行为；为覆盖率去扫磁盘上所有 `runtime.sock` 会把 10s tick 撑坏。
pub(crate) fn daemon_sample(runtimes: &ProjectRuntimes) -> DaemonSample {
    // 先取快照再放锁：不能在持锁期间做 IPC。
    let bindings: Vec<Arc<RuntimeBinding>> = runtimes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .filter_map(|entry| entry.as_ref().ok().cloned())
        .collect();

    // 遍历**全部** binding，不再短路：`running_subagents` 要跨所有已挂载项目求和。
    // 但同一 git 仓库的多个 linked worktree（或设置了 `YI_AGENT_RUNTIME_DIR` 时）
    // 会在 `runtimes` 里占多个键，却共享同一个 daemon socket；按 `socket_path` 去重，
    // 确保每个 daemon 每轮只查一次、不重复累加同一批 subagent。
    let mut sample = DaemonSample::default();
    let mut seen_sockets: HashSet<PathBuf> = HashSet::new();
    let budget_deadline = Instant::now() + DAEMON_SAMPLE_BUDGET;
    for binding in &bindings {
        // 总预算：超时即停手并返回已汇总的结果，剩余 binding 下一拍再说。
        // 单个 binding 的超时也按剩余预算收紧，最后一跳不会越过总上限。
        let remaining = budget_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let timeout = DAEMON_PROBE_TIMEOUT.min(remaining);
        // 关键：`current_handle_no_touch` 而不是 `current()`。
        let Ok(handle) = binding.current_handle_no_touch() else {
            continue;
        };
        if !seen_sockets.insert(handle.socket_path.clone()) {
            continue;
        }
        // `send_bounded` 而不是 `list_tasks`：`list_tasks` 走 `reply_budget`
        // （默认 30s），会把每个项目的探测从 500ms 拖成几十秒。探测必须保留
        // 自己的 500ms 上界，所以用带显式预算的原始发送。
        let response = yi_agent_store::ipc::DaemonClient::with_socket(handle.socket_path.clone())
            .send_bounded(
                yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                    session_id: None,
                    active_only: true,
                    thread_id: None,
                },
                timeout,
            );
        if let Ok(yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks }) = response {
            // `active_only: true` 的 SQL 口径比我们需要的宽：它只排除
            // completed/completed_no_changes/failed/cancelled，仍会返回
            // blocked/stalled/timed_out/budget_exhausted/recovery_required
            // 这些「已经停下、要人介入才会动」的状态。busy 必须再过滤一遍。
            if tasks.iter().any(|task| state_counts_as_busy(&task.state)) {
                sample.busy = true;
            }
            sample.running_subagents = sample
                .running_subagents
                .saturating_add(count_running_subagents(&tasks));
        }
        // daemon 不在 / 超时 / 拒绝：上面 `if let Ok(..)` 不成立，本拍跳过该项目
        // （宁可睡），不 panic，也不因为探测而拉起 daemon。
    }
    sample
}

/// busy 的薄包装：只关心防休眠的既有调用点与测试无需感知采样结构。
///
/// 生产路径已改走 `daemon_sample`（`BusySampler::spawn`），本包装现在只被测试
/// （本模块与 `server::evict_idle_tests`）引用，故 `#[cfg(test)]` 以免在非测试
/// 构建里触发 dead-code。
#[cfg(test)]
pub(crate) fn daemon_busy(runtimes: &ProjectRuntimes) -> bool {
    daemon_sample(runtimes).busy
}

/// 独立采样任务：把 `(b)` 从主循环里摘出去。
///
/// 主循环每拍只读最新值，取不到就沿用上一拍。这样最坏情况是「busy 晚一拍」，
/// 而不是「主循环卡 500ms」。同一轮采样还顺带统计 `running_subagents`，变化时
/// 经 `tokio::sync::watch` 唤醒一个轻量 async pump（Task 2 消费）。
pub(crate) struct BusySampler {
    latest: Arc<StdMutex<DaemonSample>>,
    running_tx: tokio::sync::watch::Sender<usize>,
    stop: Arc<AtomicBool>,
}

impl BusySampler {
    /// 启动采样任务。`runtimes` 是共享表，任务自己 clone 一份 `Arc`。
    pub(crate) fn spawn(runtimes: ProjectRuntimes) -> Self {
        let latest = Arc::new(StdMutex::new(DaemonSample::default()));
        let (running_tx, _rx) = tokio::sync::watch::channel(0usize);
        let stop = Arc::new(AtomicBool::new(false));
        let writer = Arc::clone(&latest);
        let tx = running_tx.clone();
        let stop_flag = Arc::clone(&stop);
        // `spawn_blocking` 里用 `std::thread::sleep` 而不是 `tokio::time::sleep`：
        // 那是阻塞线程池，用 async sleep 会白占一个 worker。
        tokio::task::spawn_blocking(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                let sample = daemon_sample(&runtimes);
                *writer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = sample;
                // 高频抖动自动合并到最新值：值没变就不唤醒（`send_if_modified`）。
                tx.send_if_modified(|current| {
                    if *current == sample.running_subagents {
                        false
                    } else {
                        *current = sample.running_subagents;
                        true
                    }
                });
                std::thread::sleep(DAEMON_PROBE_TIMEOUT);
            }
        });
        Self {
            latest,
            running_tx,
            stop,
        }
    }

    /// 非阻塞读取：永远返回上一拍的值，绝不等待。
    pub(crate) fn latest(&self) -> bool {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .busy
    }

    /// 非阻塞读取上一拍的全局运行中 subagent 数。
    pub(crate) fn running_subagents(&self) -> usize {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running_subagents
    }

    /// 订阅 `running_subagents` 变化。调用方（Task 2 的 pump）在 `changed()` 上
    /// 醒来后 `borrow_and_update()` 取最新值。
    pub(crate) fn subscribe_running_subagents(&self) -> tokio::sync::watch::Receiver<usize> {
        self.running_tx.subscribe()
    }
}

impl Drop for BusySampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 保活三参数：同一快照 ----

    /// The three values must come from one `Settings`, never three reads.
    ///
    /// Reading them separately lets a save land in between, and the tick then runs
    /// on "new switch + old window" -- a combination that never existed in any
    /// file. A pure function over one snapshot makes that impossible by shape.
    #[test]
    fn the_three_power_inputs_come_from_one_settings_snapshot() {
        let mut settings = yi_agent_runtime::settings::Settings::default();
        settings.power.prevent_idle_sleep = Some("false".into());
        settings.power.idle_grace_minutes = Some(5);
        settings.power.remote_touch_minutes = Some(2);
        let inputs = power_inputs(&settings);
        assert_eq!(
            inputs,
            PowerInputs {
                enabled: false,
                grace_secs: 300,
                remote_secs: 120,
            }
        );
    }

    /// Defaults must still apply when the keys are absent: the whole point of
    /// "live" is that an untouched file behaves exactly as before.
    #[test]
    fn absent_power_keys_fall_back_to_the_documented_defaults() {
        let settings = yi_agent_runtime::settings::Settings::default();
        let inputs = power_inputs(&settings);
        assert!(inputs.enabled, "sleep prevention defaults to on");
        assert_eq!(
            inputs.grace_secs,
            yi_agent_runtime::settings::POWER_IDLE_GRACE_MINUTES_DEFAULT * 60
        );
        assert_eq!(
            inputs.remote_secs,
            yi_agent_runtime::settings::POWER_REMOTE_TOUCH_MINUTES_DEFAULT * 60
        );
    }

    // ---- Task 8 Step 3：纯函数口径（6 条） ----

    #[test]
    fn running_and_waiting_tasks_count_as_busy() {
        for state in [
            "running",
            "waiting_for_resource",
            "waiting_for_permission",
            "waiting_for_children",
        ] {
            assert!(state_counts_as_busy(state), "{state} is work in progress");
        }
    }

    /// 回归哨兵：排队而已，睡着后醒来照跑，不丢进度。
    #[test]
    fn queued_and_paused_do_not_count_as_busy() {
        assert!(!state_counts_as_busy("queued"));
        assert!(!state_counts_as_busy("paused"));
    }

    /// 回归哨兵：`blocked` 是「阻塞等人」，可以让机器无限期不睡。
    #[test]
    fn terminal_and_blocked_states_do_not_count_as_busy() {
        for state in [
            "completed",
            "completed_no_changes",
            "blocked",
            "stalled",
            "timed_out",
            "budget_exhausted",
            "failed",
            "cancelled",
            "recovery_required",
            "recovery_gated",
            "recovery_attested",
        ] {
            assert!(
                !state_counts_as_busy(state),
                "{state} must not keep the machine awake"
            );
        }
    }

    /// 新增状态默认按「不算」处理——偏向允许睡眠。判错代价只是睡一觉。
    #[test]
    fn an_unknown_state_does_not_count_as_busy() {
        assert!(!state_counts_as_busy("some_future_state"));
    }

    #[test]
    fn remote_touch_expires_after_five_minutes() {
        assert_eq!(REMOTE_TOUCH_WINDOW, Duration::from_secs(300));
        // 与 runtime 侧的默认值同源：两处各自定义（crate 之间无依赖），
        // 这条断言防止它们各自漂移。
        assert_eq!(
            REMOTE_TOUCH_WINDOW.as_secs(),
            yi_agent_runtime::settings::POWER_REMOTE_TOUCH_MINUTES_DEFAULT * 60,
            "the power_busy fallback and the settings default must agree"
        );
    }

    /// 探测超时必须远小于 10s tick。
    #[test]
    fn the_daemon_probe_timeout_is_far_below_the_tick() {
        assert!(DAEMON_PROBE_TIMEOUT <= Duration::from_millis(500));
    }

    // ---- Task 8 Step 6：静默 daemon 不阻塞（1 条） ----

    /// 一个「收下请求但永不回复」的 daemon 不让探测卡住超过超时。
    /// 这条是本功能对主循环的唯一硬承诺。
    #[test]
    #[cfg(unix)]
    fn a_silent_daemon_costs_at_most_the_probe_timeout() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // 收下请求但一个字都不回。
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                std::thread::sleep(Duration::from_secs(5));
            }
        });

        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        let binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
            socket_path: socket,
            workspace_root: dir.path().to_path_buf(),
            session_id: String::new(),
            task_id: String::new(),
            capability: String::new(),
        });
        runtimes
            .lock()
            .unwrap()
            .insert(dir.path().to_path_buf(), Ok(binding));

        let started = std::time::Instant::now();
        assert!(
            !daemon_busy(&runtimes),
            "a silent daemon must not count as busy"
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "probe must be bounded by its 500ms timeout, took {elapsed:?}"
        );
        let _ = server.join();
    }

    // ---- 全部 binding 的总采样预算（P2-2） --------------------------------

    /// 一组「收下请求但永不回复」的假 daemon：每个连接只读请求、绝不回帧，
    /// 让客户端的读超时成为唯一出路。用于测量总预算是否提前截断遍历。
    #[cfg(unix)]
    struct SilentDaemons {
        hits: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
        threads: Vec<std::thread::JoinHandle<()>>,
    }

    #[cfg(unix)]
    impl SilentDaemons {
        fn spawn(sockets: &[PathBuf]) -> Self {
            use std::io::Read;
            use std::os::unix::net::UnixListener;

            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let mut threads = Vec::new();
            for socket in sockets {
                let listener = UnixListener::bind(socket).unwrap();
                listener.set_nonblocking(true).unwrap();
                let hits = Arc::clone(&hits);
                let stop = Arc::clone(&stop);
                threads.push(std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                hits.fetch_add(1, Ordering::Relaxed);
                                stream.set_nonblocking(false).unwrap();
                                let conn_stop = Arc::clone(&stop);
                                let _ = std::thread::Builder::new()
                                    .name("silent-daemon-conn".to_string())
                                    .spawn(move || {
                                        let mut stream = stream;
                                        let mut buf = [0u8; 1024];
                                        let _ = stream.read(&mut buf);
                                        // 收下请求后既不回帧也不关连接：客户端只能等到读超时。
                                        while !conn_stop.load(Ordering::Relaxed) {
                                            std::thread::sleep(Duration::from_millis(20));
                                        }
                                        drop(stream);
                                    });
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break,
                        }
                    }
                }));
            }
            Self {
                hits,
                stop,
                threads,
            }
        }
    }

    #[cfg(unix)]
    impl Drop for SilentDaemons {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            for handle in self.threads.drain(..) {
                let _ = handle.join();
            }
        }
    }

    /// 总预算 1000ms：一批静默 daemon 里，超预算后剩余的 binding 必须被跳过。
    ///
    /// 旧实现每个 binding 各花 500ms（6 个 ≈ 3s、全部被探测）；新实现到
    /// 1000ms 就停手（命中数 < 6，耗时 ~1s）。两条判据分别钉住「不再发起
    /// 剩余探测」与「整体不拖慢 10s tick」。
    #[test]
    #[cfg(unix)]
    fn daemon_sample_stops_probing_remaining_bindings_once_the_total_budget_is_exhausted() {
        assert_eq!(
            DAEMON_SAMPLE_BUDGET,
            Duration::from_millis(1000),
            "the total sampling budget is fixed at 1000ms"
        );

        let dir = tempfile::TempDir::new().unwrap();
        let sockets: Vec<PathBuf> = (0..6)
            .map(|i| dir.path().join(format!("silent-{i}.sock")))
            .collect();
        let daemons = SilentDaemons::spawn(&sockets);

        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        {
            let mut guard = runtimes.lock().unwrap();
            for (i, socket) in sockets.iter().enumerate() {
                let ws = dir.path().join(format!("ws-{i}"));
                let binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: socket.clone(),
                    workspace_root: ws.clone(),
                    session_id: String::new(),
                    task_id: String::new(),
                    capability: String::new(),
                });
                guard.insert(ws, Ok(binding));
            }
        }

        let started = std::time::Instant::now();
        let sample = daemon_sample(&runtimes);
        let elapsed = started.elapsed();

        assert!(!sample.busy, "silent daemons never prove busy");
        let hits = daemons.hits.load(Ordering::Relaxed);
        assert!(
            hits < sockets.len(),
            "once the 1000ms budget is exhausted the remaining bindings must be skipped \
             (probed {hits} of {})",
            sockets.len()
        );
        assert!(
            elapsed < Duration::from_millis(2000),
            "daemon_sample must stop at the 1000ms budget, took {elapsed:?}"
        );
    }

    // ---- Task: running subagents 口径（严格 `running`、仅非 root） ----

    fn summary_fixture(is_root: bool, state: &str) -> yi_agent_store::ipc::IpcTaskSummary {
        yi_agent_store::ipc::IpcTaskSummary {
            task_id: format!("task-{is_root}-{state}"),
            state: state.into(),
            is_root,
            parent_task_id: (!is_root).then(|| "root".into()),
            thread_id: Some("t1".into()),
            usage: Default::default(),
            role: "execution".into(),
            container_activity: "unknown".into(),
            historical_execution_state: None,
            objective: None,
            subagent_role: None,
            model: None,
            last_step: None,
        }
    }

    #[test]
    fn count_running_subagents_counts_only_non_root_running_tasks() {
        let tasks = vec![
            summary_fixture(true, "running"),
            summary_fixture(false, "running"),
            summary_fixture(false, "running"),
            summary_fixture(false, "waiting_for_permission"),
            summary_fixture(false, "waiting_for_children"),
            summary_fixture(false, "waiting_for_resource"),
            summary_fixture(false, "queued"),
            summary_fixture(false, "paused"),
            summary_fixture(false, "completed"),
            summary_fixture(false, "failed"),
        ];
        assert_eq!(count_running_subagents(&tasks), 2);
    }

    #[test]
    fn count_running_subagents_returns_zero_for_empty_or_root_only() {
        assert_eq!(count_running_subagents(&[]), 0);
        assert_eq!(
            count_running_subagents(&[summary_fixture(true, "running")]),
            0
        );
    }

    /// 造一个只回一帧 `TaskSummaries` 的假 daemon，监听在 `socket`。
    ///
    /// 复用 `send_request_with_version_timeout` 的线格式：读出请求帧、按同一
    /// `request_id` 回一帧 `ResponseEnvelope`。这样 `daemon_sample` 走的是与生产
    /// 完全相同的 IPC 往返，测的是真实聚合路径而不是替身。
    #[cfg(unix)]
    fn spawn_summaries_daemon(
        socket: std::path::PathBuf,
        tasks: Vec<yi_agent_store::ipc::IpcTaskSummary>,
    ) -> std::thread::JoinHandle<()> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let request: yi_agent_store::ipc::RequestEnvelope =
                serde_json::from_str(line.trim_end()).expect("request frame must parse");
            let response = yi_agent_store::ipc::ResponseEnvelope {
                protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                request_id: request.request_id,
                event_id: None,
                event: None,
                result: yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks },
            };
            let mut stream = stream;
            let _ = writeln!(
                stream,
                "{}",
                serde_json::to_string(&response).expect("response frame must serialize")
            );
            let _ = stream.flush();
        })
    }

    /// spec §6：多项目 daemon 汇总——`running_subagents` 跨项目求和，
    /// `busy` 仍只在任一项目有推进类任务时为真。
    #[test]
    #[cfg(unix)]
    fn daemon_sample_sums_running_subagents_across_projects() {
        let dir = tempfile::TempDir::new().unwrap();

        // 项目 A：空闲，但有一个 running subagent（父会话已不在 running）。
        let socket_a = dir.path().join("a.sock");
        let daemon_a = spawn_summaries_daemon(
            socket_a.clone(),
            vec![
                summary_fixture(true, "waiting_for_permission"),
                summary_fixture(false, "running"),
            ],
        );

        // 项目 B：running 主会话 + 一个 running subagent + 一个 queued subagent
        // ——后者不计入，证明口径严格。
        let socket_b = dir.path().join("b.sock");
        let daemon_b = spawn_summaries_daemon(
            socket_b.clone(),
            vec![
                summary_fixture(true, "running"),
                summary_fixture(false, "running"),
                summary_fixture(false, "queued"),
            ],
        );

        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        for (i, socket) in [socket_a, socket_b].into_iter().enumerate() {
            let binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                socket_path: socket,
                workspace_root: dir.path().join(format!("ws-{i}")),
                session_id: String::new(),
                task_id: String::new(),
                capability: String::new(),
            });
            runtimes
                .lock()
                .unwrap()
                .insert(dir.path().join(format!("ws-{i}")), Ok(binding));
        }

        let sample = daemon_sample(&runtimes);
        // A 贡献 1 + B 贡献 1；root 与 queued 都不计。
        assert_eq!(sample.running_subagents, 2);
        // A 有 waiting_for_permission、B 主会话 running —— busy 仍按既有语义为真。
        assert!(sample.busy);

        let _ = daemon_a.join();
        let _ = daemon_b.join();
    }

    /// 造一个可连续受理多次 `ListTaskSummaries` 的假 daemon，并统计收到的请求次数。
    ///
    /// 受理线程按非阻塞轮询配合停止标志退出，避免测试在去重后只连一次时卡死在 `accept()`。
    #[cfg(unix)]
    fn spawn_counting_summaries_daemon(
        socket: std::path::PathBuf,
        tasks: Vec<yi_agent_store::ipc::IpcTaskSummary>,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<AtomicBool>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let hits_bg = Arc::clone(&hits);
        let stop_bg = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        hits_bg.fetch_add(1, Ordering::Relaxed);
                        stream.set_nonblocking(false).unwrap();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() {
                            continue;
                        }
                        let request: yi_agent_store::ipc::RequestEnvelope =
                            serde_json::from_str(line.trim_end())
                                .expect("request frame must parse");
                        let response = yi_agent_store::ipc::ResponseEnvelope {
                            protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                            request_id: request.request_id,
                            event_id: None,
                            event: None,
                            result: yi_agent_store::ipc::IpcResponse::TaskSummaries {
                                tasks: tasks.clone(),
                            },
                        };
                        let mut stream = stream;
                        let _ = writeln!(
                            stream,
                            "{}",
                            serde_json::to_string(&response)
                                .expect("response frame must serialize")
                        );
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        (hits, stop, handle)
    }

    /// 多个 worktree 共享同一个 daemon socket 时，`daemon_sample` 只能查一次、算一次，
    /// 不能把同一批运行中的 subagent 按 worktree 数量重复累加。
    #[test]
    #[cfg(unix)]
    fn daemon_sample_deduplicates_bindings_sharing_a_socket() {
        let dir = tempfile::TempDir::new().unwrap();

        // 共享 daemon（模拟主仓库 + 2 个 linked worktree 共用同一个 runtime.sock）：
        // 1 个 root + 2 个 running subagent。
        let shared_socket = dir.path().join("shared.sock");
        let (shared_hits, shared_stop, shared_daemon) = spawn_counting_summaries_daemon(
            shared_socket.clone(),
            vec![
                summary_fixture(true, "running"),
                summary_fixture(false, "running"),
                summary_fixture(false, "running"),
            ],
        );

        // 独立项目 daemon：1 个 running subagent，验证跨项目求和不受影响。
        let other_socket = dir.path().join("other.sock");
        let other_daemon = spawn_summaries_daemon(
            other_socket.clone(),
            vec![summary_fixture(false, "running")],
        );

        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        {
            let mut guard = runtimes.lock().unwrap();
            for name in ["main-repo", "wt-1", "wt-2"] {
                let ws = dir.path().join(name);
                let binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: shared_socket.clone(),
                    workspace_root: ws.clone(),
                    session_id: String::new(),
                    task_id: String::new(),
                    capability: String::new(),
                });
                guard.insert(ws, Ok(binding));
            }
            let other_ws = dir.path().join("other-repo");
            let other_binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                socket_path: other_socket,
                workspace_root: other_ws.clone(),
                session_id: String::new(),
                task_id: String::new(),
                capability: String::new(),
            });
            guard.insert(other_ws, Ok(other_binding));
        }

        let sample = daemon_sample(&runtimes);
        shared_stop.store(true, Ordering::Relaxed);
        let _ = shared_daemon.join();
        let _ = other_daemon.join();

        assert_eq!(
            sample.running_subagents, 3,
            "shared daemon must be counted once (2) plus other daemon (1)"
        );
        assert!(sample.busy);
        assert_eq!(
            shared_hits.load(Ordering::Relaxed),
            1,
            "shared daemon socket must be probed only once per sample"
        );
    }

    /// B5/B6：会话完全空闲，但它在托管一个显式请求防休眠的有限后台工作。
    ///
    /// 基线旧 `local_busy` 只读 `active_turn_id` / `status`，这里必然返回 `false`，
    /// 于是「turn 已结束、后台还在跑」时机器会照睡。
    ///
    /// 判据刻意先用 `has_sleep_preventing_processes()`（manager 自己的谓词），
    /// 只断言 `local_busy` 与它一致，避免测试自己复刻一遍状态机。
    #[tokio::test]
    async fn sleep_hardening_idle_session_with_background_work_is_busy() {
        let dir = tempfile::TempDir::new().unwrap();
        let gate = dir.path().join("done");
        let session = session(ThreadStatus::Idle, None);
        assert!(
            session.active_turn_id.is_none()
                && *session.status.lock().unwrap() == ThreadStatus::Idle,
            "precondition: the session itself looks completely idle"
        );

        // 在**这个会话自己的** manager 上起门闩进程（与生产同一实例）。
        let mut opts = yi_agent_tools::ProcessStartOptions {
            command: "printf READY; while [ ! -e \"$DONE\" ]; do sleep 0.02; done".into(),
            name: Some("gated".into()),
            cwd: None,
            env: Default::default(),
            on_exit: Default::default(),
            ready_pattern: Some("READY".into()),
            ready_timeout_sec: Some(5),
            prevent_idle_sleep: true,
        };
        opts.env.insert("DONE".into(), gate.display().to_string());
        let started = session.process_manager.start(opts).await.unwrap();
        assert!(started.ready && started.prevent_idle_sleep);

        let manager = Arc::clone(&session.process_manager);
        let thread_id = session.thread_id.clone();
        let threads = HashMap::from([(thread_id.clone(), session)]);

        assert!(
            manager.has_sleep_preventing_processes(),
            "precondition: the opted-in gated process is active"
        );
        assert!(
            local_busy(&threads),
            "an idle session hosting opted-in background work must still be busy"
        );

        // 放行并**有界**等待 manager 进入终态：宽限必须从观察到终态之后才起算。
        std::fs::write(&gate, b"go").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while manager.has_sleep_preventing_processes() {
            assert!(
                std::time::Instant::now() < deadline,
                "the gated process must reach a terminal state after the gate is written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !local_busy(&threads),
            "once the last opted-in process is terminal the session is idle again"
        );

        // B8：移除该会话后不再聚合它。
        let mut threads = threads;
        threads.remove(&thread_id);
        assert!(
            !local_busy(&threads),
            "a removed session aggregates nothing"
        );

        manager.shutdown().await.unwrap();
    }

    /// B5 对照：没有显式意图的常驻进程不能把空闲会话变成忙。
    #[tokio::test]
    async fn sleep_hardening_idle_session_with_opted_out_work_is_not_busy() {
        let session = session(ThreadStatus::Idle, None);
        let started = session
            .process_manager
            .start(yi_agent_tools::ProcessStartOptions {
                command: "sleep 30".into(),
                name: Some("resident".into()),
                cwd: None,
                env: Default::default(),
                on_exit: Default::default(),
                ready_pattern: None,
                ready_timeout_sec: None,
                prevent_idle_sleep: false,
            })
            .await
            .unwrap();
        assert!(!started.prevent_idle_sleep);

        let manager = Arc::clone(&session.process_manager);
        let threads = HashMap::from([(session.thread_id.clone(), session)]);
        assert!(
            !local_busy(&threads),
            "an opted-out background process must not keep the machine awake"
        );
        manager.shutdown().await.unwrap();
    }

    // ---- Task 9 Step 6：local_busy 与 remote_touch_busy 的真实用例（9 条） ----

    /// 造一个只够 busy 判定用的会话。
    fn session(status: ThreadStatus, turn: Option<&str>) -> ThreadSession {
        let (prompt_tx, _) = tokio::sync::mpsc::channel(1);
        let (interrupt_tx, _) = tokio::sync::mpsc::channel(1);
        let (interject_tx, _) = tokio::sync::mpsc::channel(1);
        let (session_tx, _) = tokio::sync::mpsc::channel(1);
        ThreadSession {
            thread_id: "t".to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            model: "test".to_string(),
            active_turn_id: turn.map(str::to_string),
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            side_source: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            detected_urls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_tx,
            store: Arc::new(crate::thread_store::ThreadStore::new(&std::env::temp_dir())),
            status: Arc::new(std::sync::Mutex::new(status)),
            subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
            // busy 判定不碰会话写锁；这里只是补字段。
            writer_lock: None,
            live_session: None,
            context_inspector: crate::session::empty_context_inspector(),
        }
    }

    fn table(sessions: Vec<ThreadSession>) -> HashMap<String, ThreadSession> {
        sessions
            .into_iter()
            .enumerate()
            .map(|(i, session)| (format!("t{i}"), session))
            .collect()
    }

    #[test]
    fn an_empty_table_is_not_busy() {
        assert!(!local_busy(&table(vec![])));
    }

    #[test]
    fn a_running_session_is_busy() {
        assert!(local_busy(&table(vec![session(
            ThreadStatus::Running,
            Some("turn-1")
        )])));
    }

    /// `AwaitingApproval` 也算有活：那一刻 turn 没结束、上下文都在。机器睡了，
    /// 用户回来点批准时这条 turn 已经随睡眠死掉了。
    #[test]
    fn awaiting_approval_is_busy() {
        assert!(local_busy(&table(vec![session(
            ThreadStatus::AwaitingApproval,
            Some("turn-1")
        )])));
    }

    /// 覆盖「turn 已挂上但状态还没切成 Running」的短暂窗口。
    #[test]
    fn an_active_turn_with_an_idle_status_is_still_busy() {
        assert!(local_busy(&table(vec![session(
            ThreadStatus::Idle,
            Some("turn-1")
        )])));
    }

    #[test]
    fn an_idle_session_without_a_turn_is_not_busy() {
        assert!(!local_busy(&table(vec![session(ThreadStatus::Idle, None)])));
    }

    /// 表里只要有一个在跑就是 busy。
    #[test]
    fn one_busy_session_makes_the_whole_table_busy() {
        let sessions = vec![
            session(ThreadStatus::Idle, None),
            session(ThreadStatus::Running, Some("turn-2")),
        ];
        assert!(local_busy(&table(sessions)));
    }

    /// 远端交互窗口内为真、过期后为假。
    ///
    /// `FixedClock` 的 `since` 直接返回预设值——这正是要测的自由度：
    /// 「时间过去多久」在真实时钟下要真等，这里可构造。
    struct FixedClock(Duration);

    impl Clock for FixedClock {
        fn now(&self) -> Option<Stamp> {
            Some(Stamp::from_duration(Duration::ZERO))
        }
        fn since(&self, _stamp: Stamp) -> Duration {
            self.0
        }
        fn wall(&self) -> Option<Stamp> {
            Some(Stamp::from_duration(Duration::ZERO))
        }
    }

    #[test]
    fn remote_touch_expires_at_the_window_boundary() {
        let stamp = Stamp::from_duration(Duration::ZERO);
        // 边界取 `<`：恰好 5 分钟已过期。
        assert!(remote_touch_busy(
            Some(stamp),
            &FixedClock(Duration::from_secs(299)),
            REMOTE_TOUCH_WINDOW
        ));
        assert!(!remote_touch_busy(
            Some(stamp),
            &FixedClock(REMOTE_TOUCH_WINDOW),
            REMOTE_TOUCH_WINDOW
        ));
    }

    /// 回归哨兵：从没收到过远端帧就是 `None`，必须判假——
    /// 若写成 `is_none_or`，一台纯桌面使用的机器会恒为 busy、电池下永不释放。
    #[test]
    fn no_remote_touch_ever_is_not_busy() {
        assert!(!remote_touch_busy(
            None,
            &FixedClock(Duration::ZERO),
            REMOTE_TOUCH_WINDOW
        ));
    }

    /// 回归哨兵（spec 明确点名）：**stdio 的本地桌面客户端不得刷新远端时间戳。**
    ///
    /// 这条判据编码在 `server.rs` 的入站帧分支里（`if client != ClientId::local()`），
    /// 不在本模块内，所以测试只能钉住「不写入 ⇒ 不 busy」这一半语义；另一半由
    /// `ClientId::local()` 的语义保证（`broadcast.rs` 里 stdio 是唯一的 local）。
    ///
    /// 为什么值得单独一条：若漏了这个排除，桌面每发一条消息都会把时间戳刷成
    /// `now`，`remote_touch` 恒为真 ⇒ `ok` 恒为真 ⇒ 电池下永不释放，
    /// 而用户从界面上完全看不出来。
    #[test]
    fn a_local_stdio_client_does_not_keep_the_machine_awake() {
        // 模拟「只有 stdio 本地客户端在发请求」：时间戳从未被写入。
        let never_touched: Option<Stamp> = None;
        // 过了任意长时间仍然是 false。
        for secs in [0u64, 60, 3600, 8 * 3600] {
            assert!(
                !remote_touch_busy(
                    never_touched,
                    &FixedClock(Duration::from_secs(secs)),
                    REMOTE_TOUCH_WINDOW
                ),
                "a local-only session must never look like remote activity (t={secs}s)"
            );
        }
    }

    /// 窗口真的被参数化了，而不是还在读 `REMOTE_TOUCH_WINDOW`。
    #[test]
    fn a_custom_remote_window_expires_at_its_own_boundary() {
        let stamp = Stamp::from_duration(Duration::ZERO);
        let window = Duration::from_secs(120);
        // 第 119 秒仍在窗口内。
        assert!(remote_touch_busy(
            Some(stamp),
            &FixedClock(Duration::from_secs(119)),
            window
        ));
        // 第 120 秒边界到期（判定取 `<`）。
        assert!(!remote_touch_busy(
            Some(stamp),
            &FixedClock(Duration::from_secs(120)),
            window
        ));
    }
}
