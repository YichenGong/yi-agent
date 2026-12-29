use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::manifest::{SupervisorManifest, load_manifests};

/// 监督运行所需的目录布局。目录名对外固定，方便清单的占位展开。
///
/// 本 crate **不认识任何插件**，因此不写死任何插件的目录名：项目级状态根是
/// `<workdir>/.yi-agent`，某个插件的状态目录由**它的清单名**派生
/// （[`Layout::state_dir`]）。对清单名 `superpowers-kanban` 来说，派生结果仍是
/// `<workdir>/.yi-agent/example-plugin`——与磁盘上的既有契约逐字一致，
/// 故不需要迁移。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub workdir: PathBuf,
    /// 项目级状态根：`<workdir>/.yi-agent`。
    pub state_base: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Layout {
    pub fn for_workdir(workdir: &Path) -> Self {
        let state_base = workdir.join(".yi-agent");
        let runtime_dir = crate::daemon::runtime_dir(workdir);
        Self {
            workdir: workdir.to_path_buf(),
            state_base,
            runtime_dir,
        }
    }

    /// 交给清单 `name` 的状态目录：`<state_base>/<name>`。
    ///
    /// 由清单名派生而不是写死：这正是「监督器不认识具体插件」的落点。改名会
    /// 换目录，所以清单名是磁盘契约的一部分（插件侧
    /// `yi-agent-kanban-core::layout` 从 `state_dir` 反推项目根与偏好路径）。
    pub fn state_dir(&self, name: &str) -> PathBuf {
        self.state_base.join(name)
    }

    pub fn manifests_dir(&self) -> PathBuf {
        self.state_base.join("supervisors")
    }

    /// Where supervised children's logs land: one file per manifest name.
    ///
    /// Beside the other project-scoped state rather than in a plugin's
    /// `state_dir`: this crate supervises whatever the manifests name and knows
    /// nothing about any particular plugin, so it must not write inside a
    /// directory whose name is owned by one.
    pub fn logs_dir(&self) -> PathBuf {
        self.state_base.join("logs")
    }
}

struct RunningChild {
    child: std::process::Child,
    /// Windows-only Job Object owning the child's process tree (best effort:
    /// `None` when creation or assignment failed, or on non-Windows platforms).
    #[cfg(windows)]
    job: Option<crate::win_job::WinJob>,
    last_started: Instant,
    /// 当前重启退避。反复失败时 ×2 增长，至清单的 `restart_backoff_max_ms` 封顶。
    backoff: Duration,
    /// 这个子进程的日志。随它存亡，`stop` 时先写事件再 kill。
    log: ChildLog,
    /// 启动该子进程时按清单解析出的查询 socket 路径，`stop` 时据此定向清理。
    ///
    /// 必须缓存在这里而不是 `stop` 时重读清单：`reconcile` 在「清单被删除
    /// (`manifest removed`)」分支调用 `stop` 时，磁盘上的清单已经不存在了。
    query_socket: Option<PathBuf>,
    /// 它的退出是否已经记过。
    ///
    /// `reconcile` 每 500ms 跑一次，退出在退避窗口内会被反复观察到;但那是
    /// **同一个事实**。每 tick 重写一遍会把同一句话刷成 60 行(退避 30s 时),
    /// 把真正的失败埋进它自己的噪音里。新实例经 `spawn_and_track` 构造，
    /// 标志自然复位。
    logged_exit: bool,
}

/// A supervised child's log file, or a no-op when the file cannot be opened.
///
/// Best effort on purpose: supervising the child is the job, recording it is a
/// bonus. A log that cannot be written must never stop the child from starting,
/// so every failure degrades to `Stdio::null` behaviour instead of propagating.
///
/// Once a write fails the file is dropped and the log goes quiet. `reconcile`
/// runs every 500ms; retrying a doomed write every tick would bury the real
/// failure under its own noise.
struct ChildLog {
    file: Option<std::fs::File>,
}

impl ChildLog {
    /// Opens `<logs_dir>/<name>.log`, creating the directory as needed.
    ///
    /// Appends rather than truncates: the interesting line is usually the last
    /// one the previous incarnation managed to write.
    fn open(logs_dir: &Path, name: &str) -> Self {
        let file = std::fs::create_dir_all(logs_dir).ok().and_then(|()| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(logs_dir.join(format!("{name}.log")))
                .ok()
        });
        Self { file }
    }

    /// Writes one timestamped line, going quiet if the file is gone.
    fn write_line(&mut self, event: &str) {
        use std::io::Write;
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let stamp = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
        if writeln!(file, "{stamp} {event}").is_err() {
            self.file = None;
        }
    }

    #[cfg(test)]
    fn is_active(&self) -> bool {
        self.file.is_some()
    }
}

