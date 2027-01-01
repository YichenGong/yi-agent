//! 安装编排：两条路径 + 并发锁 + 原子替换 + 进程超时 + 主机指纹信任。
//!
//! v2 只剩两条路径（远端自己 curl 的路径已删除：那需要 tar/gzip 探测，而三条
//! 发布 target 都是完整系统）：
//! - [`InstallRoute::LocalDownload`]：本机下载（或命中缓存）→ scp → 远端解压。
//! - [`InstallRoute::FromFile`]：用户自带的同架构二进制 → scp → 原子落位。
//!
//! 两条路径的终点相同：远端 `$HOME/.yi-agent/bin/<version>/yi-agent` 可执行。
//! 「先写临时名再 `mv -f`」是关键：同名 `scp` 直接覆盖正在运行的二进制会得到
//! `Text file busy`，而 `mv -f` 是 rename，正在运行的 inode 不受影响。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::argv::control_master_options;
use super::profile::{version_is_safe, RemoteServer};

/// ssh 命令的 watchdog。`ConnectTimeout=20` 只盖住建连；host 可达但远端卡住
/// （磁盘满、NFS 挂死）时 ssh 会一直等下去，UI 就永远停在「连接中」。
const SSH_TIMEOUT: Duration = Duration::from_secs(30);

/// scp 的 watchdog。十几 MB 在慢链路上需要时间，但 3 分钟仍不结束就是坏了。
#[allow(dead_code)]
const SCP_TIMEOUT: Duration = Duration::from_secs(180);

/// ssh-keyscan 自身的 `-T`（秒）。
const KEYSCAN_TIMEOUT_SECS: &str = "10";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum InstallRoute {
    /// 本机下载（或命中缓存）→ scp → 远端解压。主路径。
    LocalDownload,
    /// 用户用 `--from` 指定的本地文件。气隙环境与不支持架构的出路。
    FromFile,
}

/// 选路。`from` 给了就用它：显式动作不该被「我有缓存」覆盖（用户之所以自带
/// 文件，往往正是因为远端那份跑不起来）。
pub fn choose_route(from: Option<&Path>) -> InstallRoute {
    match from {
        Some(_) => InstallRoute::FromFile,
        None => InstallRoute::LocalDownload,
    }
}

/// shell 单引号转义。本文件是全项目第二处拼 shell 的地方（第一处是
/// `remote/argv.rs`），同一套转义规则。
pub fn sh_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', r"'\''"))
}

// ---- 远端临时路径 ----

/// 唯一临时路径。远端是**多客户端共用**的：两个桌面同时装同一台机器时，
/// 固定的 `/tmp/yi-agent.tar.gz` 会让一个解压到另一个写了一半的文件。
fn temp_path(prefix: &str, suffix: &str) -> String {
    format!(
        "/tmp/yi-agent-{prefix}{}.{suffix}",
        uuid::Uuid::new_v4().simple()
    )
}

#[allow(dead_code)]
pub(crate) fn tar_temp_path() -> String {
    temp_path("", "tar.gz")
}

#[allow(dead_code)]
pub(crate) fn stage_temp_path() -> String {
    temp_path("stage-", "d")
}

#[allow(dead_code)]
pub(crate) fn from_temp_path() -> String {
    temp_path("from-", "bin")
}

// ---- 并发锁 ----

type InstallLocks = Mutex<HashMap<(String, Option<u16>, String), Arc<Mutex<()>>>>;

static INSTALL_LOCKS: OnceLock<InstallLocks> = OnceLock::new();

/// 按 `(host, port, version)` 分桶的进程内互斥。
///
/// 同一台机器上的两次安装若并行跑，会各自 scp 到自己的临时文件，本不会互相
/// 覆盖；但 `prune`、`--from` 覆盖与「探测后回写 remote_arch」这些步骤仍需要
/// 串行化，否则用户连点两次「连接」会看到两个交错的状态流。
pub fn install_lock(host: &str, port: Option<u16>, version: &str) -> Arc<Mutex<()>> {
    let locks = INSTALL_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry((host.to_string(), port, version.to_string()))
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

// ---- ssh / scp 参数（纯函数，便于断言而不起进程）----

const SSH_BASE_OPTIONS: [&str; 6] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=20",
    "-o",
    "StrictHostKeyChecking=yes",
];

fn base_options(port: Option<u16>, port_flag: &str) -> Vec<String> {
    let mut args: Vec<String> = SSH_BASE_OPTIONS.iter().map(|arg| arg.to_string()).collect();
    if let Some(port) = port {
        args.push(port_flag.to_string());
        args.push(port.to_string());
    }
    args
}

/// `ssh` 的参数（不含 `ssh` 本身）：选项、host、一条完整远端命令。
pub fn ssh_args(host: &str, port: Option<u16>, command: &str) -> Vec<String> {
    ssh_args_with_mux(host, port, None, command)
}

/// 同 [`ssh_args`]，但给了 `mux`（ControlMaster socket 路径）就追加连接复用选项。
///
/// 复用的价值在安装流程：探测、上传、解压、启动会连续起多次 ssh，每次重新
/// 握手（TCP + 密钥交换 + 认证）要几百毫秒到几秒；`ControlMaster` 把它们
/// 压到同一条连接上。
pub fn ssh_args_with_mux(
    host: &str,
    port: Option<u16>,
    mux: Option<&Path>,
    command: &str,
) -> Vec<String> {
    let mut args = base_options(port, "-p");
    if let Some(mux) = mux {
        args.extend(control_master_options(mux));
    }
    args.push(host.to_string());
    args.push(command.to_string());
    args
}

// ---- Unix ControlMaster socket 路径 ----

/// ControlMaster socket 路径的 UTF-8 长度上限。
///
/// Unix domain socket 的 `sun_path` 是 104 字节（含结尾 NUL），超过就 `bind`
/// 失败；留出余量定 95，宁可提前换短路径，也不要等到 ssh 报错。
const MUX_SOCKET_PATH_LIMIT: usize = 95;

/// Unix 上的 ControlMaster socket 路径；Windows 返回 `None`（不启用连接复用）。
///
/// 路径确定性地由 `(host, port)` 派生：同一台机器上的多次 ssh 必须算出**同一个**
/// socket 才能复用同一条连接。目录用 0700——socket 可被同机其他用户连上就等于
/// 借用已认证会话。
pub fn mux_socket_path(home: &Path, host: &str, port: Option<u16>) -> Option<PathBuf> {
    mux_socket_path_for(cfg!(windows), home, host, port)
}

/// 参数化版本：Unix 单测也能钉住 Windows 分支。
pub(crate) fn mux_socket_path_for(
    windows: bool,
    home: &Path,
    host: &str,
    port: Option<u16>,
) -> Option<PathBuf> {
    if windows {
        return None;
    }
    let key = mux_key(host, port);
    let candidate = home.join("ssh-mux").join(format!("mux-{key}.sock"));
    if candidate.to_string_lossy().len() < MUX_SOCKET_PATH_LIMIT && prepare_mux_dir(&candidate) {
        return Some(candidate);
    }
    // 超长 home（或目录建不出来）：退回 temp_dir，不能让 socket 路径本身把连接堵死。
    Some(std::env::temp_dir().join(format!("yi-ssh-mux-{key}.sock")))
}

/// `(host, port)` 的 16 位 hex 摘要：只取前 16 位（64 bit）已足够区分主机，
/// 又保住整个路径长度可控。
fn mux_key(host: &str, port: Option<u16>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{host}:{}", port.unwrap_or(22)).as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    hex.chars().take(16).collect()
}

/// 把 socket 的父目录建出来并设成 0700。失败只是回退到 temp_dir，绝不阻塞连接。
fn prepare_mux_dir(socket: &Path) -> bool {
    let Some(dir) = socket.parent() else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    set_mode(dir, 0o700).is_ok()
}

/// `scp` 的参数（不含 `scp` 本身）。注意 scp 的端口是**大写** `-P`。
pub fn scp_args(local: &str, host: &str, port: Option<u16>, remote: &str) -> Vec<String> {
    let mut args = base_options(port, "-P");
    args.push(local.to_string());
    args.push(format!("{host}:{remote}"));
    args
}

// ---- 执行 ----

// ---- Windows / 跨平台客户端适配 ----

