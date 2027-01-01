//! 远端常驻 `app-server` 的本地管理面：`app-server attach` 与 `app-server stop`。
//!
//! 常驻 daemon 本体在 `yi-agent-app-server`（`serve_unix`），这里只做两件事：
//!
//! 1. [`run_attach`]：持有启动互斥锁，探测/替换/派生常驻进程，然后把本进程的
//!    `stdin`/`stdout` 双向转发到它的 UDS（SSH 那条 NDJSON 管道因此与常驻进程
//!    无关，SSH 断连只掉转发器）；
//! 2. [`run_stop`]：让常驻进程优雅退出并清理 `sock`/`meta.json`（幂等）。
//!
//! **一切路径都由 socket 的父目录推出**：`serve_unix` 把「实例根」定义成
//! `socket_path.parent()`（见其 `instance_home_for_socket`），所以 `--socket <path>`
//! 时锁与 meta 在 socket 旁边，而不是 `$HOME/.yi-agent`。

#[cfg(unix)]
mod imp {
    //! Unix 实现（`#[cfg(unix)]`；非 Unix 走本文件顶部的报错桩）。

    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use anyhow::{Context as _, Result, anyhow, bail};
    use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
    use yi_agent_app_server::unix::{
        RemoteServerMeta, default_remote_socket_path, remote_server_lock_path,
        remote_server_meta_path,
    };

    /// 启动互斥锁文件名（spec §2.1）：拿住它期间完成「探测 → 停旧 → 派生 → 等就绪」。
    const START_LOCK_FILE: &str = "remote-app-server.start.lock";
    /// 常驻进程 stderr 的落盘位置（相对 instance_home）。
    const LOG_RELATIVE_PATH: &str = "logs/remote-app-server.log";
    /// 日志轮转阈值：超过就把当前日志改名成 `.1`（只留一份备份）。
    const LOG_ROTATE_BYTES: u64 = 10 * 1024 * 1024;
    /// 等旧实例优雅退出的上限（`SIGTERM` 之后等实例锁释放）。
    const TERMINATE_TIMEOUT: Duration = Duration::from_secs(5);
    /// `SIGKILL` 之后等实例锁释放的上限。
    const KILL_TIMEOUT: Duration = Duration::from_secs(2);
    /// 派生后等 UDS 可连的上限。
    const READY_TIMEOUT: Duration = Duration::from_secs(10);
    /// 等一个「正在启动」的实例变成可复用（或自己退场）的上限。
    ///
    /// `serve_unix` 的顺序是「拿实例锁 → bind → chmod → 写 `meta.json`」，
    /// 所以那几毫秒里实例锁已被持有、meta 还没落地。没有这个窗口，恰好落在这段
    /// 时间里的 `attach` 会报「锁被持有但 meta 缺失」——对一个健康且刚开始监听的
    /// daemon 来说那是误报。
    const SETTLE_TIMEOUT: Duration = Duration::from_secs(3);
    /// 所有轮询的步长（等锁释放 / 等 socket / 等子进程消失）。
    const POLL_INTERVAL: Duration = Duration::from_millis(50);

    // ---------------------------------------------------------------- 路径

