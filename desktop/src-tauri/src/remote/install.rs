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

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::argv::remote_binary_expr;
use super::profile::{version_is_safe, RemoteServer};

/// ssh 命令的 watchdog。`ConnectTimeout=20` 只盖住建连；host 可达但远端卡住
/// （磁盘满、NFS 挂死）时 ssh 会一直等下去，UI 就永远停在「连接中」。
const SSH_TIMEOUT: Duration = Duration::from_secs(30);

/// scp 的 watchdog。十几 MB 在慢链路上需要时间，但 3 分钟仍不结束就是坏了。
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

pub(crate) fn tar_temp_path() -> String {
    temp_path("", "tar.gz")
}

pub(crate) fn stage_temp_path() -> String {
    temp_path("stage-", "d")
}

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
    let mut args = base_options(port, "-p");
    args.push(host.to_string());
    args.push(command.to_string());
    args
}

/// `scp` 的参数（不含 `scp` 本身）。注意 scp 的端口是**大写** `-P`。
pub fn scp_args(local: &str, host: &str, port: Option<u16>, remote: &str) -> Vec<String> {
    let mut args = base_options(port, "-P");
    args.push(local.to_string());
    args.push(format!("{host}:{remote}"));
    args
}

// ---- 执行 ----

/// 执行安装，成功返回 `Ok(())`（远端路径由 `argv::remote_binary_expr` 唯一给出）。
pub fn install_for_server(
    fetcher: &dyn crate::remote::fetch::Fetcher,
    home: &Path,
    server: &RemoteServer,
    version: &str,
    target: &str,
    from: Option<&Path>,
    progress: Option<&dyn Fn(&str)>,
) -> Result<(), String> {
    if !version_is_safe(version) {
        return Err(format!(
            "binary version `{version}` is not a safe path segment"
        ));
    }
    let report = |stage: &str| {
        if let Some(callback) = progress {
            callback(stage);
        }
    };

    let lock = install_lock(&server.host, server.port, version);
    let _guard = lock
        .lock()
        .map_err(|poisoned| format!("install lock poisoned: {poisoned}"))?;

    let install_dir = format!("\"$HOME/.yi-agent/bin/{version}\"");
    let binary = format!("\"{}\"", remote_binary_expr(version));

    match choose_route(from) {
        InstallRoute::FromFile => {
            let source = from.expect("route implies a source");
            let remote_tmp = from_temp_path();
            report("uploading");
            scp_to_remote(source, &server.host, server.port, &remote_tmp)?;
            report("unpacking");
            run_remote(
                &server.host,
                server.port,
                &format!(
                    "trap 'rm -f {tmp}' EXIT; \
                     mkdir -p {install_dir} && chmod +x {tmp} && mv -f {tmp} {binary}",
                    tmp = sh_quote(&remote_tmp),
                ),
            )?;
        }
        InstallRoute::LocalDownload => {
            let cached = crate::remote::cache::cache_path(home, version, target);
            if !cached.exists() {
                report("downloading");
                crate::remote::fetch::download_verified(
                    fetcher,
                    crate::remote::fetch::RELEASE_BASE,
                    target,
                    version,
                    &cached,
                )?;
            }
            let remote_tar = tar_temp_path();
            let remote_stage = stage_temp_path();
            report("uploading");
            scp_to_remote(&cached, &server.host, server.port, &remote_tar)?;
            report("unpacking");
            run_remote(
                &server.host,
                server.port,
                &format!(
                    "trap 'rm -rf {tar} {stage}' EXIT; \
                     mkdir -p {install_dir} && mkdir -p {stage} && \
                     tar -xzf {tar} -C {stage} && chmod +x {stage}/yi-agent && \
                     mv -f {stage}/yi-agent {binary}",
                    stage = sh_quote(&remote_stage),
                    tar = sh_quote(&remote_tar),
                ),
            )?;
            // 装完清掉旧版本缓存，避免每次升级多留十几 MB。
            let _ = crate::remote::cache::prune(home, version);
        }
    }
    Ok(())
}