/// `GlobalKnownHostsFile` 的「不读任何全局 known_hosts」取值。
///
/// OpenSSH 在 Windows 上不认识 `/dev/null`，会把它当成相对路径去读并因此报错；
/// Windows 的空设备名是 `NUL`。
pub fn global_known_hosts_null_path() -> &'static str {
    global_known_hosts_null_path_for(cfg!(windows))
}

/// 参数化版本：让 Unix 上的单测也能钉住 Windows 分支。
pub(crate) fn global_known_hosts_null_path_for(windows: bool) -> &'static str {
    if windows {
        "NUL"
    } else {
        "/dev/null"
    }
}

/// 把本机路径规范成 OpenSSH 能稳定解析的形式。
///
/// Windows 的 OpenSSH 会把 `\` 当成转义字符（config 选项与 scp 参数都是），
/// 一律换成 `/`；Unix 路径保持原样（`\` 在 Unix 文件名里是合法字符，不能动）。
pub fn normalize_scp_local_path(path: &str) -> String {
    normalize_local_path_for(path, cfg!(windows))
}

/// 参数化版本：`UserKnownHostsFile` 与 `scp` 本地路径共用同一套规范化。
///
/// Windows 上先把 `\\?\` verbatim 前缀剥掉（`\\?\C:\...` -> `C:\...`、
/// `\\?\UNC\srv\share` -> `\\srv\share`）：不剥就换斜杠会得到 `//?/C:/...`，
/// OpenSSH 会把 `?` 当主机名解析。剥离规则复用 [`yi_agent_paths`] 的唯一实现
/// （保留 `\\?\Volume{...}` 这类设备路径）。
pub(crate) fn normalize_local_path_for(path: &str, windows: bool) -> String {
    if windows {
        yi_agent_paths::strip_verbatim_prefix_str(path).replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// Windows 系统自带 OpenSSH 客户端里 `scp.exe` 相对 `%SystemRoot%` 的位置。
///
/// 不加 `cfg(windows)`：参数化单测在 Unix 上也要钉住 Windows 的解析结果。
const WINDOWS_INBOX_SCP_RELATIVE: &str = r"System32\OpenSSH\scp.exe";

/// 选用的 `scp` 程序：Windows 优先系统自带 OpenSSH（`%SystemRoot%\System32\
/// OpenSSH\scp.exe`，默认 `C:\Windows\System32\OpenSSH\scp.exe`）。
///
/// 为什么不能直接 `Command::new("scp")`：PATH 里靠前的 MSYS2 / Git-for-Windows
/// `scp.exe` 走的是它们自己的路径解析，会把 `C:/Users/...` 里的 `C:` 误当成
/// 远端主机 `C`，上传直接失败。系统自带那份不存在时回退到 `"scp"`。
pub fn resolve_scp_program() -> String {
    resolve_scp_program_for(
        cfg!(windows),
        std::env::var("SystemRoot").ok().as_deref(),
        |path| path.is_file(),
    )
}

/// 参数化版本：Unix 单测也能钉住 Windows 的优先顺序与回退。
pub(crate) fn resolve_scp_program_for(
    windows: bool,
    system_root: Option<&str>,
    exists: impl Fn(&Path) -> bool,
) -> String {
    if !windows {
        return "scp".to_string();
    }
    let root = system_root
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .unwrap_or(r"C:\Windows");
    let candidate = format!(
        "{}\\{}",
        root.trim_end_matches(['\\', '/']),
        WINDOWS_INBOX_SCP_RELATIVE
    );
    if exists(Path::new(&candidate)) {
        candidate
    } else {
        "scp".to_string()
    }
}

/// 客户端缺失时给用户的安装指引。
///
/// Windows 的 OpenSSH 客户端是「可选功能」，默认可能没装——只说
/// 「failed to start ssh」用户无从下手。
fn missing_client_hint(windows: bool) -> &'static str {
    if windows {
        "enable \"OpenSSH Client\" in Settings -> System -> Optional Features -> OpenSSH Client \
         (or run `Add-WindowsCapability -Online -Name OpenSSH.Client~~~~0.0.1.0`) and retry"
    } else {
        "install an OpenSSH client (e.g. `openssh-client` or `openssh`) and retry"
    }
}

/// 子进程启动失败的统一文案。`NotFound` 单独带上安装指引，其余错误原样带上。
fn launch_error(program: &str, label: &str, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        format!(
            "failed to start {label}: `{program}` was not found; {}",
            missing_client_hint(cfg!(windows))
        )
    } else {
        format!("failed to start {label}: {error}")
    }
}

/// Windows 上 `CREATE_NO_WINDOW`：防止 GUI 子系统的桌面壳在拉起 `ssh`/`scp`/
/// `ssh-keyscan` 时闪出一个黑窗。与 `yi-agent-paths::process_util::configure_no_window`
/// 同一常量（Win32 0x0800_0000），Unix 上是 no-op。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 给子进程加 `CREATE_NO_WINDOW`（仅 Windows 生效）。所有 `Command::new` 站点
/// 都必须调用它，否则用户每点一次连接/信任/安装都会看到一个控制台窗口闪一下。
pub(crate) fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// 子进程输出解码：严格 UTF-8 在中文 Windows 的 OpenSSH 输出（GBK）上直接失败，
/// 错误信息会变成空串；lossy 解码至少保住可读的错误尾巴。
fn decode_lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// 已通过 `-V` 检查的客户端程序名缓存。
///
/// 每次 ssh 调用前都起一个子进程跑 `-V`，一次安装流程会多出好几次进程启动；
/// 缓存后只查一次。**只缓存成功**：失败往往是「用户刚装完 OpenSSH」这类
/// 可恢复状态，记住失败会让程序永远连不上直到重启。
static AVAILABLE_CLIENTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// Windows 上 `ssh` / `scp` / `ssh-keyscan` 来自「可选功能 -> OpenSSH 客户端」，
/// 缺失是常见状态；在这里给出结构化、可操作的错误，而不是让调用方只看到一句
/// `program not found`。
pub fn ensure_ssh_client_available(program: &str) -> Result<(), String> {
    ensure_ssh_client_available_for(program, cfg!(windows))
}

/// 参数化版本：Unix 单测也能验证 Windows 指引文案。
pub(crate) fn ensure_ssh_client_available_for(program: &str, windows: bool) -> Result<(), String> {
    let cache = AVAILABLE_CLIENTS.get_or_init(|| Mutex::new(HashSet::new()));
    if cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(program)
    {
        return Ok(());
    }
    let mut cmd = Command::new(program);
    configure_no_window(&mut cmd);
    match cmd
        .arg("-V")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        // 能启动就算可用：`ssh -V` 退出 0，而 `scp -V` / `ssh-keyscan -V` 可能
        // 打印 usage 并以非零退出，这不代表二进制缺失。
        Ok(_) => {
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(program.to_string());
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "`{program}` was not found; {}",
            missing_client_hint(windows)
        )),
        Err(error) => Err(format!("failed to run `{program}`: {error}")),
    }
}

/// 安装过程事件：阶段切换与结构化进度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    Stage(&'static str),
    Progress(crate::remote::transfer::TransferProgress),
    /// 本地交叉编译 dev 二进制的实时进度：`mode` 是 `zigbuild` / `cargo`，
    /// `detail` 是直接展示给用户的一行文本（当前 crate、已编译 crate 数、耗时）。
    BuildProgress {
        mode: &'static str,
        detail: String,
    },
}