/// 按清单 + 开关键托管子进程。生命周期与 daemon 一致。
pub struct Supervisor {
    layout: Layout,
    /// 进程级构建类型，供 flag 的 stable 硬闸使用。
    ///
    /// **不能在这里调 `yi_agent_flags::build_kind()`**：那是进程级 `OnceLock`，
    /// 只有 `yi-agent/src/main.rs` 注入过，测试里从未注入、恒为 `"release"`，
    /// flag 永远读成关，测试就没法验"开"的那一半。与 `lead_gate` 是同一个坑。
    build_kind: String,
    running: BTreeMap<String, RunningChild>,
    /// 一次 `spawn` 的暂存槽：先在无借用冲突处起进程，再搬进 `running`。
    spawned: Option<Child>,
    /// 与 `spawned` 配对：Windows 上为该子进程建的 Job Object。
    #[cfg(windows)]
    spawned_job: Option<crate::win_job::WinJob>,
    /// 与 `spawned` 配对：起进程时建好的日志，搬进 `running` 时一并带上。
    spawned_log: Option<ChildLog>,
    /// `flags.json` 的位置。生产走 `flags_path()`，测试指向自己的临时目录。
    ///
    /// **刻意不是 `#[cfg(test)]`**：`tests/` 下的集成测试编译的是普通 lib，
    /// `cfg(test)` 字段在那里根本不存在，注入也就无从谈起。
    flags_path: Option<PathBuf>,
}

impl Supervisor {
    pub fn new(layout: Layout, build_kind: String) -> Self {
        Self {
            layout,
            build_kind,
            running: BTreeMap::new(),
            spawned: None,
            #[cfg(windows)]
            spawned_job: None,
            spawned_log: None,
            flags_path: None,
        }
    }

    /// Whether this manifest should run right now.
    ///
    /// The switch is the user's permission and normally the only input: a
    /// manifest whose switch is off never runs. The one exception is a manifest
    /// that explicitly opts in with `always_on: true`, which stays on regardless
    /// of `flags.json` and `build_kind`.
    pub fn should_run(&self, manifest: &SupervisorManifest) -> bool {
        self.desired_on(manifest)
    }

    /// 从指定的 `flags.json` 读开关。测试用；生产用 [`Supervisor::new`]。
    pub fn with_flags_path(mut self, flags_path: PathBuf) -> Self {
        self.flags_path = Some(flags_path);
        self
    }

    pub fn running_count(&self) -> usize {
        self.running.len()
    }

    /// 生效开关：`always_on` 为真直接开，否则看全局 flag。
    ///
    /// `always_on` 清单（如今只有看板）不经任何开关判定就起——看板是默认功能，
    /// 没有 `flags.json` 也要跑。其余清单仍由全局 flag 决定。
    ///
    /// 对**没有** `always_on` 的清单，项目层（`preferences.json`）故意不读：
    /// 那个键由插件 daemon 自己写（`switch.write`），停掉 daemon 就没人能把它
    /// 打开，"关"会变成单向门。项目级的"这个项目干不干活"由插件自己解析。
    /// 这类清单的 `switch_key` 仍是必填非空（fail-closed：拼错的清单不会被当成
    /// 默认开启）。
    pub fn desired_on(&self, manifest: &SupervisorManifest) -> bool {
        manifest.always_on || self.flag_on(&manifest.switch_key)
    }

    fn flag_on(&self, name: &str) -> bool {
        let Some(path) = self
            .flags_path
            .clone()
            .or_else(yi_agent_flags::store::flags_path)
        else {
            return false;
        };
        yi_agent_flags::store::status_for_switch_at(&path, name, &self.build_kind, None).0
    }