/// 跑一条远端命令，失败时带上 stderr。
pub fn run_remote(host: &str, port: Option<u16>, command: &str) -> Result<String, String> {
    let mut builder = Command::new("ssh");
    builder.args(ssh_args(host, port, command));
    let label = match port {
        Some(port) => format!("ssh `{host}`:{port}"),
        None => format!("ssh `{host}`"),
    };
    run_guarded(builder, &label, SSH_TIMEOUT)
}

pub fn scp_to_remote(
    local: &Path,
    host: &str,
    port: Option<u16>,
    remote: &str,
) -> Result<(), String> {
    let mut builder = Command::new("scp");
    builder.args(scp_args(&local.display().to_string(), host, port, remote));
    let label = format!("scp to `{host}:{remote}`");
    run_guarded(builder, &label, SCP_TIMEOUT).map(|_| ())
}

/// 起子进程、按 `timeout` 轮询 `try_wait`，超时就真的 kill。
///
/// **必须真的 kill**：超时后留着的 ssh 会在 ssh 层堆积，下一次重连又多一个
/// 同样卡住的进程，越积越多。用 `try_wait` 轮询而不是「收尾线程 + recv_timeout」，
/// 是为了让「超时」与「非零退出」是两条明确的分支，错误信息可区分。
fn run_guarded(mut builder: Command, label: &str, timeout: Duration) -> Result<String, String> {
    let mut child = builder
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start {label}: {e}"))?;

    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let out_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buffer = String::new();
        let _ = stdout.read_to_string(&mut buffer);
        buffer
    });
    let err_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buffer = String::new();
        let _ = stderr.read_to_string(&mut buffer);
        buffer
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
#[cfg(test)]
fn run_local_within(command: &str, timeout: Duration) -> Result<String, String> {
    let mut builder = Command::new("/bin/sh");
    builder.args(["-c", command]);
    run_guarded(builder, "`/bin/sh -c`", timeout)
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

/// 扫描主机公钥并追加到 `~/.ssh/known_hosts`。
pub fn trust_host_key(host: &str, port: Option<u16>) -> Result<String, String> {
    let target = host_only(host);
    let mut args: Vec<String> = Vec::new();
    if let Some(port) = port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    args.push("-T".to_string());
    args.push(KEYSCAN_TIMEOUT_SECS.to_string());
    args.push(target.to_string());

    let output = Command::new("ssh-keyscan")
        .args(&args)
        .output()
        .map_err(|error| format!("failed to run ssh-keyscan: {error}"))?;
    let raw = String::from_utf8_lossy(&output.stdout).to_string();
    let scanned = key_lines(&raw);
    if scanned.trim().is_empty() {
        return Err(format!(
            "ssh-keyscan returned no keys for `{host}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let home = dirs::home_dir().ok_or_else(|| "home directory is unavailable".to_string())?;
    let path = home.join(".ssh").join("known_hosts");
    let wrote = append_known_hosts(&path, &scanned)?;
    Ok(if wrote {
        format!("trusted {host}")
    } else {
        format!("{host} was already trusted")
    })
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
pub fn append_known_hosts(path: &Path, scanned: &str) -> Result<bool, String> {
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

    let mut additions = String::new();
    for line in scanned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || known.contains(trimmed) {
            continue;
        }
        additions.push_str(trimmed);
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
        let record = |stage: &str| seen.lock().unwrap().push(stage.to_string());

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
            &crate::remote::fetch::HttpFetcher,
            dir.path(),
            &server(),
            "../../etc",
            "x86_64-unknown-linux-gnu",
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

    #[test]
    fn a_fast_command_returns_its_stdout() {
        let out = run_local_within("printf YI_OK", Duration::from_secs(10)).unwrap();
        assert_eq!(out, "YI_OK");
    }

    /// 非零退出必须失败，并把 stderr 带出来——否则用户只看到「失败」两个字。
    #[test]
    fn a_failing_command_surfaces_stderr() {
        let error = run_local_within("echo boom >&2; exit 3", Duration::from_secs(10)).unwrap_err();
        assert!(error.contains("boom"), "{error}");
    }
}