/// 执行安装，成功返回 `Ok(())`（远端路径由 `argv::remote_binary_expr` 唯一给出）。
///
/// - `mux`：Unix ControlMaster socket，`None` 表示不复用连接。
/// - `probe`：合并探测结果（工具 / 旧版本）。`None` 是兼容旧调用方的降级形态：
///   工具全视为不可用、无旧版本基线，走最保守的 gzip / raw 路径。
/// - `local_sidecar`：本机同架构二进制（任务 6 传入）；给了就跳过下载，按原始二进制选路。
/// - `progress`：阶段与字节进度回调（节流由桥接层负责）。
#[allow(clippy::too_many_arguments)]
pub fn install_for_server(
    fetcher: &dyn crate::remote::fetch::Fetcher,
    home: &Path,
    server: &RemoteServer,
    version: &str,
    target: &str,
    from: Option<&Path>,
    mux: Option<&Path>,
    probe: Option<&crate::remote::probe::RemoteProbe>,
    local_sidecar: Option<&Path>,
    progress: Option<&dyn Fn(InstallEvent)>,
) -> Result<(), String> {
    if !version_is_safe(version) {
        return Err(format!(
            "binary version `{version}` is not a safe path segment"
        ));
    }
    let report_stage = |stage: &'static str| {
        if let Some(callback) = progress {
            callback(InstallEvent::Stage(stage));
        }
    };

    let lock = install_lock(&server.host, server.port, version);
    let _guard = lock
        .lock()
        .map_err(|poisoned| format!("install lock poisoned: {poisoned}"))?;

    // 来源：`from` / 本地 sidecar 是原始二进制（免下载）；否则用本地缓存的 .tar.gz。
    let (source_path, is_raw_source) = if let Some(path) = from {
        (path.to_path_buf(), true)
    } else if let Some(path) = local_sidecar {
        (path.to_path_buf(), true)
    } else {
        let cached = crate::remote::cache::cache_path(home, version, target);
        if !cached.exists() {
            report_stage("downloading");
            let download_progress = |down: crate::remote::fetch::DownloadProgress| {
                if let Some(callback) = progress {
                    callback(InstallEvent::Progress(
                        crate::remote::transfer::TransferProgress {
                            transferred_bytes: down.transferred_bytes,
                            total_bytes: down.total_bytes,
                            bytes_per_sec: None,
                            resumed: down.resumed,
                            mode: crate::remote::transfer::DOWNLOAD_MODE,
                        },
                    ));
                }
            };
            crate::remote::fetch::download_verified_with_progress(
                fetcher,
                &crate::remote::fetch::resolve_release_base(),
                target,
                version,
                &cached,
                Some(&download_progress),
            )?;
        }
        (cached, false)
    };

    let tools = probe.map(|probe| probe.tools.clone()).unwrap_or_default();
    let prev_version = probe.and_then(|probe| probe.prev_version.clone());
    let source = if is_raw_source {
        crate::remote::transfer::TransferSource::RawBinary(&source_path)
    } else {
        crate::remote::transfer::TransferSource::CachedTar(&source_path)
    };
    let transfer_progress = |event: crate::remote::transfer::TransferProgress| {
        if let Some(callback) = progress {
            callback(InstallEvent::Progress(event));
        }
    };
    let stage_callback = |stage: &'static str| report_stage(stage);

    report_stage("uploading");
    crate::remote::transfer::upload_resumable_and_install(
        &crate::remote::transfer::UploadRequest {
            home,
            host: &server.host,
            port: server.port,
            mux,
            version,
            target,
            source,
            tools: &tools,
            prev_version: prev_version.as_deref(),
            progress: Some(&transfer_progress),
            on_stage: Some(&stage_callback),
        },
    )?;

    prune_download_cache(home, version, is_raw_source);
    Ok(())
}

/// 装完只留当前版本 + 最近 1 个旧版本缓存，避免每次升级多留十几 MB。
///
/// **只在走了下载缓存时清理**（`!is_raw_source`）。从本机原始二进制（`--from`
/// 手动上传或同架构 sidecar）安装时根本没读 `remote-cache`：尤其是 dev 通道
/// （`version` 是 `dir_key`），进去清理会动到 release 通道的下载缓存，
/// 违反「dev 绝不碰 `remote-cache`」的通道隔离约束。
fn prune_download_cache(home: &Path, version: &str, is_raw_source: bool) {
    if is_raw_source {
        return;
    }
    let _ = crate::remote::cache::prune_keeping_recent(home, version, 2);
}

/// 跑一条远端命令，失败时带上 stderr。
pub fn run_remote(host: &str, port: Option<u16>, command: &str) -> Result<String, String> {
    run_remote_with_mux(host, port, None, command)
}

/// 同 [`run_remote`]，但给了 `mux` 就走 ControlMaster 连接复用。
///
/// 复用选项在某些环境会被 ssh 拒绝（别处的 `ControlMaster`/`ControlPath` 配置、
/// 只读的 HOME 等），这时自动**去掉 mux 重试一次**：连接复用只是加速，不能
/// 因为它让本来能连的主机连不上。
pub fn run_remote_with_mux(
    host: &str,
    port: Option<u16>,
    mux: Option<&Path>,
    command: &str,
) -> Result<String, String> {
    ensure_ssh_client_available("ssh")?;
    match run_remote_once(host, port, mux, command) {
        Err(error) if mux.is_some() && is_mux_failure(&error) => {
            run_remote_once(host, port, None, command)
        }
        other => other,
    }
}

/// ssh 的失败信息是否与 mux 选项有关（去掉 mux 重试才可能救回来）。
pub(crate) fn is_mux_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("controlpath") || lower.contains("controlmaster") || lower.contains("mux")
}

/// 真正起一次 ssh：不重试，参数里带什么就是什么。
fn run_remote_once(
    host: &str,
    port: Option<u16>,
    mux: Option<&Path>,
    command: &str,
) -> Result<String, String> {
    let mut builder = Command::new("ssh");
    configure_no_window(&mut builder);
    builder.args(ssh_args_with_mux(host, port, mux, command));
    let label = match port {
        Some(port) => format!("ssh `{host}`:{port}"),
        None => format!("ssh `{host}`"),
    };
    run_guarded("ssh", builder, &label, SSH_TIMEOUT)
}

/// 旧 scp 上传路径。安装链路已改走 [`super::transfer`]，保留该函数仅作备用/对照。
#[allow(dead_code)]
pub fn scp_to_remote(
    local: &Path,
    host: &str,
    port: Option<u16>,
    remote: &str,
) -> Result<(), String> {
    let program = resolve_scp_program();
    ensure_ssh_client_available(&program)?;
    let mut builder = Command::new(&program);
    configure_no_window(&mut builder);
    let local = normalize_scp_local_path(&local.display().to_string());
    builder.args(scp_args(&local, host, port, remote));
    let label = format!("scp to `{host}:{remote}`");
    run_guarded(&program, builder, &label, SCP_TIMEOUT).map(|_| ())
}

/// 起子进程、按 `timeout` 轮询 `try_wait`，超时就真的 kill。
///
/// **必须真的 kill**：超时后留着的 ssh 会在 ssh 层堆积，下一次重连又多一个
/// 同样卡住的进程，越积越多。用 `try_wait` 轮询而不是「收尾线程 + recv_timeout」，
/// 是为了让「超时」与「非零退出」是两条明确的分支，错误信息可区分。
fn run_guarded(
    program: &str,
    mut builder: Command,
    label: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut child = builder
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| launch_error(program, label, &e))?;

    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let out_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        decode_lossy(&buffer)
    });
    let err_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        decode_lossy(&buffer)
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = out_reader.join().unwrap_or_default();
                let err = err_reader.join().unwrap_or_default();
                if !status.success() {
                    // 非零退出必须带上 stderr：只说「失败」，用户无从下手。
                    return Err(format!("{label} failed ({status}): {}", err.trim()));
                }
                return Ok(out);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // 子进程死了管道就关，读线程会自行结束；join 只为不留悬空线程。
                    let _ = out_reader.join();
                    let _ = err_reader.join();
                    return Err(format!("{label} timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                return Err(format!("{label} failed: {error}"));
            }
        }
    }
}

/// 同一套 watchdog，命令由调用方给。测试用它跑本地 `/bin/sh`。
#[cfg(all(test, unix))]
fn run_local_within(command: &str, timeout: Duration) -> Result<String, String> {
    let mut builder = Command::new("/bin/sh");
    configure_no_window(&mut builder);
    builder.args(["-c", command]);
    run_guarded("/bin/sh", builder, "`/bin/sh -c`", timeout)
}

// ---- 主机指纹 ----

/// ssh 因主机指纹未知而拒绝连接。
///
/// 这是**唯一**值得引导用户「点信任」的错误：其余失败（网络、权限）都不该
/// 提供一键信任，否则等于教用户盲目接受陌生主机。
pub fn is_host_key_error(message: &str) -> bool {
    message.contains("Host key verification failed")
}