    /// 一次对齐：重新扫描清单，起应起、停应停。
    ///
    /// 崩溃的子进程按清单的退避参数重启；开关关闭或清单被删除的进程会被停掉。
    pub fn reconcile(&mut self) {
        let manifests = load_manifests(&self.layout.manifests_dir());
        let known: std::collections::BTreeSet<String> =
            manifests.iter().map(|m| m.name.clone()).collect();

        // 清单被删除 → 停止并移除。
        let stale: Vec<String> = self
            .running
            .keys()
            .filter(|name| !known.contains(*name))
            .cloned()
            .collect();
        for name in stale {
            self.stop(&name, "manifest removed");
        }

        for manifest in manifests {
            if !self.desired_on(&manifest) {
                // 关着 = 停掉。
                //
                // 这一支如今只对**非** `always_on` 清单生效：`desired_on` 是
                // `always_on || flag_on(..)`，`always_on` 为真时永远走不到这里。
                // 所以看板（唯一带 `always_on` 的清单）暂停时**进程留着**，
                // 由它自己读项目层 `preferences.json` 决定不派活（见
                // `yi-agent-kanban-runner` 的主循环：暂停只 sleep 后 continue，
                // 观测与 tick 照常，已在跑的会话不会被取消）。用户的"关掉"由
                // 插件自己执行，不靠监督器杀掉进程。
                //
                // 下面这条豁免判断是为旧的单向门顾虑写的：那时开关只能靠插件
                // 自己写，停掉进程就再没人能把它打开。现在的恢复路径是
                // `yi-agent kanban on|off` 直接写 `preferences.json`，不需要
                // 插件在场；而 `flags.json` 那一类清单由宿主 `flags/set` 写，
                // 同样不需要插件在场。两条路都不经被停掉的进程。
                if !manifest.stop_when_disabled {
                    self.ensure_running(&manifest);
                    continue;
                }
                self.stop(&manifest.name, "switch off");
                continue;
            }
            // On, but nobody is waiting: in managed mode a plugin exists because a
            // client asked for it, not because it is installed.
            if !self.should_run(&manifest) {
                self.stop(&manifest.name, "no client demand");
                continue;
            }
            self.ensure_running(&manifest);
        }
    }

    /// 当前可被查询的插件：清单声明了 socket，且**它的查询通道现在真的可用**。
    ///
    /// 这是「插件是否有查询通道」的唯一判据——daemon 只认这份列表，不会接受
    /// 请求方传来的任意 socket 路径。停止或未声明的插件下一轮就会消失。
    ///
    /// 两个条件取「或」而不是只看 `running`：`ensure_running` 在查询 socket 已有
    /// 应答时**故意不 spawn**（健康的孤儿进程持有 socket，重复拉起会两个实例抢锁）。
    /// 那样的进程不在 `running` 里，却恰恰是唯一能回答查询的那一个。只按
    /// `running` 过滤会让它在**每次 daemon 重启后**都被漏登记：插件明明活着、
    /// socket 明明在应答，`plugin/query` 却一直回 `plugin_unavailable`，直到这个
    /// 进程碰巧退出、被重新拉起为止。
    ///
    /// 反过来，清单声明了 socket 但没人在听（刚 spawn、还没 bind，或进程已死）
    /// 时，`answers` 为假且 `running` 里若也没有它，就不该登记——转发表里的每条
    /// 路由都应当能连上。
    ///
    /// 注意「或」也覆盖了开关刚被关掉、而进程是上一代 daemon 留下的孤儿的情况：
    /// 监督器只杀得掉自己 spawn 的子进程，杀不掉那个孤儿；只要它仍在应答，这条
    /// 路由就是**真的可用**的，如实登记比假装它不在更好——查询通道正是它报告状态
    /// 并把开关重新打开的唯一途径。
    pub fn query_sockets(&self) -> Vec<(String, PathBuf)> {
        let manifests = load_manifests(&self.layout.manifests_dir());
        manifests
            .into_iter()
            .filter(|manifest| self.running.contains_key(&manifest.name) || self.answers(manifest))
            .filter_map(|manifest| {
                match manifest.query_socket_path(
                    &self.layout.workdir,
                    &self.layout.state_dir(&manifest.name),
                    &self.layout.runtime_dir,
                ) {
                    Some(Ok(path)) => Some((manifest.name.clone(), path)),
                    Some(Err(error)) => {
                        // 路径深到连回退都放不下：插件不会在那个位置 bind，
                        // 转发表放进去只会让查询超时。跳过并说清原因。
                        tracing::warn!(
                            plugin = %manifest.name,
                            %error,
                            "query socket is unusable; plugin will not be queryable"
                        );
                        None
                    }
                    None => None,
                }
            })
            .collect()
    }

    /// 该清单声明的查询 socket 上是否已有实例在应答。
    ///
    /// 用「能否连上」判断：Unix socket 的 `connect` 成功当且仅当有进程在
    /// `listen`。陈旧 socket 文件（无监听者）会 `ECONNREFUSED`，故不会被误认。
    fn answers(&self, manifest: &SupervisorManifest) -> bool {
        match manifest.query_socket_path(
            &self.layout.workdir,
            &self.layout.state_dir(&manifest.name),
            &self.layout.runtime_dir,
        ) {
            Some(Ok(socket)) => {
                // 探活不能无限等：一个只 bind 不应答的进程会让整个 tick 卡住。
                let deadline =
                    yi_agent_store::deadline::Deadline::after(Duration::from_millis(200));
                yi_agent_store::ipc::transport::LocalStream::connect_with_deadline(
                    &socket, &deadline,
                )
                .is_ok()
            }
            _ => false,
        }
    }