    /// 一个远端常驻实例的全部路径。
    ///
    /// **`instance_home` 由 socket 的父目录决定**：常驻 daemon 就是这么推的
    /// （`serve_unix` 的 `instance_home_for_socket`：socket 的父目录，退化为 `.`）。
    /// `attach` / `stop` 必须用同一个目录去取锁与 meta，否则 `--socket <path>` 会去读
    /// `$HOME/.yi-agent` 里另一个实例的文件。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct RemotePaths {
        pub(super) socket: PathBuf,
        pub(super) instance_home: PathBuf,
    }

    impl RemotePaths {
        /// `--socket <path>` 直用；没给就取 `<instance_home>/remote-app-server.sock`。
        pub(super) fn resolve(socket: Option<PathBuf>) -> Result<Self> {
            match socket {
                Some(socket) => Self::from_socket(socket),
                None => {
                    let instance_home = yi_agent_paths::instance_home().ok_or_else(|| {
                        anyhow!(
                            "cannot resolve the yi-agent instance home \
                             (HOME / YI_AGENT_HOME is unset)"
                        )
                    })?;
                    let socket = default_remote_socket_path(&instance_home);
                    Ok(Self {
                        socket,
                        instance_home,
                    })
                }
            }
        }

        fn from_socket(socket: PathBuf) -> Result<Self> {
            if socket.as_os_str().is_empty() {
                bail!("a remote app-server socket path must not be empty");
            }
            let instance_home = match socket.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => PathBuf::from("."),
            };
            Ok(Self {
                socket,
                instance_home,
            })
        }

        /// 常驻实例的独占锁（谁持有谁就是活着的那个 daemon）。
        pub(super) fn lock_path(&self) -> PathBuf {
            remote_server_lock_path(&self.instance_home)
        }

        /// 常驻实例的元数据（`pid` / `version` / `socket_path` / `started_at`）。
        pub(super) fn meta_path(&self) -> PathBuf {
            remote_server_meta_path(&self.instance_home)
        }

        /// 短时启动互斥锁。
        pub(super) fn start_lock_path(&self) -> PathBuf {
            self.instance_home.join(START_LOCK_FILE)
        }

        /// 常驻进程 stderr 的落盘位置。
        pub(super) fn log_path(&self) -> PathBuf {
            self.instance_home.join(LOG_RELATIVE_PATH)
        }
    }

    // ------------------------------------------------------------ 派生计划

    /// 派生常驻进程用的命令行。
    ///
    /// 生产只有一种取值（自己的二进制 + `app-server --listen unix://<sock>`）；拆出来
    /// 是为了让测试注入一只「桩常驻进程」。派生本身仍走生产的 [`spawn_daemon`]
    /// （`setsid`、`Stdio::null()`、stderr 重定向、日志轮转都在那里面），所以针对
    /// `setsid` 的断言测的是生产代码，不是测试自己的启动代码。
    #[derive(Debug, Clone)]
    pub(super) struct DaemonCommand {
        pub(super) program: PathBuf,
        pub(super) args: Vec<OsString>,
        pub(super) envs: Vec<(String, String)>,
    }

    impl DaemonCommand {
        fn app_server(exe: &Path, socket: &Path) -> Self {
            // `unix://` + 路径按 OsString 拼接：socket 路径不保证是 UTF-8，
            // `display()` 会把它变成替换字符，daemon 就绑到另一个路径上去了。
            let mut listen = OsString::from("unix://");
            listen.push(socket.as_os_str());
            Self {
                program: exe.to_path_buf(),
                args: vec![
                    OsString::from("app-server"),
                    OsString::from("--listen"),
                    listen,
                ],
                envs: Vec::new(),
            }
        }
    }

    /// 一次 `attach` 要用的全部输入。
    #[derive(Debug, Clone)]
    pub(super) struct AttachPlan {
        pub(super) paths: RemotePaths,
        pub(super) replace: bool,
        /// 本二进制的版本。与 meta 里的 `version` 不一致 ⇒ 常驻实例是别的版本，
        /// 必须换掉（换二进制后不能让旧进程继续服务）。
        pub(super) expected_version: String,
        pub(super) command: DaemonCommand,
    }

    impl AttachPlan {
        fn new(socket: Option<PathBuf>, replace: bool) -> Result<Self> {
            let paths = RemotePaths::resolve(socket)?;
            let exe = std::env::current_exe()
                .context("cannot locate this executable to start the remote app-server")?;
            let command = DaemonCommand::app_server(&exe, &paths.socket);
            Ok(Self {
                paths,
                replace,
                expected_version: env!("CARGO_PKG_VERSION").to_string(),
                command,
            })
        }
    }

    // ---------------------------------------------------------------- 入口

    /// `yi-agent app-server attach [--socket <path>] [--replace]`。
    pub(crate) fn run_attach(socket: Option<PathBuf>, replace: bool) -> Result<()> {
        let plan = AttachPlan::new(socket, replace)?;
        let pid = ensure_remote_server(&plan)?;
        tracing::debug!(
            pid,
            socket = %plan.paths.socket.display(),
            "attached to the persistent remote app-server"
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .context("failed to start the attach runtime")?;
        let outcome = rt.block_on(pump_stdio(&plan.paths.socket));
        // `tokio::io::stdin()` 的读端跑在阻塞线程池里：普通 drop 会等它读到 EOF，
        // 而 SSH 那头的 stdin 可能永远不来 EOF。我们马上就要 return（进程即将退出），
        // 所以不等待——`shutdown_background` 立刻返回。
        rt.shutdown_background();

        match outcome? {
            // 客户端 stdin 关闭（SSH 断连 / 桌面关掉侧车）：正常退出 0。
            PumpEnd::ClientEof => Ok(()),
            // 常驻进程把连接关了（它被 stop 或被 kill）：这不是正常收尾。
            PumpEnd::ServerEof => bail!(
                "the remote app-server closed the connection ({})",
                plan.paths.socket.display()
            ),
        }
    }

    /// `yi-agent app-server stop [--socket <path>]`。
    pub(crate) fn run_stop(socket: Option<PathBuf>) -> Result<()> {
        let paths = RemotePaths::resolve(socket)?;
        stop_remote_server(&paths)
    }

    // ------------------------------------------------------------ 探测/派生

    /// 保证有一个常驻实例在跑，返回它的 pid。
    ///
    /// 全程持有 [`RemotePaths::start_lock_path`]：两个同时到来的 `attach` 只会有
    /// 一个走派生分支，另一个拿到锁时实例已经就绪，于是走「探测 → 复用」。
    ///
    /// 分支（spec §3.2.2）：
    /// 1. 实例锁被持有 + socket 可连 + 版本一致 + 没有 `--replace` ⇒ 复用；
    /// 2. 锁被持有但还不能复用（正在启动 / 正在退场）⇒ 先等它就绪
    ///    （[`await_reusable_instance`]，上限 [`SETTLE_TIMEOUT`]）；
    /// 3. 否则先让旧实例退场（[`stop_instance`]，含 `SIGTERM`/`SIGKILL`），
    ///    再 `setsid` 派生一个新的，并等 socket 可连（上限 [`READY_TIMEOUT`]）。
    pub(super) fn ensure_remote_server(plan: &AttachPlan) -> Result<u32> {
        let paths = &plan.paths;
        let start_lock_path = paths.start_lock_path();
        let _start_guard = yi_agent_paths::flock::lock_blocking(&start_lock_path)
            .with_context(|| format!("failed to lock {}", start_lock_path.display()))?;

        // 复用分支：活实例（实例锁被持有 + socket 可连）、同一版本、且没要求
        // `--replace`。任一条不成立 —— 特别是版本不一致或 `--replace` —— 都落到
        // 下面，先让旧实例退场再派生。
        if let Some(pid) = reusable_instance(plan)? {
            return Ok(pid);
        }
        // 实例锁被持有、却还不是可复用实例：给它一个就绪窗口。对得住两种情形——
        // 一个正处在 bind → 写 meta 之间的 daemon（手启的 `--listen unix://`，或
        // 上一次 attach 派生出来的），以及一个正在优雅退场的 daemon。
        if !plan.replace
            && instance_lock_held(paths)?
            && let Some(pid) = await_reusable_instance(plan, SETTLE_TIMEOUT)?
        {
            return Ok(pid);
        }

        // 走到这里说明「没有可复用的活实例」：可能有尸体（活着的旧版本、刚被
        // kill -9 的 daemon、残留的 socket/meta）要收，也可能是干净的空白现场。
        // 没东西可收时本函数是纯粹的空操作。
        stop_instance(paths)?;

        let log_path = paths.log_path();
        rotate_log(&log_path)?;
        let child_pid = spawn_daemon(plan, &log_path).with_context(|| {
            format!(
                "failed to start the remote app-server ({})",
                plan.command.program.display()
            )
        })?;
        if let Err(error) = wait_ready(paths, READY_TIMEOUT) {
            // 派生出来了却不来：别把一只半死的进程留给下一次 attach。
            signal_pid(child_pid, libc::SIGKILL);
            return Err(error);
        }
        Ok(child_pid)
    }

    /// 现在就能直接复用的实例（活着的、同版本的、且没要求 `--replace`）。
    fn reusable_instance(plan: &AttachPlan) -> Result<Option<u32>> {
        let paths = &plan.paths;
        if plan.replace || !instance_lock_held(paths)? || !socket_connectable(&paths.socket) {
            return Ok(None);
        }
        match read_meta(paths)? {
            Some(meta) if meta.version == plan.expected_version => Ok(Some(meta.pid)),
            _ => Ok(None),
        }
    }

    /// 等一个正在启动的实例变成可复用，返回它的 pid；等不到（或它根本不是同版本、
    /// 或它自己退场了）返回 `None`，由调用方决定停旧还是直接派生。
    ///
    /// 调用方必须已经持有启动互斥锁（否则实例可能在等待期间被别人换掉）。
    fn await_reusable_instance(plan: &AttachPlan, timeout: Duration) -> Result<Option<u32>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pid) = reusable_instance(plan)? {
                return Ok(Some(pid));
            }
            // 实例没了（退场完成）→ 不必再等，直接派生。
            if !instance_lock_held(&plan.paths)? {
                return Ok(None);
            }
            // 已经能读出「是别的版本」→ 立刻替换，别白等满窗口。
            if let Some(meta) = read_meta(&plan.paths)?
                && meta.version != plan.expected_version
            {
                return Ok(None);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(POLL_INTERVAL.min(deadline - now));
        }
    }

    /// 停止常驻实例（幂等）。持有启动互斥锁，避免和并发 `attach` 打架。
    pub(super) fn stop_remote_server(paths: &RemotePaths) -> Result<()> {
        let start_lock_path = paths.start_lock_path();
        let _start_guard = yi_agent_paths::flock::lock_blocking(&start_lock_path)
            .with_context(|| format!("failed to lock {}", start_lock_path.display()))?;
        stop_instance(paths)
    }

    /// 让持有实例锁的 daemon 退出，然后清掉残留的 `sock` / `meta.json`。
    ///
    /// 调用方**必须**已经持有启动互斥锁（否则「判死 → 派生」之间有窗口）。
    ///
    /// **只在实例锁被持有时才发信号**：meta 里的 pid 可能是很久以前留下的死数字，
    /// 贸然 `kill` 会打到复用了同一个 pid 的无关进程。没有实例在跑时，这里只是
    /// 清理残留文件（`stop` 的幂等分支）。
    fn stop_instance(paths: &RemotePaths) -> Result<()> {
        let lock_path = paths.lock_path();
        if instance_lock_held(paths)? {
            let meta = read_meta(paths)?;
            if let Some(meta) = &meta {
                signal_pid(meta.pid, libc::SIGTERM);
            }
            if !wait_instance_lock_released(paths, TERMINATE_TIMEOUT)? {
                match &meta {
                    Some(meta) => {
                        signal_pid(meta.pid, libc::SIGKILL);
                        if !wait_instance_lock_released(paths, KILL_TIMEOUT)? {
                            bail!(
                                "remote app-server (pid {}) did not release {} after SIGKILL",
                                meta.pid,
                                lock_path.display()
                            );
                        }
                    }
                    None => bail!(
                        "a remote app-server holds {} but {} is missing; \
                         refusing to guess which pid to terminate",
                        lock_path.display(),
                        paths.meta_path().display()
                    ),
                }
            }
        }
        // 实例锁已释放 ⇒ 没人还依赖这两个文件。删不掉只留给下一次 bind 报错，
        // 不值得让一次成功的停止变成失败。
        remove_artifact(&paths.socket);
        remove_artifact(&paths.meta_path());
        Ok(())
    }

    fn remove_artifact(path: &Path) {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %error, "could not remove a stale app-server artifact");
        }
    }

    // ------------------------------------------------------------- 进程探测

    /// 实例锁是否被持有（`Ok(false)` 也覆盖「锁文件还不存在」）。
    pub(super) fn instance_lock_held(paths: &RemotePaths) -> Result<bool> {
        let lock_path = paths.lock_path();
        yi_agent_paths::flock::is_exclusive_held(&lock_path)
            .with_context(|| format!("failed to probe {}", lock_path.display()))
    }

    /// socket 现在能不能连上（UDS connect 基本是立即返回的，无需超时）。
    pub(super) fn socket_connectable(socket: &Path) -> bool {
        std::os::unix::net::UnixStream::connect(socket).is_ok()
    }

    /// 读 `meta.json`。不存在或内容损坏都返回 `Ok(None)`。
    ///
    /// 损坏的 meta 等同于没有：它只用来判断「要不要替换」和「该给哪个 pid 发信号」，
    /// 读不出来时按「没有可用实例」处理，让 `attach` 重新派生一个。
    pub(super) fn read_meta(paths: &RemotePaths) -> Result<Option<RemoteServerMeta>> {
        let meta_path = paths.meta_path();
        match std::fs::read_to_string(&meta_path) {
            Ok(text) => Ok(serde_json::from_str::<RemoteServerMeta>(&text).ok()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("failed to read {}", meta_path.display()))
            }
        }
    }

    /// 给 `pid` 发一个信号。`ESRCH`（进程已经不在了）不是错误。
    ///
    /// 三道闸：pid 0（`kill(0, …)` 会发给**整个进程组**）、pid 1、以及本进程自己。
    /// 这些都是「meta 里的数字不可信」时的最后一道保险。
    fn signal_pid(pid: u32, signal: libc::c_int) {
        if pid <= 1 || pid == std::process::id() {
            return;
        }
        // SAFETY: `kill` 只读两个整数参数，不碰任何指针。
        let _ = unsafe { libc::kill(pid as libc::pid_t, signal) };
    }

    /// 等实例锁被释放（`timeout` 内），返回是否等到。
    fn wait_instance_lock_released(paths: &RemotePaths, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if !instance_lock_held(paths)? {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL_INTERVAL.min(deadline - now));
        }
    }

    /// 等 socket 可连（上限 `timeout`）。
    fn wait_ready(paths: &RemotePaths, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if socket_connectable(&paths.socket) {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                bail!(
                    "the remote app-server did not start listening on {} within {}s (see {})",
                    paths.socket.display(),
                    timeout.as_secs(),
                    paths.log_path().display()
                );
            }
            std::thread::sleep(POLL_INTERVAL.min(deadline - now));
        }
    }

    // -------------------------------------------------------------- 派生进程

    /// 派生常驻进程，返回它的 pid（不等待它退出）。
    ///
    /// - `setsid`：新会话的首领，SSH 断开时打到本进程会话/进程组的信号碰不到它
    ///   （与 `yi-agent-supervisors` 的 daemon 同一手法，spec §2）；
    /// - `stdin`/`stdout` 接 `/dev/null`、`stderr` 追加到
    ///   `<instance_home>/logs/remote-app-server.log`（超过 10 MiB 先轮转成 `.1`）。
    pub(super) fn spawn_daemon(plan: &AttachPlan, log_path: &Path) -> Result<u32> {
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .with_context(|| format!("failed to open {}", log_path.display()))?;

        let mut command = std::process::Command::new(&plan.command.program);
        command
            .args(&plan.command.args)
            .envs(
                plan.command
                    .envs
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(log));

        // SAFETY: `pre_exec` 只在 fork 与 exec 之间跑 `setsid`（它在异步信号安全的
        // 白名单内），闭包不碰任何共享状态。
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = command.spawn()?;
        let pid = child.id();
        // 不在这里 wait：`attach` 会活整条 SSH 会话，常驻进程先退出时若不回收，
        // 这个 pid 会变成僵尸一直挂着。交给一个只做 `wait` 的线程收尸。
        std::thread::Builder::new()
            .name("remote-app-server-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            })
            .context("failed to spawn the remote app-server reaper thread")?;
        Ok(pid)
    }

    /// 日志超过 [`LOG_ROTATE_BYTES`] 就改名成 `*.1`（旧的 `.1` 直接丢弃）。
    fn rotate_log(log_path: &Path) -> Result<()> {
        let len = match std::fs::metadata(log_path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to stat {}", log_path.display()));
            }
        };
        if len <= LOG_ROTATE_BYTES {
            return Ok(());
        }
        let mut rotated = log_path.as_os_str().to_os_string();
        rotated.push(".1");
        let rotated = PathBuf::from(rotated);
        std::fs::rename(log_path, &rotated).with_context(|| {
            format!(
                "failed to rotate {} to {}",
                log_path.display(),
                rotated.display()
            )
        })?;
        Ok(())
    }

    // ------------------------------------------------------------ 双向转发

    /// 转发是怎么结束的。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum PumpEnd {
        /// 本进程 stdin 到了 EOF（SSH 断开 / 桌面关掉侧车）：正常收尾。
        ClientEof,
        /// socket 那一端关了：常驻进程没了，这不是正常收尾。
        ServerEof,
    }

    /// 连上 UDS，双向转发本进程的 stdin/stdout。
    async fn pump_stdio(socket: &Path) -> Result<PumpEnd> {
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .with_context(|| format!("failed to connect to {}", socket.display()))?;
        let (from_server, to_server) = stream.into_split();
        pump_both_ways(
            tokio::io::stdin(),
            to_server,
            from_server,
            tokio::io::stdout(),
        )
        .await
        .with_context(|| format!("relay to {} failed", socket.display()))
    }

    /// 把 `stdin` 抄进 `to_server`，同时把 `from_server` 抄进 `stdout`；任一端结束
    /// 就整体结束（spec §3.2.2：任意一端 EOF/错误即退出）。
    ///
    /// 抄的是字节流而不是行：NDJSON 帧原样透传，不引入额外缓冲，也不给帧做二次
    /// 解析（帧大小的上限由 UDS 那侧的 `MessageReader` 管）。
    ///
    /// 参数是泛型的只为了可测：生产传 `tokio::io::stdin()` / `stdout()` 与 UDS 的
    /// 两半，测试传 `tokio::io::duplex` 的几对端。
    pub(super) async fn pump_both_ways<SR, SW, RR, RW>(
        mut stdin: SR,
        mut to_server: SW,
        mut from_server: RR,
        mut stdout: RW,
    ) -> std::io::Result<PumpEnd>
    where
        SR: AsyncRead + Unpin,
        SW: AsyncWrite + Unpin,
        RR: AsyncRead + Unpin,
        RW: AsyncWrite + Unpin,
    {
        let end = tokio::select! {
            copied = tokio::io::copy(&mut stdin, &mut to_server) => {
                copied?;
                PumpEnd::ClientEof
            }
            copied = tokio::io::copy(&mut from_server, &mut stdout) => {
                copied?;
                PumpEnd::ServerEof
            }
        };
        // 退出前把 stdout 里可能还挂着的字节刷出去（stdout 无缓冲时这是空操作）。
        let _ = stdout.flush().await;
        Ok(end)
    }
}