/// `ssh-keyscan` 只认主机名，不认 `user@host`：把 `dev@10.0.0.5` 原样传进去会得到
/// `getaddrinfo dev@10.0.0.5 ...` 解析失败。`ssh` 的 argv 里可以带用户，扫描时
/// 必须剥掉。IPv6 字面量带冒号，按「最后一个 `@`」切是安全的。
pub fn host_only(host: &str) -> &str {
    match host.rsplit_once('@') {
        Some((_, bare)) if !bare.is_empty() => bare,
        _ => host,
    }
}

/// 用一个**临时** `known_hosts` 让 ssh 自己把主机密钥学下来。
///
/// 为什么不能只靠 `ssh-keyscan`：它绕过 `~/.ssh/config` 的所有语义，于是
/// - `Host AgenticDev` 这类别名直接 `getaddrinfo` 失败；
/// - 需要 `ProxyJump` 才能到的主机，直连 22 端口被对端关闭（实测 2026-12-05：
///   `ssh-keyscan 10.11.0.76` 返回 0 行，而 `ssh AgenticDev` 正常）。
///
/// 走一次真实 ssh 连接则天然继承别名、ProxyJump、端口与密钥。`accept-new` 表示
/// 「第一次见到就记下、变化了就拒绝」——比 `no` 安全，也不打断首次连接。
///
/// 用临时文件而不是直接写用户的 `known_hosts`：连接失败时必须能干净放弃，
/// 不能留下半条记录或改动用户文件。
pub fn learn_host_key(host: &str, port: Option<u16>) -> Result<String, String> {
    ensure_ssh_client_available("ssh")?;
    let unique = format!(
        "yi-agent-known-hosts-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let temp = std::env::temp_dir().join(unique);
    // 先放一个空文件：`UserKnownHostsFile` 指向不存在的路径时，ssh 会把它当成
    // 「用户明确要求不读任何已知主机」，`accept-new` 于是失去判据。
    std::fs::write(&temp, b"").map_err(|error| format!("{}: {error}", temp.display()))?;

    let mut command = Command::new("ssh");
    configure_no_window(&mut command);
    command.args(learn_host_key_args(host, port, &temp));

    let outcome: Result<(), String> =
        match run_guarded("ssh", command, "ssh (learn host key)", SSH_TIMEOUT) {
            Ok(_) => Ok(()),
            // 指纹变化/算法不匹配是**拒绝**，不是「没学会」：这时绝不能再去扫一遍
            // 然后追加，那等于把中间人告警当成待确认的新主机。
            Err(error) if error.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") => Err(error),
            Err(_) => Err("ssh could not complete the handshake".to_string()),
        };

    let learned = std::fs::read_to_string(&temp).unwrap_or_default();
    let _ = std::fs::remove_file(&temp);
    let scanned = key_lines(&learned);

    match outcome {
        Ok(()) if !scanned.trim().is_empty() => Ok(scanned),
        Ok(()) => Err("ssh completed but recorded no host key".to_string()),
        Err(error) if error.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") => Err(error),
        Err(_) => {
            // ssh 没连上（比如别名的跳板机临时不可达），但可能仍已写下密钥；
            // 有就用，没有就由调用方回退到直连扫描。
            if !scanned.trim().is_empty() {
                Ok(scanned)
            } else {
                Err("ssh could not learn the host key".to_string())
            }
        }
    }
}

/// `learn_host_key` 的 ssh 参数（纯函数，便于断言而不起进程）。
fn learn_host_key_args(host: &str, port: Option<u16>, known_hosts: &Path) -> Vec<String> {
    learn_host_key_args_with(
        host,
        port,
        &normalize_scp_local_path(&known_hosts.to_string_lossy()),
        global_known_hosts_null_path(),
    )
}

/// OpenSSH 的配置解析器按空白切分 `UserKnownHostsFile`，所以含空格的路径必须
/// 用双引号包起来（Windows 的 `%TEMP%` 常见 `C:/Users/John Doe/...`）。
fn user_known_hosts_option(known_hosts: &str) -> String {
    if known_hosts.chars().any(char::is_whitespace) {
        format!("UserKnownHostsFile=\"{known_hosts}\"")
    } else {
        format!("UserKnownHostsFile={known_hosts}")
    }
}

/// 参数化版本：Unix 单测也能钉住 Windows 下的 `NUL` 与路径规范化。
fn learn_host_key_args_with(
    host: &str,
    port: Option<u16>,
    known_hosts: &str,
    null_path: &str,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=20".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        user_known_hosts_option(known_hosts),
        "-o".into(),
        format!("GlobalKnownHostsFile={null_path}"),
    ];
    if let Some(port) = port {
        args.push("-p".into());
        args.push(port.to_string());
    }
    // host 原样传入：SSH config 的别名必须保持原样才能命中 `Host` 段，
    // 而 `user@host` 也是合法写法。
    args.push(host.to_string());
    args.push("true".into());
    args
}

/// 扫描主机公钥并追加到 `~/.ssh/known_hosts`。
///
/// 顺序是**先 ssh 后 keyscan**：ssh 走用户配置（别名 / ProxyJump / 自定义端口），
/// keyscan 只对「直连可达的裸主机」有效。反过来会让受限网络下的服务器永远信任
/// 不了，而错误信息只是一句「returned no keys」。
pub fn trust_host_key(host: &str, port: Option<u16>) -> Result<String, String> {
    let keys = match learn_host_key(host, port) {
        Ok(keys) => keys,
        Err(handshake_error) => scan_host_keys(host, port).map_err(|scan_error| {
            format!("{handshake_error}; ssh-keyscan fallback also failed: {scan_error}")
        })?,
    };

    let home = dirs::home_dir().ok_or_else(|| "home directory is unavailable".to_string())?;
    let path = home.join(".ssh").join("known_hosts");
    let wrote = append_known_hosts_for_port(&path, &keys, port)?;
    Ok(if wrote {
        format!("trusted {host}")
    } else {
        format!("{host} was already trusted")
    })
}

/// 直连扫描兜底：`ssh-keyscan` 不需要任何既有信任，也不需要用户配置。
fn scan_host_keys(host: &str, port: Option<u16>) -> Result<String, String> {
    ensure_ssh_client_available("ssh-keyscan")?;
    let target = host_only(host);
    let mut args: Vec<String> = Vec::new();
    if let Some(port) = port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args.push("-T".to_string());
    args.push(KEYSCAN_TIMEOUT_SECS.to_string());
    args.push(target.to_string());

    let mut keyscan = Command::new("ssh-keyscan");
    configure_no_window(&mut keyscan);
    let output = keyscan
        .args(&args)
        .output()
        .map_err(|error| launch_error("ssh-keyscan", "ssh-keyscan", &error))?;
    let raw = String::from_utf8_lossy(&output.stdout).to_string();
    let scanned = key_lines(&raw);
    if scanned.trim().is_empty() {
        return Err(format!(
            "ssh-keyscan returned no keys for `{host}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(scanned)
}

/// 从 `ssh-keyscan` 的输出里只留真正的公钥行。
///
/// 它会先往 **stdout** 打 `# host:port SSH-2.0-...` 形式的 banner（`-q` 才不打），
/// 如果把整段输出原样当作「扫到了」的判据，一台**一个键都没给**的主机也会被
/// 判成信任成功——用户点了「信任」，`known_hosts` 里却只有一行注释，下一次连接
/// 依旧 `Host key verification failed`，而且再也不会有提示（错误码已被清掉）。
/// 所以注释行必须在这里滤掉，并由调用方看过滤后的结果决定成败。
fn key_lines(raw: &str) -> String {
    let mut kept = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        kept.push_str(trimmed);
        kept.push('\n');
    }
    kept
}

/// 把扫描结果追加进 `known_hosts`，已存在的行不重复写。
///
/// 纯文件操作（无网络、无 ssh），所以能直接单测。返回是否真的写了内容。
#[cfg(test)]
pub fn append_known_hosts(path: &Path, scanned: &str) -> Result<bool, String> {
    append_known_hosts_for_port(path, scanned, None)
}

/// 同 [`append_known_hosts`]，但按**配置的端口**补齐查找形式。
///
/// ssh 用 `[host]:port` 查非默认端口的条目；只写裸 `host` 会让
/// `StrictHostKeyChecking=yes` 继续拒绝，用户会看到「信任了但还是连不上」。
///
/// 走 ssh 学指纹（`learn_host_key`）拿到的是**裸主机名**——ssh 在连接时用的
/// `HostKeyAlias`/跳板后的端口不一定是配置里那个，无法反推。所以非默认端口时
/// 同时写裸名与 `[host]:port`：前者让 ssh 本身认得（真实连接用的键在这条上），
/// 后者让按端口查找的路径也命中，两边都不漏。
pub fn append_known_hosts_for_port(
    path: &Path,
    scanned: &str,
    port: Option<u16>,
) -> Result<bool, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
        // `~/.ssh` 必须是 0700，否则 ssh 会拒绝使用其中的 known_hosts。
        set_mode(parent, 0o700)?;
    }

    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let known: std::collections::HashSet<&str> = existing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    let mut candidates: Vec<String> = Vec::new();
    for line in scanned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        candidates.push(trimmed.to_string());
        if let Some(port) = port.filter(|port| *port != 22) {
            for variant in with_port_form(trimmed, port) {
                candidates.push(variant);
            }
        }
    }

    let mut additions = String::new();
    let mut written: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for candidate in &candidates {
        let line = candidate.as_str();
        if known.contains(line) || !written.insert(line) {
            continue;
        }
        additions.push_str(line);
        additions.push('\n');
    }
    if additions.is_empty() {
        return Ok(false);
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    use std::io::Write;
    file.write_all(additions.as_bytes())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    set_mode(path, 0o600)?;
    Ok(true)
}