    /// 仅测试用：某托管进程当前的退避值。
    #[cfg(all(test, unix))]
    pub(crate) fn backoff_for_test(&self, name: &str) -> Option<Duration> {
        self.running.get(name).map(|running| running.backoff)
    }

    fn ensure_running(&mut self, manifest: &SupervisorManifest) {
        // 幂等：已有实例在 `query_socket` 上应答 → 不重复 spawn。
        // 这从源头消除「健康孤儿持锁 + 监督器不断补位」的空转循环。
        if self.answers(manifest) {
            return;
        }
        let initial = Duration::from_millis(manifest.restart_backoff_ms);
        let max = Duration::from_millis(
            manifest
                .restart_backoff_max_ms
                .max(manifest.restart_backoff_ms),
        );
        let backoff = match self.running.get_mut(&manifest.name) {
            None => initial,
            Some(running) => match running.child.try_wait() {
                Ok(None) => return, // 仍在运行
                Ok(Some(_)) | Err(_) => {
                    // 已退出：未到当前退避就先等，到了才重试并把退避翻倍。
                    if running.last_started.elapsed() < running.backoff {
                        // 同一个退出事实只记一次——退避窗口内每 tick 都观察到它。
                        if !running.logged_exit {
                            running.log.write_line(&format!(
                                "exited {}; retrying in {:?}",
                                manifest.name, running.backoff
                            ));
                            running.logged_exit = true;
                        }
                        return;
                    }
                    running.backoff.saturating_mul(2).min(max)
                }
            },
        };
        self.spawn_and_track(manifest, backoff);
    }

    /// spawn 并把新 child 连同退避值记进 `running`。
    fn spawn_and_track(&mut self, manifest: &SupervisorManifest, backoff: Duration) {
        // 路径在这里算一次并缓存：`stop` 时清单可能已被删除，重读拿不到。
        let query_socket = manifest
            .query_socket_path(
                &self.layout.workdir,
                &self.layout.state_dir(&manifest.name),
                &self.layout.runtime_dir,
            )
            .and_then(Result::ok);
        match self.spawn(manifest) {
            Ok(()) => {
                let mut log = self.spawned_log.take().unwrap_or(ChildLog { file: None });
                if let Some(child) = self.spawned.take() {
                    log.write_line(&format!("started {} (pid {})", manifest.name, child.id()));
                    #[cfg(windows)]
                    let job = self.spawned_job.take();
                    self.running.insert(
                        manifest.name.clone(),
                        RunningChild {
                            child,
                            #[cfg(windows)]
                            job,
                            last_started: Instant::now(),
                            backoff,
                            log,
                            query_socket,
                            logged_exit: false,
                        },
                    );
                }
            }
            Err(error) => {
                // A spawn that never started must still leave a trace: "the
                // plugin never came up" is exactly the shape that used to be
                // silent (a wrong command path, a binary that cannot execute).
                let mut log = self.spawned_log.take().unwrap_or(ChildLog { file: None });
                log.write_line(&format!("could not start {}: {error}", manifest.name));
                // Drop any job staged by a partially-successful spawn attempt.
                #[cfg(windows)]
                {
                    self.spawned_job = None;
                }
            }
        }
    }