#[cfg(unix)]
pub(crate) use imp::{run_attach, run_stop};

#[cfg(not(unix))]
pub(crate) fn run_attach(socket: Option<std::path::PathBuf>, replace: bool) -> anyhow::Result<()> {
    let _ = (socket, replace);
    anyhow::bail!(
        "`app-server attach` drives a Unix domain socket and is only supported on Unix platforms"
    )
}

#[cfg(not(unix))]
pub(crate) fn run_stop(socket: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    let _ = socket;
    anyhow::bail!(
        "`app-server stop` drives a Unix domain socket and is only supported on Unix platforms"
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::imp::*;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};
    use yi_agent_app_server::unix::{RemoteServerMeta, remote_server_meta_path};

    /// 桩常驻进程的 socket 路径（父进程通过 [`DaemonCommand`] 的 env 传下去）。
    const STUB_SOCKET_ENV: &str = "YI_REMOTE_ATTACH_STUB_SOCKET";
    /// 桩常驻进程的入口用例名。libtest 子串过滤器用它，名字唯一即只跑这一个。
    const STUB_ENTRY: &str = "stub_remote_daemon_entry";
    /// 桩常驻进程的「启动延迟」毫秒数：拿了实例锁之后先睡这么久再写 meta / bind，
    /// 用来模拟 `serve_unix` 里「拿锁 → bind → 写 meta」之间那段窗口。
    const STUB_DELAY_ENV: &str = "YI_REMOTE_ATTACH_STUB_DELAY_MS";

    /// 独立 tempdir：不碰开发者真实的 `$HOME/.yi-agent`。
    ///
    /// 用最短的系统 tmp 根：UDS 路径上限是 104 字节（macOS）/ 108 字节（Linux），
    /// `tempfile::tempdir()` 默认落在 `/var/folders/...` 的长路径下，加上
    /// `<home>/remote-app-server.sock` 很容易顶到上限。
    fn test_tempdir(prefix: &str) -> tempfile::TempDir {
        let base = if Path::new("/private/tmp").is_dir() {
            Path::new("/private/tmp")
        } else {
            Path::new("/tmp")
        };
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(base)
            .expect("create temp dir")
    }

    /// 把「派生什么」指向桩常驻进程：重执行本测试二进制，只跑 [`STUB_ENTRY`]。
    ///
    /// 派生本身仍走生产的 `spawn_daemon`（`setsid`、`Stdio::null()`、日志重定向、
    /// 日志轮转都在里面），所以本文件对 `setsid` 的断言测的是生产代码，不是测试
    /// 自己的启动代码。
    fn stub_command(socket: &Path) -> DaemonCommand {
        stub_command_with_delay(socket, 0)
    }

    fn stub_command_with_delay(socket: &Path, delay_ms: u64) -> DaemonCommand {
        let mut envs = vec![(
            STUB_SOCKET_ENV.to_string(),
            socket.to_string_lossy().into_owned(),
        )];
        if delay_ms > 0 {
            envs.push((STUB_DELAY_ENV.to_string(), delay_ms.to_string()));
        }
        DaemonCommand {
            program: std::env::current_exe().expect("test binary path"),
            args: vec![
                std::ffi::OsString::from(STUB_ENTRY),
                std::ffi::OsString::from("--nocapture"),
            ],
            envs,
        }
    }

    fn test_plan(dir: &tempfile::TempDir, replace: bool) -> AttachPlan {
        let instance_home = dir.path().join("home");
        std::fs::create_dir_all(&instance_home).expect("create instance home");
        let socket = instance_home.join("remote-app-server.sock");
        AttachPlan {
            paths: RemotePaths::resolve(Some(socket.clone())).expect("resolve paths"),
            replace,
            expected_version: env!("CARGO_PKG_VERSION").to_string(),
            command: stub_command(&socket),
        }
    }

    /// 进程是否还在（`kill(pid, 0)`）。僵尸也算「还在」——调用方要么等，
    /// 要么先确认 pid 已被回收。
    fn process_alive(pid: u32) -> bool {
        // SAFETY: `kill` 只读整数参数。
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn session_id(pid: u32) -> libc::pid_t {
        // SAFETY: `getsid` 只读整数参数。
        unsafe { libc::getsid(pid as libc::pid_t) }
    }

    /// 等实例锁被某个进程持有（上限 5s），否则断言失败。
    fn wait_until_instance_locked(paths: &RemotePaths) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if instance_lock_held(paths).expect("probe instance lock") {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no process took the instance lock within 5s");
    }

    /// 等 `pid` 真的从进程表消失（上限 5s），否则断言失败。
    fn wait_until_gone(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !process_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("pid {pid} was still alive after 5s");
    }

    /// 测试收尸：桩进程是 `setsid` 起的（新会话），nextest 的进程组清扫抓不到它。
    /// 断言失败时若不管，开发机上就会留下一排活着的桩进程。
    struct DaemonGuard {
        pids: Vec<u32>,
    }

    impl DaemonGuard {
        fn new() -> Self {
            Self { pids: Vec::new() }
        }

        fn track(&mut self, pid: u32) -> u32 {
            self.pids.push(pid);
            pid
        }
    }

    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            for pid in &self.pids {
                // SAFETY: `kill` 只读整数参数。
                unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && self.pids.iter().any(|pid| process_alive(*pid)) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// 测试替身：把本测试二进制重执行成一只「桩常驻 app-server」。
    ///
    /// 平时（没有 [`STUB_SOCKET_ENV`]）它是个立刻返回的普通用例；被 `attach` 派生
    /// 时它做真常驻进程的关键三件事——拿实例锁、写 `meta.json`、绑 UDS——然后等
    /// `SIGTERM` 退出并清理现场。`ensure_remote_server` / `stop_remote_server` 的每条
    /// 分支因此都能在**真进程**上验，且全程在 tempdir 里。
    #[test]
    fn stub_remote_daemon_entry() {
        let Some(socket) = std::env::var_os(STUB_SOCKET_ENV) else {
            return;
        };
        let paths = RemotePaths::resolve(Some(PathBuf::from(socket))).expect("resolve stub paths");

        // 实例锁：拿不到说明已有活着的实例，与真 daemon 一样立刻退出。
        let Ok(yi_agent_paths::flock::TryLockOutcome::Acquired(_lock)) =
            yi_agent_paths::flock::try_lock(&paths.lock_path())
        else {
            return;
        };

        if let Ok(ms) = std::env::var(STUB_DELAY_ENV) {
            let ms: u64 = ms.parse().unwrap_or(0);
            std::thread::sleep(Duration::from_millis(ms));
        }

        // meta 先于 bind：调用方「socket 可连 ⇒ meta 已就绪」的假设才成立。
        let meta = RemoteServerMeta {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: paths.socket.to_string_lossy().into_owned(),
            started_at: 0,
        };
        let meta_path = remote_server_meta_path(&paths.instance_home);
        let tmp = meta_path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string(&meta).expect("serialize meta"))
            .expect("write meta tmp");
        yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, &meta_path).expect("publish meta");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("stub runtime");
        rt.block_on(async {
            let listener = tokio::net::UnixListener::bind(&paths.socket).expect("bind stub socket");
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("install SIGTERM handler");
            loop {
                tokio::select! {
                    _ = terminate.recv() => break,
                    accepted = listener.accept() => {
                        // 探活连接：接了就够（生产只 connect + drop）。流立刻丢掉，
                        // 别让 accept 循环被未读的数据拖住。
                        let _ = accepted;
                    }
                }
            }
        });

        let _ = std::fs::remove_file(&paths.socket);
        let _ = std::fs::remove_file(remote_server_meta_path(&paths.instance_home));
    }

    #[test]
    fn attach_spawns_detached_server_and_reuses_same_pid_on_second_attach() {
        let dir = test_tempdir("yi-attach-spawn");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();

        let first = ensure_remote_server(&plan).expect("first attach must start the server");
        daemons.track(first);

        // `setsid` 生效：常驻进程在自己的会话里，SSH 那条链上的进程组信号带不走它。
        let child_sid = session_id(first);
        assert!(child_sid > 0, "getsid({first}) failed: {child_sid}");
        assert_ne!(
            child_sid,
            session_id(0),
            "the daemon must lead its own session, otherwise SSH teardown kills it"
        );

        // 就绪之后：实例锁被持、socket 可连、meta 指向这个 pid。
        assert!(instance_lock_held(&plan.paths).unwrap());
        assert!(socket_connectable(&plan.paths.socket));
        assert_eq!(read_meta(&plan.paths).unwrap().expect("meta").pid, first);

        let second = ensure_remote_server(&plan).expect("second attach must reuse");
        assert_eq!(
            second, first,
            "a healthy same-version instance must be reused verbatim"
        );
    }

    /// 实例正处在「已拿实例锁、还没写 meta / 还没 bind」的启动窗口时，`attach`
    /// 要等它就绪并复用它——既不能报「meta 缺失」，也不能另派生一个。
    #[test]
    fn attach_waits_for_a_starting_instance_instead_of_bailing_or_spawning_a_second_one() {
        let dir = test_tempdir("yi-attach-settle");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();

        // 先自己起一只「慢启动」的桩：它拿锁后睡 400ms 才写 meta / bind，正好
        // 落在 `serve_unix` 的「拿锁 → bind → chmod → 写 meta」窗口里。
        let slow_start = AttachPlan {
            command: stub_command_with_delay(&plan.paths.socket, 400),
            ..plan.clone()
        };
        let starting = spawn_daemon(&slow_start, &plan.paths.log_path()).expect("start slow stub");
        daemons.track(starting);
        wait_until_instance_locked(&plan.paths);
        assert!(
            !plan.paths.meta_path().exists(),
            "the slow stub must still be inside its startup window"
        );

        let pid = ensure_remote_server(&plan).expect("attach must wait for the starting instance");
        assert_eq!(
            pid, starting,
            "the starting instance must be reused, not replaced or duplicated"
        );
    }

    #[test]
    fn attach_replace_restarts_running_server_with_new_pid() {
        let dir = test_tempdir("yi-attach-replace");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();

        let first = ensure_remote_server(&plan).expect("first attach");
        daemons.track(first);

        let replaced = AttachPlan {
            replace: true,
            ..plan.clone()
        };
        let second = ensure_remote_server(&replaced).expect("attach --replace");
        daemons.track(second);

        assert_ne!(second, first, "`--replace` must bring up a new daemon");
        wait_until_gone(first);
        assert_eq!(read_meta(&plan.paths).unwrap().expect("meta").pid, second);
        assert!(socket_connectable(&plan.paths.socket));
    }

    #[test]
    fn attach_restarts_server_when_the_running_version_differs() {
        let dir = test_tempdir("yi-attach-version");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();

        let first = ensure_remote_server(&plan).expect("first attach");
        daemons.track(first);

        // 模拟「跑着的是别的版本」：期望版本与 meta 里的不一致 ⇒ 必须换掉。
        let newer = AttachPlan {
            expected_version: "0.0.0-newer".to_string(),
            ..plan.clone()
        };
        let second = ensure_remote_server(&newer).expect("version mismatch attach");
        daemons.track(second);

        assert_ne!(second, first, "a version mismatch must restart the daemon");
        wait_until_gone(first);
    }

    #[test]
    fn concurrent_attach_spawns_only_one_server() {
        let dir = test_tempdir("yi-attach-concurrent");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();
        let barrier = Arc::new(Barrier::new(2));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let plan = plan.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_remote_server(&plan)
                })
            })
            .collect();

        let mut pids = Vec::new();
        for handle in handles {
            let pid = handle
                .join()
                .expect("attach thread must not panic")
                .expect("ensure_remote_server");
            daemons.track(pid);
            pids.push(pid);
        }

        assert_eq!(
            pids[0], pids[1],
            "two concurrent attaches must converge on one daemon"
        );
        assert_eq!(read_meta(&plan.paths).unwrap().expect("meta").pid, pids[0]);
    }

    #[test]
    fn stop_terminates_running_server_and_is_idempotent() {
        let dir = test_tempdir("yi-attach-stop");
        let plan = test_plan(&dir, false);
        let mut daemons = DaemonGuard::new();

        let pid = ensure_remote_server(&plan).expect("first attach");
        daemons.track(pid);
        assert!(instance_lock_held(&plan.paths).unwrap());

        stop_remote_server(&plan.paths).expect("stop must succeed");
        assert!(
            !instance_lock_held(&plan.paths).unwrap(),
            "stopping must release the instance lock"
        );
        wait_until_gone(pid);
        assert!(
            !plan.paths.socket.exists(),
            "a stopped instance must leave no socket behind"
        );
        assert!(
            !plan.paths.meta_path().exists(),
            "a stopped instance must leave no meta behind"
        );

        // 幂等：没在跑的时候再 stop 一次仍然 Ok（TP 侧按退出码 0 判成功）。
        stop_remote_server(&plan.paths).expect("second stop must be a no-op");
    }

    #[test]
    fn attach_relays_stdin_to_socket_and_socket_to_stdout() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            // 客户端 stdin（测试写）→ 转发器读
            let (mut stdin_peer, stdin_read) = tokio::io::duplex(64);
            // 转发器写 → 假 server 读
            let (to_server, mut server_reads) = tokio::io::duplex(64);
            // 假 server 写 → 转发器读
            let (mut server_writes, from_server) = tokio::io::duplex(64);
            // 转发器写 → 客户端 stdout（测试读）
            let (stdout_write, mut stdout_peer) = tokio::io::duplex(64);

            let pump = tokio::spawn(pump_both_ways(
                stdin_read,
                to_server,
                from_server,
                stdout_write,
            ));

            let request = b"{\"jsonrpc\":\"2.0\",\"id\":1}\n";
            stdin_peer.write_all(request).await.unwrap();
            let mut buf = vec![0u8; request.len()];
            server_reads.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, request, "stdin must reach the socket byte for byte");

            let response = b"{\"id\":1,\"result\":{}}\n";
            server_writes.write_all(response).await.unwrap();
            let mut buf = vec![0u8; response.len()];
            stdout_peer.read_exact(&mut buf).await.unwrap();
            assert_eq!(
                &buf, response,
                "socket frames must reach stdout byte for byte"
            );

            // 客户端 EOF ⇒ 转发结束（attach 随 SSH 断连退出）。
            drop(stdin_peer);
            let end = pump.await.expect("pump task").expect("pump");
            assert_eq!(end, PumpEnd::ClientEof);
        });
    }
}