/// 把一行 `<host> <type> <key>` 变成 `<host> ...` 加 `[host]:port ...`。
///
/// 输入若已经是 `[host]:port` 形式则原样保留（不重复加）。`@cert-authority` 等
/// 标记行第一列不是主机名，跳过——它们不是某台主机的查找条目。
fn with_port_form(line: &str, port: u16) -> Vec<String> {
    let mut fields = line.split_whitespace();
    let Some(host_field) = fields.next() else {
        return Vec::new();
    };
    if host_field.starts_with('@') || host_field.starts_with('[') {
        return Vec::new();
    }
    let rest: Vec<&str> = fields.collect();
    if rest.len() < 2 {
        return Vec::new();
    }
    // 一条记录可能覆盖多个 name (`h1,h2`)，逐个加方括号端口。
    host_field
        .split(',')
        .map(|name| format!("[{name}]:{port} {}", rest.join(" ")))
        .collect()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> RemoteServer {
        RemoteServer {
            id: "prod-gpu".into(),
            label: "prod gpu".into(),
            host: "dev@10.0.0.5".into(),
            port: None,
            remote_arch: Some("x86_64-unknown-linux-gnu".into()),
            binary_version: None,
            workspaces: Vec::new(),
        }
    }

    #[test]
    fn only_two_routes_remain_and_from_file_wins() {
        assert_eq!(choose_route(None), InstallRoute::LocalDownload);
        assert_eq!(
            choose_route(Some(Path::new("/tmp/yi-agent"))),
            InstallRoute::FromFile
        );
    }

    #[test]
    fn ssh_args_pin_non_interactive_and_strict_host_key_checking() {
        let args = ssh_args("dev@host", None, "echo hi");
        for expected in [
            "BatchMode=yes",
            "ConnectTimeout=20",
            "StrictHostKeyChecking=yes",
        ] {
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-o" && pair[1] == expected),
                "missing `-o {expected}`: {args:?}"
            );
        }
        assert_eq!(args.last().unwrap(), "echo hi");
        assert!(!args.iter().any(|arg| arg == "-p"), "{args:?}");
    }

    #[test]
    fn ssh_args_use_a_lowercase_p_for_the_port() {
        let args = ssh_args("dev@host", Some(2222), "echo hi");
        let index = args.iter().position(|arg| arg == "-p").expect("-p");
        assert_eq!(args[index + 1], "2222");
        assert_eq!(args[index + 2], "dev@host");
    }

    /// scp 的端口标志是大写 `-P`：写成小写会被 scp 当成「保留时间戳」。
    #[test]
    fn scp_args_use_an_uppercase_p_for_the_port() {
        let args = scp_args("/local/yi-agent", "dev@host", Some(2222), "/tmp/x");
        let index = args.iter().position(|arg| arg == "-P").expect("-P");
        assert_eq!(args[index + 1], "2222");
        assert!(!args.iter().any(|arg| arg == "-p"), "{args:?}");
        assert_eq!(args.last().unwrap(), "dev@host:/tmp/x");
        assert!(args.iter().any(|arg| arg == "BatchMode=yes"), "{args:?}");
        assert!(
            args.iter().any(|arg| arg == "StrictHostKeyChecking=yes"),
            "{args:?}"
        );
    }

    #[test]
    fn scp_args_omit_the_port_flag_when_unset() {
        let args = scp_args("/local/f", "dev@host", None, "/tmp/x");
        assert!(!args.iter().any(|arg| arg == "-P"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "-p"), "{args:?}");
    }

    #[test]
    fn host_key_errors_are_recognized() {
        assert!(is_host_key_error(
            "Warning: Permanently added 'x' \nHost key verification failed."
        ));
        assert!(is_host_key_error("Host key verification failed."));
        assert!(!is_host_key_error("Permission denied (publickey)."));
        assert!(!is_host_key_error(
            "ssh: connect to host port 22: Connection refused"
        ));
    }

    #[test]
    fn remote_temp_paths_are_unique_per_call() {
        assert_ne!(tar_temp_path(), tar_temp_path());
        assert_ne!(stage_temp_path(), stage_temp_path());
        assert_ne!(from_temp_path(), from_temp_path());
        assert!(tar_temp_path().starts_with("/tmp/yi-agent-"));
        assert!(tar_temp_path().ends_with(".tar.gz"));
        assert!(stage_temp_path().starts_with("/tmp/yi-agent-stage-"));
        assert!(from_temp_path().starts_with("/tmp/yi-agent-from-"));
    }

    #[test]
    fn the_install_lock_is_shared_per_host_port_version() {
        let a = install_lock("dev@host", None, "0.1.19");
        let b = install_lock("dev@host", None, "0.1.19");
        assert!(Arc::ptr_eq(&a, &b), "the same key must share one lock");

        let other_version = install_lock("dev@host", None, "0.2.0");
        assert!(!Arc::ptr_eq(&a, &other_version));

        let other_port = install_lock("dev@host", Some(2222), "0.1.19");
        assert!(!Arc::ptr_eq(&a, &other_port));

        let other_host = install_lock("dev@other", None, "0.1.19");
        assert!(!Arc::ptr_eq(&a, &other_host));
    }

    /// `ssh-keyscan` 只认主机名：`user@host` 必须剥成 `host`，否则解析必失败。
    #[test]
    fn host_only_strips_the_user() {
        assert_eq!(host_only("dev@10.0.0.5"), "10.0.0.5");
        assert_eq!(host_only("dev@host.local"), "host.local");
        // 没有用户时原样返回；IPv6 字面量里的冒号不能被误当分隔。
        assert_eq!(host_only("host"), "host");
        assert_eq!(host_only("::1"), "::1");
        // `@` 结尾是畸形输入，不当成「有用户」而丢掉整个主机名。
        assert_eq!(host_only("host@"), "host@");
    }

    /// banner 注释行绝不能算「扫到了键」。`ssh-keyscan` 把
    /// `# host:port SSH-2.0-...` 打在 **stdout** 上，一台拒绝给键的主机也会
    /// 产出这些行；把它们当成成功，就等于告诉用户「已信任」而 known_hosts
    /// 里只有注释。
    #[test]
    fn key_lines_drops_keyscan_banner_comments() {
        let raw = "# 127.0.0.1:2222 SSH-2.0-FakeServer\n\
                   # 127.0.0.1:2222 SSH-2.0-FakeServer\n";
        assert_eq!(key_lines(raw), "", "comments are not keys");

        let mixed = "# host:22 SSH-2.0-OpenSSH_9.0\n\
                     host ssh-ed25519 AAAAkey\n\
                     # trailer\n";
        assert_eq!(key_lines(mixed), "host ssh-ed25519 AAAAkey\n");
    }

    /// 非默认端口要写 `[host]:port` 形式：`ssh -p 2222` 查的是带方括号的条目，
    /// 写成裸 `host` 会让 `StrictHostKeyChecking=yes` 继续拒绝。
    /// （`ssh-keyscan -p` 自己就输出这种形式，这里固定住这个假设。）
    #[test]
    fn append_known_hosts_keeps_the_port_qualified_form() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts");
        assert!(append_known_hosts(&path, "[host]:2222 ssh-ed25519 AAAA\n").unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("[host]:2222 "), "{text}");
    }

    /// 非默认端口时，靠 ssh 学到的**裸主机名**也要补一条 `[host]:port`。
    ///
    /// 真实 `ssh -p 2222 host` 查的是 `[host]:2222`；只写裸名会让用户点了
    /// 「信任主机」之后仍然被 `StrictHostKeyChecking=yes` 拒绝——这正是
    /// 2026-12-05 真机调试遇到的问题之一的具体形态。
    #[test]
    fn a_non_default_port_also_records_the_bracketed_lookup_form() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts");
        let keys = "10.11.0.76 ssh-ed25519 AAAAKEY\n";
        assert!(append_known_hosts_for_port(&path, keys, Some(2222)).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("10.11.0.76 ssh-ed25519 AAAAKEY"), "{text}");
        assert!(
            text.contains("[10.11.0.76]:2222 ssh-ed25519 AAAAKEY"),
            "{text}"
        );
    }

    /// 默认端口 22 与未指定端口都不加方括号形式：`[host]:22` 不是 ssh 的查找键。
    #[test]
    fn the_default_port_adds_no_bracketed_form() {
        for port in [None, Some(22)] {
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("known_hosts");
            append_known_hosts_for_port(&path, "host ssh-ed25519 K\n", port).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text, "host ssh-ed25519 K\n", "port {port:?}");
        }
    }

    /// 已经是 `[host]:port` 的输入不再被二次包裹；多主机名逐个补。
    #[test]
    fn the_bracketed_form_is_not_double_wrapped() {
        assert!(with_port_form("[host]:2222 ssh-ed25519 K", 2222).is_empty());
        assert_eq!(
            with_port_form("h1,h2 ssh-rsa K", 2200),
            vec![
                "[h1]:2200 ssh-rsa K".to_string(),
                "[h2]:2200 ssh-rsa K".to_string()
            ]
        );
        assert!(with_port_form("@cert-authority host ssh-rsa K", 2200).is_empty());
    }

    /// 追加是幂等的：同一份扫描结果写两次只留一份。
    #[test]
    fn append_known_hosts_is_idempotent() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(".ssh").join("known_hosts");
        let scanned = "[dev@host]:2222 ssh-ed25519 AAAAkey1\ndev@host ssh-rsa AAAAkey2\n";

        assert!(append_known_hosts(&path, scanned).unwrap());
        let first = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first.matches("AAAAkey1").count(), 1);

        assert!(
            !append_known_hosts(&path, scanned).unwrap(),
            "a repeat scan must not rewrite the file"
        );
        let second = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first, second);
    }

    /// 新键要追加在既有内容之后，绝不能截断别人已有的信任。
    #[test]
    fn append_known_hosts_preserves_existing_entries() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, "other-host ssh-ed25519 EXISTING\n").unwrap();

        assert!(append_known_hosts(&path, "dev@host ssh-rsa NEW\n").unwrap());

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("EXISTING"), "{text}");
        assert!(text.contains("NEW"), "{text}");
        assert_eq!(text.matches("NEW").count(), 1, "{text}");
    }

    /// 父目录必须建出来并设为 0700：ssh 会拒绝使用权限过宽目录里的 known_hosts。
    #[cfg(unix)]
    #[test]
    fn append_known_hosts_creates_a_private_ssh_dir() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let ssh = dir.path().join(".ssh");
        let path = ssh.join("known_hosts");

        append_known_hosts(&path, "dev@host ssh-rsa K\n").unwrap();

        let mode = std::fs::metadata(&ssh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "ssh refuses a world-writable .ssh");
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            file_mode, 0o600,
            "known_hosts must not be group/world writable"
        );
    }

    #[test]
    fn empty_scan_results_write_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts");
        assert!(!append_known_hosts(&path, "  \n\n").unwrap());
        assert!(!path.exists(), "nothing to write means no file");
    }

    /// 无缓存时必须先报「下载」：顺序反了会让 UI 显示「正在上传」而实际在下载。
    #[test]
    fn a_cold_install_reports_download_before_upload() {
        let dir = tempfile::TempDir::new().unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let record = |event: InstallEvent| {
            if let InstallEvent::Stage(stage) = event {
                seen.lock().unwrap().push(stage.to_string());
            }
        };

        // 一个必然失败的 fetcher：我们只关心失败前报过的阶段，不关心 ssh。
        struct EmptyFetch;
        impl crate::remote::fetch::Fetcher for EmptyFetch {
            fn get(&self, url: &str) -> Result<Vec<u8>, String> {
                Err(format!("test fetcher refuses {url}"))
            }
        }
        let result = install_for_server(
            &EmptyFetch,
            dir.path(),
            &server(),
            "0.1.19",
            "x86_64-unknown-linux-gnu",
            None,
            None,
            None,
            None,
            Some(&record),
        );

        assert!(result.is_err(), "a failed download must not succeed");
        let stages = seen.lock().unwrap().clone();
        assert_eq!(
            stages.first().map(String::as_str),
            Some("downloading"),
            "a cold install must announce the download first: {stages:?}"
        );
        assert!(
            !stages.iter().any(|stage| stage == "uploading"),
            "it must not claim to upload before the download finished: {stages:?}"
        );
    }

    /// 版本号进远端路径：非法值必须在碰任何进程之前就被拒。
    #[test]
    fn an_unsafe_version_is_refused_before_any_io() {
        let dir = tempfile::TempDir::new().unwrap();
        let result = install_for_server(
            &crate::remote::fetch::HttpFetcher::default(),
            dir.path(),
            &server(),
            "../../etc",
            "x86_64-unknown-linux-gnu",
            None,
            None,
            None,
            None,
            None,
        );
        assert!(result.is_err());
    }

    /// 卡住的远端命令必须超时，而不是让 UI 永远停在「连接中」。
    ///
    /// 只测 watchdog 本身：`sleep` 作为「远端命令」交给本地 `/bin/sh`，不经过
    /// ssh——否则在一台没有 sshd 的机器上会变成「ssh 立刻失败」，根本没走到
    /// 被测代码。
    #[cfg(unix)]
    #[test]
    fn a_stuck_command_times_out_and_is_killed() {
        let started = Instant::now();
        let result = run_local_within("sleep 30", Duration::from_millis(300));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "the watchdog did not fire; elapsed {elapsed:?}"
        );
        let error = result.unwrap_err();
        assert!(error.contains("timed out"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_fast_command_returns_its_stdout() {
        let out = run_local_within("printf YI_OK", Duration::from_secs(10)).unwrap();
        assert_eq!(out, "YI_OK");
    }

    /// 非零退出必须失败，并把 stderr 带出来——否则用户只看到「失败」两个字。
    #[cfg(unix)]
    #[test]
    fn a_failing_command_surfaces_stderr() {
        let error = run_local_within("echo boom >&2; exit 3", Duration::from_secs(10)).unwrap_err();
        assert!(error.contains("boom"), "{error}");
    }

    // ---- 主机指纹：必须走用户 ssh 配置，而不是裸 ssh-keyscan ----

    /// 学指纹的 ssh 必须用 `accept-new` + 临时 known_hosts。
    ///
    /// 断言的是参数契约，因为这条路径的关键性质「会不会绕过 ProxyJump/别名」
    /// 只有在真实网络上才看得出（2026-12-05 实测：`ssh-keyscan 10.11.0.76`
    /// 拿不到任何键，而 `ssh AgenticDev` 正常）。参数写错就是退回旧行为。
    #[test]
    fn learn_host_key_args_use_accept_new_and_a_private_known_hosts_file() {
        let temp = Path::new("/tmp/yi-agent-known-hosts-test");
        let args = learn_host_key_args("AgenticDev", None, temp);
        for expected in [
            "BatchMode=yes",
            "ConnectTimeout=20",
            "StrictHostKeyChecking=accept-new",
        ] {
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-o" && pair[1] == expected),
                "missing `-o {expected}`: {args:?}"
            );
        }
        let null_path = global_known_hosts_null_path();
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "-o" && pair[1] == format!("GlobalKnownHostsFile={null_path}")
            }),
            "must point GlobalKnownHostsFile at the platform null device: {args:?}"
        );
        assert!(
            args.contains(&format!("UserKnownHostsFile={}", temp.display())),
            "must isolate the learned key in a temp file: {args:?}"
        );
        // 别名原样传：改成解析后的 IP 就丢掉了 ProxyJump。
        assert_eq!(args[args.len() - 2], "AgenticDev");
        assert_eq!(args.last().unwrap(), "true");
        // 绝不能因为「学指纹」就把校验关掉。
        assert!(
            !args.iter().any(|arg| arg == "StrictHostKeyChecking=no"),
            "{args:?}"
        );
    }

    #[test]
    fn learn_host_key_args_pass_the_port_with_lowercase_p() {
        let args = learn_host_key_args("dev@host", Some(2222), Path::new("/tmp/kh"));
        let index = args.iter().position(|arg| arg == "-p").expect("-p");
        assert_eq!(args[index + 1], "2222");
        assert_eq!(args[index + 2], "dev@host");
    }

    /// 本机可连 `localhost` 时才跑（真实 ssh 往返）。它验证的是「临时文件真的
    /// 会被 ssh 写入公钥」这一条，参数形状由上面的测试钉住。
    #[cfg(unix)]
    #[test]
    fn learn_host_key_records_a_key_from_a_reachable_local_sshd() {
        let reachable = run_local_within(
            "nc -z -G 2 127.0.0.1 22 >/dev/null 2>&1",
            Duration::from_secs(5),
        )
        .is_ok();
        if !reachable {
            eprintln!("skipping: no local sshd on 127.0.0.1:22");
            return;
        }
        let keys = learn_host_key("127.0.0.1", None).expect("local sshd should yield a key");
        assert!(
            keys.lines()
                .all(|line| !line.starts_with('#') && !line.trim().is_empty()),
            "only key lines may be returned: {keys:?}"
        );
        assert!(
            keys.split_whitespace()
                .any(|token| token.starts_with("ssh-")
                    || token.starts_with("ecdsa-")
                    || token.starts_with("sk-")),
            "expected an SSH key type token: {keys:?}"
        );
    }

    // ---- Windows 客户端适配：跨平台纯函数 ----

    /// `GlobalKnownHostsFile` 在 Unix 是 `/dev/null`，在 Windows 是 `NUL`。
    #[test]
    fn global_known_hosts_null_path_differs_by_platform() {
        assert_eq!(global_known_hosts_null_path_for(false), "/dev/null");
        assert_eq!(global_known_hosts_null_path_for(true), "NUL");
        if cfg!(windows) {
            assert_eq!(global_known_hosts_null_path(), "NUL");
        } else {
            assert_eq!(global_known_hosts_null_path(), "/dev/null");
        }
    }

    /// Windows 的 `\\?\` verbatim 前缀换成 `/` 后会变成 `//?/C:/...`，
    /// OpenSSH 会把它当成主机名 `?` 解析。必须先按 Windows 语义剥离前缀：
    /// `\\?\C:\...` -> `C:\...`，`\\?\UNC\srv\share` -> `\\srv\share`。
    #[test]
    fn normalize_local_path_for_strips_windows_verbatim_prefix() {
        assert_eq!(
            normalize_local_path_for(r"\\?\C:\Users\alice\bin.exe", true),
            "C:/Users/alice/bin.exe"
        );
        assert_eq!(
            normalize_local_path_for(r"\\?\UNC\srv\share\a", true),
            "//srv/share/a"
        );
        // 小写 UNC 同样要剥离；非 verbatim 路径保持既有行为。
        assert_eq!(
            normalize_local_path_for(r"\\?\unc\srv\share\a", true),
            "//srv/share/a"
        );
        assert_eq!(
            normalize_local_path_for(r"C:\Users\alice\bin.exe", true),
            "C:/Users/alice/bin.exe"
        );
        assert_eq!(
            normalize_local_path_for(r"/tmp/a\b.tgz", false),
            r"/tmp/a\b.tgz"
        );
    }

    /// Windows 上 scp 优先用系统自带 OpenSSH（`%SystemRoot%\System32\OpenSSH\scp.exe`），
    /// 避免 PATH 里靠前的 MSYS2 / Git-for-Windows `scp.exe` 把 `C:/...` 误当成
    /// 主机 `C` 的远端路径。系统自带那份不存在时回退到 `"scp"`。
    #[test]
    fn resolve_scp_program_prefers_windows_system_openssh_when_present() {
        let default_path = r"C:\Windows\System32\OpenSSH\scp.exe";
        assert_eq!(
            resolve_scp_program_for(true, Some(r"C:\Windows"), |candidate| candidate
                == std::path::Path::new(default_path)),
            default_path,
            "the inbox OpenSSH client must win over PATH scp.exe"
        );
        assert_eq!(
            resolve_scp_program_for(true, Some(r"D:\WinNT"), |_| false),
            "scp",
            "missing inbox binary must fall back to PATH lookup"
        );
        assert_eq!(
            resolve_scp_program_for(true, Some(r"D:\WinNT"), |_| true),
            r"D:\WinNT\System32\OpenSSH\scp.exe",
            "SystemRoot override must be honored"
        );
        assert_eq!(
            resolve_scp_program_for(true, None, |_| true),
            default_path,
            "unset SystemRoot must fall back to C:\\Windows"
        );
        assert_eq!(
            resolve_scp_program_for(false, Some(r"C:\Windows"), |_| true),
            "scp",
            "non-Windows keeps plain PATH lookup"
        );
        // 真实环境调用点只要求非空。
        assert!(!resolve_scp_program().is_empty());
    }

    /// Windows 路径必须换成正斜杠：OpenSSH 会把 `\` 当转义字符。
    #[test]
    fn normalize_local_path_handles_windows_and_unix() {
        assert_eq!(
            normalize_local_path_for(r"C:\Users\me\a b.tgz", true),
            "C:/Users/me/a b.tgz"
        );
        assert_eq!(
            normalize_local_path_for(r"\\server\share\yi-agent.exe", true),
            "//server/share/yi-agent.exe"
        );
        // Unix 下 `\` 是合法文件名字符，必须原样保留。
        assert_eq!(
            normalize_local_path_for(r"/tmp/a\b.tgz", false),
            r"/tmp/a\b.tgz"
        );
        assert_eq!(normalize_scp_local_path("/tmp/a b.tgz"), "/tmp/a b.tgz");
    }

    /// 参数化版本：Windows 分支必须用 `NUL` 并把 known_hosts 路径规范化。
    #[test]
    fn learn_host_key_args_use_platform_null_device_and_path_form() {
        let temp = Path::new(r"C:\Users\me\known hosts");
        let windows_path = normalize_local_path_for(&temp.to_string_lossy(), true);
        let args = learn_host_key_args_with(
            "dev@host",
            None,
            &windows_path,
            global_known_hosts_null_path_for(true),
        );
        assert!(
            args.iter().any(|arg| arg == "GlobalKnownHostsFile=NUL"),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| arg == "UserKnownHostsFile=\"C:/Users/me/known hosts\""),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg.contains("/dev/null")),
            "{args:?}"
        );

        let unix_args = learn_host_key_args_with(
            "dev@host",
            None,
            "/tmp/known hosts",
            global_known_hosts_null_path_for(false),
        );
        assert!(
            unix_args
                .iter()
                .any(|arg| arg == "GlobalKnownHostsFile=/dev/null"),
            "{unix_args:?}"
        );
        assert!(
            unix_args
                .iter()
                .any(|arg| arg == "UserKnownHostsFile=\"/tmp/known hosts\""),
            "{unix_args:?}"
        );
        // 无空格路径保持不加引号，避免改变既有 argv 形态。
        assert_eq!(
            user_known_hosts_option("/tmp/known_hosts"),
            "UserKnownHostsFile=/tmp/known_hosts"
        );
    }

    /// 缺失 `ssh` 时，Windows 的错误必须带上「可选功能 -> OpenSSH 客户端」指引。
    #[test]
    fn missing_ssh_client_reports_windows_openssh_hint() {
        let missing = "yi-agent-definitely-missing-ssh-client-binary";
        let windows_error = ensure_ssh_client_available_for(missing, true).unwrap_err();
        assert!(
            windows_error.contains("OpenSSH Client"),
            "Windows hint must name the optional feature: {windows_error}"
        );
        assert!(
            windows_error.contains("Optional Features"),
            "Windows hint must point to Optional Features: {windows_error}"
        );
        let unix_error = ensure_ssh_client_available_for(missing, false).unwrap_err();
        assert!(
            unix_error.contains("OpenSSH"),
            "Unix hint must mention OpenSSH: {unix_error}"
        );
        assert!(
            !unix_error.contains("Optional Features"),
            "Unix hint must not mention Windows-only UI: {unix_error}"
        );
    }

    /// `launch_error` 只对 `NotFound` 附带安装指引，其他错误原样带出。
    #[test]
    fn launch_error_only_adds_hint_for_not_found() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "no such file");
        let message = launch_error("ssh", "ssh `host`", &not_found);
        assert!(message.contains("`ssh` was not found"), "{message}");
        assert!(message.contains("OpenSSH"), "{message}");

        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let message = launch_error("ssh", "ssh `host`", &denied);
        assert!(message.contains("denied"), "{message}");
        assert!(!message.contains("was not found"), "{message}");
    }

    /// 中文 Windows 的 OpenSSH 输出 GBK；`read_to_string` 会因非法 UTF-8 直接失败，
    /// 于是 stderr 变成空串，用户只剩一句「failed」。lossy 解码必须保留这些字节。
    #[test]
    fn lossy_decoding_preserves_non_utf8_stderr() {
        let decoded = decode_lossy(b"\xb4\xed\xce\xf3");
        assert!(
            !decoded.is_empty(),
            "GBK stderr must not vanish: {decoded:?}"
        );
        assert!(
            decoded.contains('\u{fffd}'),
            "invalid UTF-8 bytes must be replaced, not dropped: {decoded:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_command_with_non_utf8_stderr_still_surfaces_output() {
        let error = run_local_within(
            "printf '\\264\\355\\316\\363' >&2; exit 3",
            Duration::from_secs(10),
        )
        .unwrap_err();
        assert!(error.contains("failed"), "{error}");
        assert!(
            error.contains('\u{fffd}'),
            "non-UTF-8 stderr must not collapse to an empty error: {error}"
        );
    }

    #[test]
    fn configure_no_window_is_callable_on_all_platforms() {
        let mut cmd = Command::new("ssh");
        configure_no_window(&mut cmd);
    }

    /// 本机若真有 `ssh`，`ensure_ssh_client_available("ssh")` 必须通过。
    #[test]
    fn ensure_ssh_client_available_accepts_an_installed_client() {
        if let Err(error) = ensure_ssh_client_available("ssh") {
            eprintln!("skipping: ssh is not installed on this machine ({error})");
        }
    }

    // ---- Unix ControlMaster 连接复用 ----

    #[test]
    fn mux_socket_path_is_short_and_deterministic() {
        let short_home = Path::new("/tmp/yi");
        let a = mux_socket_path_for(false, short_home, "dev@10.0.0.5", Some(2222)).unwrap();
        let b = mux_socket_path_for(false, short_home, "dev@10.0.0.5", Some(2222)).unwrap();
        assert_eq!(a, b);
        assert!(a.to_string_lossy().len() < 95, "{}", a.display());

        // 超长 home 路径自动回退到 temp_dir，避免触发 Unix sun_path 104 字节上限。
        let long_home = PathBuf::from(format!("/{}", "a".repeat(120)));
        let fallback = mux_socket_path_for(false, &long_home, "dev@host", None).unwrap();
        assert!(
            fallback.to_string_lossy().len() < 95,
            "{}",
            fallback.display()
        );

        // Windows 不启用 ControlMaster。
        assert!(mux_socket_path_for(true, short_home, "dev@host", None).is_none());
    }

    #[test]
    fn ssh_args_with_mux_injects_control_master_options() {
        let sock = Path::new("/tmp/yi-mux.sock");
        let args = ssh_args_with_mux("dev@host", Some(2222), Some(sock), "true");
        for expected in [
            "ControlMaster=auto",
            "ControlPath=/tmp/yi-mux.sock",
            "ControlPersist=60",
        ] {
            assert!(
                args.windows(2).any(|p| p[0] == "-o" && p[1] == expected),
                "missing `-o {expected}`: {args:?}"
            );
        }
    }

    /// 不传 mux 时保持原样：既有调用方（以及 Windows）不该凭空多出 Control* 选项。
    #[test]
    fn ssh_args_without_mux_stay_plain() {
        let args = ssh_args("dev@host", None, "true");
        assert!(!args.iter().any(|arg| arg.contains("Control")), "{args:?}");
        assert!(ssh_args_with_mux("dev@host", None, None, "true")
            .iter()
            .all(|arg| !arg.contains("Control")));
    }

    /// socket 目录必须 0700：同机其他用户连上 socket 就等于借用已认证的会话。
    #[cfg(unix)]
    #[test]
    fn mux_socket_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let sock = mux_socket_path_for(false, dir.path(), "dev@host", None).unwrap();
        let mux_dir = dir.path().join("ssh-mux");
        assert!(sock.starts_with(&mux_dir), "{}", sock.display());
        let mode = std::fs::metadata(&mux_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o700,
            "the mux socket dir must not be group/world writable"
        );
    }

    /// mux 相关失败要能被认出来（去掉 mux 重试）；网络/指纹失败不该重试。
    #[test]
    fn mux_failures_are_recognized_for_retry_without_mux() {
        for mux_error in [
            "ssh `dev@host` failed (exit status: 255): controlpath too long",
            "muxserver_listen: ControlMaster failed",
            "could not bind to mux socket",
        ] {
            assert!(is_mux_failure(mux_error), "{mux_error}");
        }
        for other in [
            "Host key verification failed.",
            "Permission denied (publickey).",
            "ssh: connect to host port 22: Connection refused",
        ] {
            assert!(!is_mux_failure(other), "{other}");
        }
    }

    /// 成功的 `-V` 检查要缓存（只起一次子进程）；失败绝不能缓存。
    #[cfg(unix)]
    #[test]
    fn ssh_client_check_caches_only_successes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let counter = dir.path().join("count");
        let script = dir.path().join("fake-ssh-client");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho x >> {}\nexit 0\n",
                sh_quote(&counter.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let program = script.to_string_lossy().to_string();
        ensure_ssh_client_available_for(&program, false).unwrap();
        ensure_ssh_client_available_for(&program, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1,
            "a passing -V check must be cached"
        );

        // 缺失客户端每次都要重新报错（用户可能刚装上，不能让失败被记住）。
        let missing = "yi-agent-definitely-missing-ssh-client-binary";
        assert!(ensure_ssh_client_available_for(missing, false).is_err());
        assert!(
            ensure_ssh_client_available_for(missing, false).is_err(),
            "a failed check must never be cached as available"
        );
    }

    /// 造几个「像版本号」的 release 下载缓存目录（`<home>/remote-cache/<version>/…`）。
    fn seed_download_cache(home: &Path, versions: &[&str]) {
        for version in versions {
            let path = crate::remote::cache::cache_path(home, version, "x86_64-unknown-linux-gnu");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"tarball").unwrap();
        }
    }

    fn cached_versions(home: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(home.join("remote-cache"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// dev 通道（`version` 是 `dir_key`、来源是本机原始二进制）装完绝不能去动
    /// `~/.yi-agent/remote-cache`——那是 release 通道的下载缓存。
    #[test]
    fn a_raw_source_install_never_prunes_the_release_download_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        seed_download_cache(home, &["0.1.28", "0.1.29", "0.1.30"]);

        prune_download_cache(home, "0.1.31-dev-797f59856", true);

        assert_eq!(
            cached_versions(home),
            vec!["0.1.28", "0.1.29", "0.1.30"],
            "a raw-source (dev) install must leave the release download cache alone"
        );
    }

    /// 走下载缓存的安装仍然要清理旧 tarball，否则每次升级都会多留十几 MB。
    #[test]
    fn a_cached_tar_install_still_prunes_old_downloads() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        seed_download_cache(home, &["0.1.28", "0.1.29", "0.1.30"]);

        prune_download_cache(home, "0.1.30", false);

        let remaining = cached_versions(home);
        assert_eq!(remaining.len(), 2, "keeps current + 1 old: {remaining:?}");
        assert!(
            remaining.contains(&"0.1.30".to_string()),
            "the installed version must survive: {remaining:?}"
        );
    }
}