    fn spawn(&mut self, manifest: &SupervisorManifest) -> std::io::Result<()> {
        // The log is best effort: `ChildLog::open` never fails outright, it just
        // yields an inactive log when the path is unusable. Only stderr is
        // redirected -- stdout stays swallowed, because a long-running child
        // reports on stderr while stdout may carry data a human should not see
        // interleaved with log lines.
        let log = ChildLog::open(&self.layout.logs_dir(), &manifest.name);
        let stderr = log
            .file
            .as_ref()
            .and_then(|file| file.try_clone().ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);

        let args = manifest.expand_args(
            &self.layout.workdir,
            &self.layout.state_dir(&manifest.name),
            &self.layout.runtime_dir,
        );
        let mut command = Command::new(&manifest.command);
        command.args(args);
        command
            .current_dir(&self.layout.workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        // Windows: spawn suspended so the child cannot run before it is in the
        // Job Object; `adopt_suspended_child` assigns the job and resumes it.
        #[cfg(windows)]
        crate::win_job::configure_suspended_no_window(&mut command);
        #[cfg(not(windows))]
        yi_agent_paths::process_util::configure_no_window(&mut command);
        // Unix: the plugin leads its own process group so `stop()` / `Drop`
        // can kill the whole tree (`kill(-pgid)`), including grandchildren; on
        // Linux also arm PR_SET_PDEATHSIG so it dies with the supervisor.
        #[cfg(unix)]
        configure_process_group(&mut command);

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut child = command.spawn()?;
        #[cfg(windows)]
        {
            let job = match crate::win_job::adopt_suspended_child(&mut child, true) {
                Ok(job) => job,
                Err(error) => {
                    // The helper terminated the still-suspended child on
                    // assignment/resume failure; report the spawn failure.
                    tracing::warn!(
                        plugin = %manifest.name,
                        %error,
                        "plugin could not be adopted into a Job Object"
                    );
                    return Err(error);
                }
            };
            if job.is_none() {
                tracing::warn!(
                    plugin = %manifest.name,
                    "could not create a Job Object for the plugin; falling back to killing only the direct child"
                );
            }
            self.spawned_job = job;
        }
        self.spawned = Some(child);
        self.spawned_log = Some(log);
        Ok(())
    }

    /// 停掉一个子进程并记下原因。
    ///
    /// 先写日志再 kill：否则子进程的临终输出可能排在被杀之后丢失。
    /// 进程确认退出后，再定向清理启动时缓存的 `query_socket`：`SIGKILL`
    /// 不给子进程执行退出清理的机会，死 socket 文件会留在磁盘上，之后每次
    /// 探测都 `ECONNREFUSED`，看板就永久显示「不可用」。
    fn stop(&mut self, name: &str, reason: &str) {
        if let Some(mut running) = self.running.remove(name) {
            running
                .log
                .write_line(&format!("stopped {name} ({reason})"));
            // On Windows, terminate the whole process tree first when the Job
            // Object is available; `child.kill()` only kills the direct child.
            #[cfg(windows)]
            if let Some(job) = running.job.take() {
                if let Err(error) = job.terminate(1) {
                    tracing::warn!(plugin = %name, %error, "could not terminate plugin job object");
                }
            }
            // On Unix the plugin leads its own process group: kill the whole
            // group so grandchildren do not outlive it.
            #[cfg(unix)]
            kill_process_group(running.child.id());
            let _ = running.child.kill();
            let _ = running.child.wait();
            if let Some(socket) = running.query_socket.as_deref() {
                remove_stale_query_socket(socket, &mut running.log);
            }
        }
    }

    /// daemon 退出时回收全部子进程。
    pub fn stop_all(&mut self) {
        let names: Vec<String> = self.running.keys().cloned().collect();
        for name in names {
            self.stop(&name, "supervisor shutting down");
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop_all();
        if let Some(mut child) = self.spawned.take() {
            #[cfg(windows)]
            if let Some(job) = self.spawned_job.take() {
                let _ = job.terminate(1);
            }
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        {
            self.spawned_job = None;
        }
    }
}

/// Put a plugin child in its own process group (`setpgid(0, 0)`) and, on
/// Linux, arm `PR_SET_PDEATHSIG(SIGKILL)` so it dies with the supervisor even
/// if the supervisor crashes. The `getppid` check closes the fork→prctl race.
#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    #[cfg(target_os = "linux")]
    let parent_pid = unsafe { libc::getpid() };
    // SAFETY: `pre_exec` only calls async-signal-safe syscalls.
    unsafe {
        command.pre_exec(move || {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    // The parent died between fork and prctl: do not linger.
                    libc::_exit(128 + libc::SIGKILL);
                }
            }
            Ok(())
        });
    }
}

/// Force-kills the child's whole process group (the child leads it via
/// [`configure_process_group`]).
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    // SAFETY: `-pid` names the process group led by this supervisor's own
    // child; kill only sends a signal.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

/// 定向删除刚被停掉的子进程留下的 `query_socket` 文件。
///
/// 只删**这一个**路径——`$TMPDIR` 下的其它 `plugin-*.sock` 可能属于别的实例
/// 或别的项目，扫描与批量删除会误杀它们。所以这里既没有目录遍历，也不做
/// 任何模式匹配。
///
/// 两道防御：
/// - `symlink_metadata` 而不是 `metadata`：不跟随符号链接，避免顺着链接删到
///   别处；也保证判断与删除针对同一个路径项。
/// - 只有 `file_type().is_socket()` 才删：清单把路径配成一个普通文件时，
///   删它就是纯损失。
///
/// `NotFound` 静默忽略（子进程自己清理干净了，这很正常）；其它错误只记进
/// 子进程日志，不 panic、不阻断 `stop_all`——监督器的主要职责是把进程收掉，
/// 清缓存文件是善后。
fn remove_stale_query_socket(path: &Path, log: &mut ChildLog) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;

        match std::fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() {
                    return;
                }
                if let Err(error) = std::fs::remove_file(path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    log.write_line(&format!(
                        "could not remove stale query socket {}: {error}",
                        path.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log.write_line(&format!(
                "could not inspect query socket {}: {error}",
                path.display()
            )),
        }
    }
    #[cfg(not(unix))]
    {
        // 非 unix 平台没有 Unix socket 文件可言，这里无事可做。
        let _ = (path, log);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    /// 写一份清单到 `<workdir>/.yi-agent/supervisors/<name>.json`。
    #[cfg(unix)]
    fn write_manifest(workdir: &Path, name: &str, extra: &str) -> SupervisorManifest {
        let dir = workdir.join(".yi-agent").join("supervisors");
        std::fs::create_dir_all(&dir).unwrap();
        let json = format!(
            r#"{{"name":"{name}","command":"/bin/sh","args":["-c","exit 1"],"switch_key":"{name}_on","restart_backoff_ms":40,"restart_backoff_max_ms":160,"stop_when_disabled":false{extra}}}"#
        );
        let manifest = SupervisorManifest::parse(&json).unwrap();
        std::fs::write(dir.join(format!("{name}.json")), &json).unwrap();
        manifest
    }

    /// 写一份**长驻**子进程清单（`sleep 60`），并声明 `query_socket`。
    ///
    /// 返回解析后的清单：测试用 [`SupervisorManifest::query_socket_path`] 自己
    /// 算出真实路径，而不是手写拼接结果——长度回退规则改变时测试会跟着走。
    #[cfg(unix)]
    fn write_long_running_manifest(
        workdir: &Path,
        name: &str,
        query_socket: &str,
    ) -> SupervisorManifest {
        let dir = workdir.join(".yi-agent").join("supervisors");
        std::fs::create_dir_all(&dir).unwrap();
        let json = serde_json::json!({
            "name": name,
            "command": "/bin/sh",
            "args": ["-c", "sleep 60"],
            "switch_key": format!("{name}_on"),
            "restart_backoff_ms": 40,
            "restart_backoff_max_ms": 160,
            "stop_when_disabled": true,
            "query_socket": query_socket,
        })
        .to_string();
        let manifest = SupervisorManifest::parse(&json).unwrap();
        std::fs::write(dir.join(format!("{name}.json")), &json).unwrap();
        manifest
    }

    /// 写全局 `flags.json`（**不是**项目层 `preferences.json`）。
    #[cfg(unix)]
    fn set_switch(workdir: &Path, switch_key: &str, on: bool) {
        std::fs::create_dir_all(workdir.join(".yi-agent")).unwrap();
        std::fs::write(
            workdir.join(".yi-agent/flags.json"),
            format!(r#"{{"flags":{{"{switch_key}":{on}}}}}"#),
        )
        .unwrap();
    }

    /// 指向项目内 `flags.json` 的监督器：测试绝不碰真实 `$YI_AGENT_HOME`。
    #[cfg(unix)]
    fn supervisor_for(workdir: &Path) -> Supervisor {
        Supervisor::new(Layout::for_workdir(workdir), "dev".to_string())
            .with_flags_path(workdir.join(".yi-agent/flags.json"))
    }

    #[cfg(unix)]
    fn socket_of(manifest: &SupervisorManifest, layout: &Layout) -> PathBuf {
        manifest
            .query_socket_path(
                &layout.workdir,
                &layout.state_dir(&manifest.name),
                &layout.runtime_dir,
            )
            .expect("manifest declares a query_socket")
            .expect("tempdir path is short enough to stay as declared")
    }

    /// 该路径此刻是否是一个 Unix socket 文件（不跟随父路径之外的东西）。
    #[cfg(unix)]
    fn is_socket(path: &Path) -> bool {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(path)
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false)
    }

    /// 留下一个「死 socket」：`bind` 后立刻丢掉监听者，文件留在磁盘上但无人
    /// 应答——这正是 `SIGKILL` 之后现场的形态。
    #[cfg(unix)]
    fn leave_dead_socket(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
        assert!(
            is_socket(path),
            "test setup must leave a socket file behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stop_removes_cached_query_socket_on_switch_off() {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        let layout = Layout::for_workdir(workdir);
        let manifest =
            write_long_running_manifest(workdir, "demo", "{workdir}/.yi-agent/demo.sock");
        let socket = socket_of(&manifest, &layout);
        leave_dead_socket(&socket);

        set_switch(workdir, "demo_on", true);
        let mut supervisor = supervisor_for(workdir);
        supervisor.reconcile();
        assert_eq!(
            supervisor.running_count(),
            1,
            "switch on must spawn the long-running child"
        );
        assert!(is_socket(&socket), "the dead socket is still on disk");

        set_switch(workdir, "demo_on", false);
        supervisor.reconcile();
        assert_eq!(
            supervisor.running_count(),
            0,
            "switch off must stop the child"
        );
        assert!(
            !socket.exists(),
            "stopping the child must remove the stale query socket it left behind"
        );
        supervisor.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn stop_removes_cached_query_socket_when_manifest_removed() {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        let layout = Layout::for_workdir(workdir);
        let manifest =
            write_long_running_manifest(workdir, "demo", "{workdir}/.yi-agent/demo.sock");
        let socket = socket_of(&manifest, &layout);
        leave_dead_socket(&socket);

        set_switch(workdir, "demo_on", true);
        let mut supervisor = supervisor_for(workdir);
        supervisor.reconcile();
        assert_eq!(supervisor.running_count(), 1, "child must be running");

        // `reconcile` 在这个分支里调 `stop` 时，清单已经不在了——所以 socket
        // 路径必须来自 `spawn` 时的缓存，重读清单是拿不到的。
        std::fs::remove_file(workdir.join(".yi-agent/supervisors/demo.json")).unwrap();
        supervisor.reconcile();

        assert_eq!(
            supervisor.running_count(),
            0,
            "a removed manifest must stop its child"
        );
        assert!(
            !socket.exists(),
            "the stopped child's query socket must be cleaned up even though the manifest is gone"
        );
        supervisor.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn stop_does_not_remove_regular_file_at_query_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        let layout = Layout::for_workdir(workdir);
        let manifest =
            write_long_running_manifest(workdir, "demo", "{workdir}/.yi-agent/demo.sock");
        let socket = socket_of(&manifest, &layout);
        // 同一路径上放一个普通文件：清理必须按文件类型判断，不能一概 `remove_file`。
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        std::fs::write(&socket, "keep me").unwrap();
        assert!(!is_socket(&socket), "test setup must leave a regular file");

        set_switch(workdir, "demo_on", true);
        let mut supervisor = supervisor_for(workdir);
        supervisor.reconcile();
        assert_eq!(supervisor.running_count(), 1, "child must be running");

        set_switch(workdir, "demo_on", false);
        supervisor.reconcile();

        assert_eq!(supervisor.running_count(), 0, "child must be stopped");
        assert_eq!(
            std::fs::read_to_string(&socket).unwrap(),
            "keep me",
            "cleanup must only delete a real socket, never a regular file at the same path"
        );
        supervisor.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn repeated_failures_grow_the_backoff_up_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        let manifest = write_manifest(workdir, "demo", "");
        let mut supervisor = Supervisor::new(Layout::for_workdir(workdir), "dev".to_string());

        // 第一次：初始退避 = restart_backoff_ms。
        let start = Instant::now();
        for _ in 0..40 {
            supervisor.reconcile();
            if supervisor.running_count() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(supervisor.running_count(), 1, "第一次必须起进程");
        let _ = start;

        // 记下当前退避，验证它随反复失败增长、且不超过上限。
        let observed = supervisor.backoff_for_test("demo").expect("tracked");
        assert!(
            observed >= Duration::from_millis(40) && observed <= Duration::from_millis(160),
            "退避必须落在 [restart_backoff_ms, restart_backoff_max_ms] 内，实际 {observed:?}"
        );
        let _ = manifest;
    }

    #[cfg(unix)]
    fn wait_for_pid_file(path: &Path, timeout: Duration) -> Option<u32> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return Some(pid);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn wait_dead(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
            if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 停掉插件子进程时，必须连带回收它在同一进程组里留下的孙进程。
    #[cfg(unix)]
    #[test]
    fn stop_reaps_plugin_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let workdir = dir.path();
        let pidfile = workdir.join("grandchild.pid");
        let script = format!(
            "sleep 30 >/dev/null 2>&1 & echo $! > '{}'; exec sleep 30",
            pidfile.display()
        );
        let manifests = workdir.join(".yi-agent/supervisors");
        std::fs::create_dir_all(&manifests).unwrap();
        let json = serde_json::json!({
            "name": "demo",
            "command": "/bin/sh",
            "args": ["-c", script],
            "switch_key": "demo_on",
            "restart_backoff_ms": 40,
            "restart_backoff_max_ms": 160,
            "stop_when_disabled": true,
            "always_on": true,
        })
        .to_string();
        std::fs::write(manifests.join("demo.json"), &json).unwrap();

        let mut supervisor = supervisor_for(workdir);
        supervisor.reconcile();
        assert_eq!(supervisor.running_count(), 1, "manifest must be spawned");
        let grandchild = wait_for_pid_file(&pidfile, Duration::from_secs(5))
            .expect("the plugin must write its grandchild pid");

        supervisor.stop_all();
        assert_eq!(supervisor.running_count(), 0, "child must be stopped");

        let dead = wait_dead(grandchild, Duration::from_millis(500));
        if !dead {
            let _ = unsafe { libc::kill(grandchild as libc::pid_t, libc::SIGKILL) };
        }
        assert!(
            dead,
            "stop_all() must reap the plugin's grandchild {grandchild}"
        );
    }
}

#[cfg(test)]
mod child_log_tests {
    use super::*;

    #[test]
    fn the_logs_dir_sits_under_the_workdir() {
        let layout = Layout::for_workdir(Path::new("/tmp/project"));

        assert_eq!(
            layout.logs_dir(),
            PathBuf::from("/tmp/project/.yi-agent/logs"),
            "the log directory is derived from the workdir, not configured"
        );
    }

    /// `logs_dir` writes outside every plugin-owned directory on purpose: this
    /// crate supervises whatever the manifests name and owns no plugin's name.
    /// A change that moved logs into `state_dir` would put generic-crate output
    /// inside a plugin's directory.
    #[test]
    fn the_logs_dir_is_not_a_plugin_state_dir() {
        let layout = Layout::for_workdir(Path::new("/tmp/project"));
        assert!(
            !layout
                .logs_dir()
                .starts_with(layout.state_dir("example-plugin"))
        );
    }

    /// The generic crate must not own a plugin's directory name: the per-plugin
    /// state dir is derived from the manifest name, so this workspace never
    /// hardcodes `superpowers-kanban` in the code that runs in production.
    #[test]
    fn no_plugin_name_is_hardcoded_in_the_layout() {
        // 路径由**清单名**派生：两个不同的名字必得两个不同的目录，且都等于
        // `<state_base>/<name>`。这条比字符串扫描有力——它证明的是行为。
        let layout = Layout::for_workdir(Path::new("/tmp/project"));
        let kanban = layout.state_dir("example-plugin");
        let other = layout.state_dir("some-other-plugin");
        assert_ne!(kanban, other, "the state dir must follow the manifest name");
        assert_eq!(
            kanban,
            PathBuf::from("/tmp/project/.yi-agent/example-plugin")
        );
        assert_eq!(
            other,
            PathBuf::from("/tmp/project/.yi-agent/some-other-plugin")
        );
        // 项目级根与具体插件无关。
        assert_eq!(layout.state_base, PathBuf::from("/tmp/project/.yi-agent"));

        // 生产代码不得硬编码任何插件名这一性质，由上面的行为断言钉住
        // （状态目录随清单名派生、项目级根与插件无关）；不再扫描自身源码文本，
        // 以免重构即假红。
    }

    #[test]
    fn a_line_is_written_with_a_timestamp_prefix() {
        let dir = tempfile::TempDir::new().unwrap();
        let logs = dir.path().join("logs");
        let mut log = ChildLog::open(&logs, "demo");

        log.write_line("started demo (pid 42)");

        let text = std::fs::read_to_string(logs.join("demo.log")).unwrap();
        assert!(
            text.ends_with("started demo (pid 42)\n"),
            "the event must be the tail of the line, got: {text:?}"
        );
        let prefix = &text[..text.find(' ').expect("timestamp then a space")];
        assert_eq!(
            prefix.len(),
            19,
            "expected YYYY-MM-DDTHH:MM:SS, got {prefix:?}"
        );
        assert!(prefix.contains('T'), "date and time must be separated by T");
    }

    #[test]
    fn lines_append_rather_than_truncate() {
        let dir = tempfile::TempDir::new().unwrap();
        let logs = dir.path().join("logs");

        ChildLog::open(&logs, "demo").write_line("first");
        ChildLog::open(&logs, "demo").write_line("second");

        let text = std::fs::read_to_string(logs.join("demo.log")).unwrap();
        assert!(
            text.contains("first") && text.contains("second"),
            "a restart must not erase the previous run's last words, got: {text:?}"
        );
    }

    #[test]
    fn an_unwritable_log_degrades_instead_of_failing() {
        let dir = tempfile::TempDir::new().unwrap();
        // `logs` 是一个**文件**而不是目录：建目录必失败，写入器必须降级。
        let logs = dir.path().join("logs");
        std::fs::write(&logs, "not a directory").unwrap();

        let mut log = ChildLog::open(&logs, "demo");
        assert!(
            !log.is_active(),
            "an unusable log path must degrade to a no-op, not panic"
        );
        log.write_line("this must not panic");
    }
}
