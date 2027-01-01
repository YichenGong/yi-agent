//! 智能传输选路、纯 SSH 断点续传与同分区原子落位。
//!
//! 安装链路的「上传 → 解压 → 落位」从早先的 `scp` 改为：
//! - 按远端/本机能力选路（delta-zstd → rsync → zstd → xz → gzip → raw）；
//! - 载荷固定暂存在 `$HOME/.yi-agent/bin/<version>/.upload.<sha16>.part`（与
//!   最终二进制同分区，落位是 rename 而非跨分区拷贝）；
//! - 断点续传：每轮先查远端 `.part` 已有字节数，从本地 `seek(offset)` 续写；
//! - 远端一条命令完成校验、解压、`chmod +x`、`mv -f` 原子替换、清理与旧版本回收。
//!
//! 所有 IO 边界都收敛在 [`Shell`] 这个可注入的 trait 后面，单测用本地
//! `/bin/sh` 充当「远端」，不起 ssh、不碰网络。

use std::cell::Cell;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::install::{
    configure_no_window, ensure_ssh_client_available, run_remote_with_mux, sh_quote,
};
use super::probe::{RemoteTools, Sha256Tool};
use super::profile::version_is_safe;

/// 上传中断后的退避（最多 3 次尝试：2s / 5s / 10s）。
pub const DEFAULT_BACKOFFS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// 连续 45 秒写不出任何字节才判定停滞：弱网慢传不误杀，真断网及时触发续传。
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// 上传尝试次数上限。
const MAX_UPLOAD_ATTEMPTS: usize = 3;

/// 单块读写的缓冲区大小。
const STREAM_CHUNK: usize = 64 * 1024;

/// 滑动速率窗口长度。
const RATE_WINDOW: Duration = Duration::from_secs(2);

// ---- 公开类型 ----

/// 传输模式。`as_str()` 的值会进入进度事件，是前端展示「增量/重压」文案的依据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    DeltaZstd,
    Rsync,
    Zstd,
    Xz,
    Gzip,
    Raw,
}

impl TransferMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TransferMode::DeltaZstd => "delta-zstd",
            TransferMode::Rsync => "rsync",
            TransferMode::Zstd => "zstd",
            TransferMode::Xz => "xz",
            TransferMode::Gzip => "gzip",
            TransferMode::Raw => "raw",
        }
    }
}

/// 一次进度上报。`mode` 取 [`TransferMode::as_str`]（下载阶段为 `"download"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgress {
    pub transferred_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_sec: Option<u64>,
    pub resumed: bool,
    pub mode: &'static str,
}

/// 本机可用的压缩/同步工具。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalCapabilities {
    pub zstd: bool,
    pub xz: bool,
    pub rsync: bool,
}

impl LocalCapabilities {
    /// 探测本机 `zstd` / `xz` / `rsync`。`rsync` 只在 Unix 上启用（Windows 不支持
    /// `ControlMaster`，也没有可靠的 rsync 客户端契约）。
    pub fn detect_local_capabilities() -> LocalCapabilities {
        LocalCapabilities {
            zstd: local_tool_available("zstd"),
            xz: local_tool_available("xz"),
            rsync: cfg!(unix) && local_tool_available("rsync"),
        }
    }
}

fn local_tool_available(program: &str) -> bool {
    let mut cmd = Command::new(program);
    configure_no_window(&mut cmd);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// 选路（纯函数，全分支可穷举）。
///
/// - `is_from_file`（用户自带文件 / 本地 sidecar 原始二进制）：只做重压或直传，
///   不存在「旧版本基线差分」的概念。
/// - 否则是本地缓存的 `.tar.gz`：delta-zstd → rsync → zstd → xz → gzip。
pub fn choose_transfer_mode(
    is_from_file: bool,
    has_local_baseline: bool,
    remote_has_baseline: bool,
    remote_tools: &RemoteTools,
    local_caps: &LocalCapabilities,
) -> TransferMode {
    if is_from_file {
        if remote_tools.zstd && local_caps.zstd {
            return TransferMode::Zstd;
        }
        if remote_tools.xz && local_caps.xz {
            return TransferMode::Xz;
        }
        return TransferMode::Raw;
    }
    if remote_tools.zstd && local_caps.zstd && remote_has_baseline && has_local_baseline {
        return TransferMode::DeltaZstd;
    }
    if remote_tools.rsync && local_caps.rsync {
        return TransferMode::Rsync;
    }
    if remote_tools.zstd && local_caps.zstd {
        return TransferMode::Zstd;
    }
    if remote_tools.xz && local_caps.xz {
        return TransferMode::Xz;
    }
    TransferMode::Gzip
}

// ---- 进度事件 mode 常量（下载阶段）----

pub const DOWNLOAD_MODE: &str = "download";

// ---- 公开的纯路径/命令生成器 ----

/// 远端 `$HOME/.yi-agent/bin/<version>` 的 shell 词（带双引号，`$HOME` 需远端展开）。
fn remote_dir_word(version: &str) -> String {
    format!("\"$HOME/.yi-agent/bin/{version}\"")
}

/// 本地缓存里某版本的解压基线二进制：
/// `<home>/remote-cache/<version>/<target>/yi-agent`。
pub fn local_baseline_path(home: &Path, version: &str, target: &str) -> PathBuf {
    payload_cache_dir(home, version, target).join("yi-agent")
}

/// 本地载荷缓存目录：`<home>/remote-cache/<version>/<target>`。
///
/// 只按版本分目录时，同一版本装到不同架构（x86_64 与 aarch64）的服务器会共用
/// 解压出的二进制与压缩产物而串包；target 进目录后各架构彻底隔离。`.tar.gz`
/// 本身仍由 `cache::cache_path` 按 target 命名。
fn payload_cache_dir(home: &Path, version: &str, target: &str) -> PathBuf {
    home.join("remote-cache").join(version).join(target)
}

/// 载荷 sha256 的前 16 位 hex 作为 `.part` 的 tag：不同内容不会复用同一个半截文件。
pub fn upload_tag(payload_sha256_hex: &str) -> String {
    payload_sha256_hex.chars().take(16).collect()
}

/// 远端暂存文件名：`.upload.<sha16>.part`。
pub fn upload_part_name(payload_sha256_hex: &str) -> String {
    format!(".upload.{}.part", upload_tag(payload_sha256_hex))
}

/// 本机文件的 sha256（小写 hex）。
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

// ---- 选路/载荷准备 ----

/// 待上传载荷的来源。
#[derive(Debug, Clone, Copy)]
pub enum TransferSource<'a> {
    /// 本地下载缓存里的 `.tar.gz`。
    CachedTar(&'a Path),
    /// 原始二进制（`--from` 或本地 sidecar）。
    RawBinary(&'a Path),
}

impl TransferSource<'_> {
    fn terminal_mode(&self) -> TransferMode {
        match self {
            TransferSource::CachedTar(_) => TransferMode::Gzip,
            TransferSource::RawBinary(_) => TransferMode::Raw,
        }
    }
}

struct PreparedPayload {
    mode: TransferMode,
    path: PathBuf,
    payload_sha256: String,
    bin_sha256: Option<String>,
}

fn next_fallback(
    current: TransferMode,
    source: &TransferSource<'_>,
    remote_tools: &RemoteTools,
    local_caps: &LocalCapabilities,
) -> Option<TransferMode> {
    let terminal = source.terminal_mode();
    if current == terminal {
        return None;
    }
    let candidates: Vec<TransferMode> = match current {
        TransferMode::DeltaZstd | TransferMode::Rsync => {
            let mut list = Vec::new();
            if remote_tools.zstd && local_caps.zstd {
                list.push(TransferMode::Zstd);
            }
            if remote_tools.xz && local_caps.xz {
                list.push(TransferMode::Xz);
            }
            list.push(terminal);
            list
        }
        TransferMode::Zstd => {
            let mut list = Vec::new();
            if remote_tools.xz && local_caps.xz {
                list.push(TransferMode::Xz);
            }
            list.push(terminal);
            list
        }
        TransferMode::Xz => vec![terminal],
        TransferMode::Gzip | TransferMode::Raw => Vec::new(),
    };
    candidates.into_iter().next()
}

fn run_tool(cmd: &mut Command, label: &str) -> Result<(), String> {
    configure_no_window(cmd);
    let output = cmd
        .output()
        .map_err(|error| format!("failed to start {label}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// 拿到可压缩的本地二进制：原始来源直接用；tar.gz 来源解压一次到缓存目录并复用。
fn ensure_binary(source: &TransferSource<'_>, cache_dir: &Path) -> Result<PathBuf, String> {
    match source {
        TransferSource::RawBinary(path) => {
            if !path.is_file() {
                return Err(format!("local binary {} does not exist", path.display()));
            }
            Ok(path.to_path_buf())
        }
        TransferSource::CachedTar(tar) => {
            let bin = cache_dir.join("yi-agent");
            if bin.is_file() {
                return Ok(bin);
            }
            std::fs::create_dir_all(cache_dir)
                .map_err(|error| format!("{}: {error}", cache_dir.display()))?;
            let mut cmd = Command::new("tar");
            configure_no_window(&mut cmd);
            cmd.arg("-xzf").arg(tar).arg("-C").arg(cache_dir);
            let output = cmd
                .output()
                .map_err(|error| format!("failed to start tar: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "tar -xzf {} failed: {}",
                    tar.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            if !bin.is_file() {
                return Err(format!("{} contained no yi-agent binary", tar.display()));
            }
            Ok(bin)
        }
    }
}

/// 压缩产物缓存路径。
///
/// `CachedTar` 的 `.tar.gz` 按 `version + target` 缓存且下载时已校验内容，
/// 固定名即可复用；`RawBinary`（`--from` / 本地 sidecar）的源文件随时可能被
/// 替换，用源内容 sha16 作 key，换了文件就不会误用上一份旧压缩产物。
fn compressed_artifact_path(
    cache_dir: &Path,
    extension: &str,
    source: &TransferSource<'_>,
    bin_sha256: &str,
) -> PathBuf {
    match source {
        TransferSource::CachedTar(_) => cache_dir.join(format!("yi-agent.{extension}")),
        TransferSource::RawBinary(_) => {
            cache_dir.join(format!("yi-agent.{}.{extension}", upload_tag(bin_sha256)))
        }
    }
}

fn prepare_for_mode(
    home: &Path,
    version: &str,
    target: &str,
    source: &TransferSource<'_>,
    prev_version: Option<&str>,
    mode: TransferMode,
) -> Result<PreparedPayload, String> {
    let cache_dir = payload_cache_dir(home, version, target);
    match mode {
        TransferMode::Gzip => match source {
            TransferSource::CachedTar(tar) => Ok(PreparedPayload {
                mode,
                payload_sha256: sha256_file_hex(tar)?,
                path: tar.to_path_buf(),
                bin_sha256: None,
            }),
            TransferSource::RawBinary(_) => {
                Err("gzip mode requires a cached tar.gz payload".to_string())
            }
        },
        TransferMode::Raw | TransferMode::Rsync => {
            let bin = ensure_binary(source, &cache_dir)?;
            let sha = sha256_file_hex(&bin)?;
            Ok(PreparedPayload {
                mode,
                path: bin,
                payload_sha256: sha.clone(),
                bin_sha256: Some(sha),
            })
        }
        TransferMode::Zstd => {
            let bin = ensure_binary(source, &cache_dir)?;
            std::fs::create_dir_all(&cache_dir)
                .map_err(|error| format!("{}: {error}", cache_dir.display()))?;
            let bin_sha256 = sha256_file_hex(&bin)?;
            let artifact = compressed_artifact_path(&cache_dir, "zst", source, &bin_sha256);
            if !artifact.is_file() {
                let mut cmd = Command::new("zstd");
                cmd.arg("-19").arg("-f").arg(&bin).arg("-o").arg(&artifact);
                if let Err(error) = run_tool(&mut cmd, "zstd") {
                    let _ = std::fs::remove_file(&artifact);
                    return Err(error);
                }
            }
            let payload_sha256 = sha256_file_hex(&artifact)?;
            Ok(PreparedPayload {
                mode,
                path: artifact,
                payload_sha256,
                bin_sha256: Some(bin_sha256),
            })
        }
        TransferMode::Xz => {
            let bin = ensure_binary(source, &cache_dir)?;
            std::fs::create_dir_all(&cache_dir)
                .map_err(|error| format!("{}: {error}", cache_dir.display()))?;
            let bin_sha256 = sha256_file_hex(&bin)?;
            let artifact = compressed_artifact_path(&cache_dir, "xz", source, &bin_sha256);
            if !artifact.is_file() {
                let file = std::fs::File::create(&artifact)
                    .map_err(|error| format!("{}: {error}", artifact.display()))?;
                let mut cmd = Command::new("xz");
                configure_no_window(&mut cmd);
                cmd.arg("-6").arg("-kc").arg(&bin).stdout(Stdio::from(file));
                let output = cmd
                    .output()
                    .map_err(|error| format!("failed to start xz: {error}"))?;
                if !output.status.success() {
                    let _ = std::fs::remove_file(&artifact);
                    return Err(format!(
                        "xz failed ({}): {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
            }
            let payload_sha256 = sha256_file_hex(&artifact)?;
            Ok(PreparedPayload {
                mode,
                path: artifact,
                payload_sha256,
                bin_sha256: Some(bin_sha256),
            })
        }
        TransferMode::DeltaZstd => {
            let prev = prev_version
                .filter(|value| version_is_safe(value))
                .ok_or_else(|| "delta-zstd requires a previous version".to_string())?;
            let prev_bin = local_baseline_path(home, prev, target);
            if !prev_bin.is_file() {
                return Err(format!(
                    "local baseline {} does not exist",
                    prev_bin.display()
                ));
            }
            let bin = ensure_binary(source, &cache_dir)?;
            std::fs::create_dir_all(&cache_dir)
                .map_err(|error| format!("{}: {error}", cache_dir.display()))?;
            let patch = cache_dir.join(format!("yi-agent.{prev}.patch.zst"));
            if !patch.is_file() {
                let mut cmd = Command::new("zstd");
                cmd.arg("-19")
                    .arg(format!("--patch-from={}", prev_bin.display()))
                    .arg(&bin)
                    .arg("-o")
                    .arg(&patch);
                if let Err(error) = run_tool(&mut cmd, "zstd --patch-from") {
                    let _ = std::fs::remove_file(&patch);
                    return Err(error);
                }
            }
            let patch_size = std::fs::metadata(&patch)
                .map(|meta| meta.len())
                .unwrap_or(0);
            if patch_size == 0 {
                let _ = std::fs::remove_file(&patch);
                return Err("delta patch is empty".to_string());
            }
            let baseline_size = match source {
                TransferSource::CachedTar(tar) => {
                    std::fs::metadata(tar).map(|meta| meta.len()).unwrap_or(0)
                }
                TransferSource::RawBinary(path) => {
                    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
                }
            };
            if baseline_size > 0 && patch_size.saturating_mul(100) >= baseline_size * 80 {
                return Err(format!(
                    "delta patch ({patch_size} bytes) is not at least 20% smaller than the full payload ({baseline_size} bytes)"
                ));
            }
            let payload_sha256 = sha256_file_hex(&patch)?;
            let bin_sha256 = sha256_file_hex(&bin)?;
            Ok(PreparedPayload {
                mode,
                path: patch,
                payload_sha256,
                bin_sha256: Some(bin_sha256),
            })
        }
    }
}

// ---- 可注入的远端 shell ----

/// 远端命令执行边界。生产实现走 `ssh`（带 mux）；单测用本地 `/bin/sh`。
pub trait Shell {
    /// 跑一条命令并捕获 stdout。非零退出返回带 stderr 的错误。
    fn run(&self, command: &str) -> Result<String, String>;
    /// 拉起一条从 stdin 读数据的命令（`stdin` 必须 piped）。
    fn spawn_with_stdin(&self, command: &str) -> Result<Child, String>;
    /// 失败反馈钩子：生产实现据此在 mux 失败后自动降级为普通 ssh。
    fn note_failure(&self, _error: &str) {}
    /// 当前生效的 mux socket 路径：mux 失败降级后应返回 `None`。
    fn effective_mux(&self) -> Option<&Path> {
        None
    }
}

struct SshShell<'a> {
    host: &'a str,
    port: Option<u16>,
    mux: Option<&'a Path>,
    mux_disabled: Cell<bool>,
}

impl<'a> SshShell<'a> {
    fn new(host: &'a str, port: Option<u16>, mux: Option<&'a Path>) -> Self {
        Self {
            host,
            port,
            mux,
            mux_disabled: Cell::new(false),
        }
    }
}

impl Shell for SshShell<'_> {
    fn run(&self, command: &str) -> Result<String, String> {
        run_remote_with_mux(self.host, self.port, self.effective_mux(), command)
    }

    fn spawn_with_stdin(&self, command: &str) -> Result<Child, String> {
        ensure_ssh_client_available("ssh")?;
        let mut cmd = Command::new("ssh");
        configure_no_window(&mut cmd);
        cmd.args(super::install::ssh_args_with_mux(
            self.host,
            self.port,
            self.effective_mux(),
            command,
        ));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        cmd.spawn()
            .map_err(|error| format!("failed to start ssh `{}`: {error}", self.host))
    }

    fn note_failure(&self, error: &str) {
        if self.mux.is_some() && super::install::is_mux_failure(error) {
            self.mux_disabled.set(true);
        }
    }

    fn effective_mux(&self) -> Option<&Path> {
        if self.mux_disabled.get() {
            None
        } else {
            self.mux
        }
    }
}

// ---- 断点续传上传 ----

fn query_offset_command(dir_word: &str, part_name: &str) -> String {
    format!(
        "DIR={dir_word}; PART=\"$DIR/{part_name}\"; mkdir -p \"$DIR\" && (wc -c < \"$PART\" 2>/dev/null || echo 0)"
    )
}

fn reset_part_command(dir_word: &str, part_name: &str) -> String {
    format!("DIR={dir_word}; rm -f \"$DIR/{part_name}\"")
}

fn stream_command(dir_word: &str, part_name: &str) -> String {
    format!("DIR={dir_word}; PART=\"$DIR/{part_name}\"; mkdir -p \"$DIR\" && cat >> \"$PART\"")
}

/// 从远端命令 stdout 里取最后一行纯数字作为 offset；夹杂 motd 等噪声也能容错。
fn parse_offset(stdout: &str) -> u64 {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

enum WriteEvent {
    Sent(u64),
    Done,
    Failed(String),
}

/// 纯 SSH 断点续传：最多 3 次尝试，每轮先查远端 `.part` 大小再从本地 `seek(offset)`
/// 续写。单次尝试内以 `idle_timeout` 检测停滞：45 秒没有字节写出即 kill 触发重连。
#[allow(clippy::too_many_arguments)]
pub fn upload_part_resumable(
    shell: &dyn Shell,
    local: &Path,
    dir_word: &str,
    part_name: &str,
    mode: &'static str,
    backoffs: &[Duration],
    idle_timeout: Duration,
    on_progress: Option<&dyn Fn(TransferProgress)>,
) -> Result<(), String> {
    let total = std::fs::metadata(local)
        .map_err(|error| format!("{}: {error}", local.display()))?
        .len();
    let mut last_error = String::new();
    for attempt in 0..MAX_UPLOAD_ATTEMPTS {
        match upload_attempt(
            shell,
            local,
            dir_word,
            part_name,
            mode,
            total,
            idle_timeout,
            on_progress,
        ) {
            Ok(()) => return Ok(()),
            Err(error) => {
                shell.note_failure(&error);
                last_error = error;
                if attempt + 1 < MAX_UPLOAD_ATTEMPTS {
                    let backoff = backoffs
                        .get(attempt)
                        .copied()
                        .unwrap_or(Duration::from_secs(5));
                    if !backoff.is_zero() {
                        std::thread::sleep(backoff);
                    }
                }
            }
        }
    }
    Err(format!(
        "upload failed after {MAX_UPLOAD_ATTEMPTS} attempts: {last_error}"
    ))
}

#[allow(clippy::too_many_arguments)]
fn upload_attempt(
    shell: &dyn Shell,
    local: &Path,
    dir_word: &str,
    part_name: &str,
    mode: &'static str,
    total: u64,
    idle_timeout: Duration,
    on_progress: Option<&dyn Fn(TransferProgress)>,
) -> Result<(), String> {
    let emit = |transferred: u64, resumed: bool, bytes_per_sec: Option<u64>| -> TransferProgress {
        let progress = TransferProgress {
            transferred_bytes: transferred,
            total_bytes: Some(total),
            bytes_per_sec,
            resumed,
            mode,
        };
        if let Some(callback) = on_progress {
            callback(progress);
        }
        progress
    };

    let offset_output = shell.run(&query_offset_command(dir_word, part_name))?;
    let mut offset = parse_offset(&offset_output);
    if offset > total {
        shell.run(&reset_part_command(dir_word, part_name))?;
        offset = 0;
    }
    let resumed = offset > 0;
    if offset == total {
        emit(total, resumed, None);
        return Ok(());
    }
    emit(offset, resumed, None);

    let mut child = shell.spawn_with_stdin(&stream_command(dir_word, part_name))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "upload child has no stdin pipe".to_string())?;

    let stderr_reader = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stderr.read_to_end(&mut buffer);
            String::from_utf8_lossy(&buffer).into_owned()
        })
    });

    let (tx, rx) = mpsc::channel::<WriteEvent>();
    let source = local.to_path_buf();
    let writer = std::thread::spawn(move || {
        let mut file = match std::fs::File::open(&source) {
            Ok(file) => file,
            Err(error) => {
                let _ = tx.send(WriteEvent::Failed(format!("{}: {error}", source.display())));
                return;
            }
        };
        if let Err(error) = file.seek(SeekFrom::Start(offset)) {
            let _ = tx.send(WriteEvent::Failed(format!(
                "{}: seek {offset}: {error}",
                source.display()
            )));
            return;
        }
        let mut buffer = vec![0u8; STREAM_CHUNK];
        loop {
            let read = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    let _ = tx.send(WriteEvent::Failed(format!(
                        "{}: read: {error}",
                        source.display()
                    )));
                    return;
                }
            };
            if let Err(error) = stdin.write_all(&buffer[..read]) {
                let _ = tx.send(WriteEvent::Failed(format!(
                    "writing to upload stream failed: {error}"
                )));
                return;
            }
            if tx.send(WriteEvent::Sent(read as u64)).is_err() {
                return;
            }
        }
        let _ = stdin.flush();
        drop(stdin);
        let _ = tx.send(WriteEvent::Done);
    });

    let mut sent: u64 = 0;
    let mut window_start = Instant::now();
    let mut window_bytes: u64 = 0;
    let mut rate: Option<u64> = None;
    let outcome: Result<(), String> = loop {
        match rx.recv_timeout(idle_timeout) {
            Ok(WriteEvent::Sent(bytes)) => {
                sent += bytes;
                window_bytes += bytes;
                let elapsed = window_start.elapsed();
                if elapsed >= RATE_WINDOW {
                    let secs = elapsed.as_secs_f64();
                    if secs > 0.0 {
                        rate = Some((window_bytes as f64 / secs) as u64);
                    }
                    window_start = Instant::now();
                    window_bytes = 0;
                } else if rate.is_none() && elapsed >= Duration::from_millis(200) {
                    let secs = elapsed.as_secs_f64();
                    if secs > 0.0 {
                        rate = Some((window_bytes as f64 / secs) as u64);
                    }
                }
                emit(offset + sent, resumed, rate);
            }
            Ok(WriteEvent::Done) => break Ok(()),
            Ok(WriteEvent::Failed(error)) => break Err(error),
            Err(RecvTimeoutError::Timeout) => {
                break Err(format!(
                    "upload stalled: no bytes written for {}s",
                    idle_timeout.as_secs()
                ))
            }
            Err(RecvTimeoutError::Disconnected) => {
                break Err("upload writer stopped unexpectedly".to_string())
            }
        }
    };

    let status = match outcome {
        Ok(()) => {
            let _ = writer.join();
            child.wait()
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer.join();
            let stderr = stderr_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            return Err(if stderr.trim().is_empty() {
                error
            } else {
                format!("{error}: {}", stderr.trim())
            });
        }
    };

    let stderr = stderr_reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    match status {
        Ok(status) if status.success() => {
            emit(offset + sent, resumed, rate);
            Ok(())
        }
        Ok(status) => Err(if stderr.trim().is_empty() {
            format!("remote upload stream failed ({status})")
        } else {
            format!("remote upload stream failed ({status}): {}", stderr.trim())
        }),
        Err(error) => Err(format!("waiting for upload stream failed: {error}")),
    }
}

// ---- 远端单步校验 + 解压 + 原子落位 + 清理 ----

fn remote_sha_command(tool: Sha256Tool, target_expr: &str) -> String {
    match tool {
        Sha256Tool::Sha256Sum => format!("sha256sum {target_expr}"),
        Sha256Tool::Shasum => format!("shasum -a 256 {target_expr}"),
    }
}

/// 生成远端校验/解压/原子落位/清理命令（显式 stage 名，供 rsync 复用同一 stage）。
#[allow(clippy::too_many_arguments)]
pub fn finalize_command_with_stage(
    version: &str,
    tag: &str,
    mode: TransferMode,
    sha_tool: Option<Sha256Tool>,
    expected_sha256: Option<&str>,
    prev_version: Option<&str>,
    expected_bin_sha256: Option<&str>,
    stage_id: &str,
) -> String {
    if !version_is_safe(version) {
        return format!("echo {} >&2; exit 1", sh_quote("refusing unsafe version"));
    }
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!("DIR={}", remote_dir_word(version)));
    parts.push(format!("PART=\"$DIR/{}\"", upload_part_name(tag)));
    parts.push(format!("STAGE=\"$DIR/.stage-{stage_id}\""));
    parts.push("BIN=\"$DIR/yi-agent\"".to_string());
    parts.push("mkdir -p \"$DIR\" || exit 1".to_string());

    if let (Some(tool), Some(expected)) = (sha_tool, expected_sha256.filter(|v| !v.is_empty())) {
        parts.push(format!(
            "ACTUAL=$({} 2>/dev/null | awk '{{print $1}}')",
            remote_sha_command(tool, "\"$PART\"")
        ));
        parts.push(format!(
            "if [ \"$ACTUAL\" != {} ]; then rm -f \"$PART\"; echo \"sha256 mismatch for $PART: expected {}, got ${{ACTUAL:-missing}}\" >&2; exit 1; fi",
            sh_quote(expected),
            expected
        ));
    }

    parts.push("mkdir -p \"$STAGE\" || exit 1".to_string());
    match mode {
        TransferMode::DeltaZstd => {
            let prev = prev_version.filter(|value| version_is_safe(value));
            match prev {
                Some(prev) => parts.push(format!(
                    "zstd -d -f --patch-from=\"$HOME/.yi-agent/bin/{prev}/yi-agent\" \"$PART\" -o \"$STAGE/yi-agent\" || exit 1"
                )),
                None => parts.push("echo \"delta-zstd requires a previous version\" >&2; exit 1".to_string()),
            }
        }
        TransferMode::Zstd => {
            parts.push("zstd -d -f \"$PART\" -o \"$STAGE/yi-agent\" || exit 1".to_string());
        }
        TransferMode::Xz => {
            parts.push("xz -dc \"$PART\" > \"$STAGE/yi-agent\" || exit 1".to_string());
        }
        TransferMode::Gzip => {
            parts.push("tar -xzf \"$PART\" -C \"$STAGE\" || exit 1".to_string());
        }
        TransferMode::Raw => {
            parts.push("mv -f \"$PART\" \"$STAGE/yi-agent\" || exit 1".to_string());
        }
        // rsync 已经把文件块级同步进同一 stage，这里无需解码。
        TransferMode::Rsync => {}
    }

    if let (Some(tool), Some(expected)) = (sha_tool, expected_bin_sha256.filter(|v| !v.is_empty()))
    {
        parts.push(format!(
            "STAGE_SHA=$({} 2>/dev/null | awk '{{print $1}}')",
            remote_sha_command(tool, "\"$STAGE/yi-agent\"")
        ));
        parts.push(format!(
            "if [ \"$STAGE_SHA\" != {} ]; then rm -rf \"$STAGE\"; echo \"decoded binary sha256 mismatch: expected {}, got ${{STAGE_SHA:-missing}}\" >&2; exit 1; fi",
            sh_quote(expected),
            expected
        ));
    }

    parts.push(
        "chmod +x \"$STAGE/yi-agent\" && mv -f \"$STAGE/yi-agent\" \"$BIN\" || exit 1".to_string(),
    );
    parts.push("rm -f \"$DIR\"/.upload.*.part 2>/dev/null".to_string());
    parts.push("rm -rf \"$DIR\"/.stage-* 2>/dev/null".to_string());
    parts.push(remote_prune_old_versions_cmd(version));
    parts.join("; ")
}

/// 生成远端校验/解压/原子落位/清理命令（自动生成 stage uuid）。
pub fn finalize_command(
    version: &str,
    tag: &str,
    mode: TransferMode,
    sha_tool: Option<Sha256Tool>,
    expected_sha256: Option<&str>,
    prev_version: Option<&str>,
    expected_bin_sha256: Option<&str>,
) -> String {
    let stage_id = uuid::Uuid::new_v4().simple().to_string();
    finalize_command_with_stage(
        version,
        tag,
        mode,
        sha_tool,
        expected_sha256,
        prev_version,
        expected_bin_sha256,
        &stage_id,
    )
}

/// 远端旧版本回收：保留 `keep_version`、最近 1 个旧版本目录，以及**正在运行**
/// 的那一版（`remote-app-server.meta.json` 的 `version`），其余删除。
///
/// 只认「名字以 ASCII 数字开头、是目录、含可执行 `yi-agent`」的条目，避免误删
/// 用户放进 `bin/` 的其他东西；`keep_version` 本身永不删除。POSIX sh 写法。
///
/// 为什么要额外看 `meta.json`：常驻 app-server 是把二进制从 `bin/<ver>/yi-agent`
/// 拉起来的进程，删掉那个目录等于给活着的 daemon 抽掉脚下的地板——它崩溃后再也
/// 拉不起来，而 meta.json 里的版本可能既不是 `keep_version` 也不是「最新旧版」
/// （例如用户升级后一直没重连，跑着的还是两次升级前的版本）。
pub fn remote_prune_old_versions_cmd(keep_version: &str) -> String {
    let keep = sh_quote(keep_version);
    format!(
        "ROOT=\"$HOME/.yi-agent/bin\"; KEEP={keep}; RUNNING=$(sed -n 's/.*\"version\"[[:space:]]*:[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p' \"$HOME/.yi-agent/remote-app-server.meta.json\" 2>/dev/null | head -n 1); KEPT=''; if [ -d \"$ROOT\" ]; then for d in $(ls -1t \"$ROOT\" 2>/dev/null); do case \"$d\" in [0-9]*) ;; *) continue;; esac; [ -d \"$ROOT/$d\" ] || continue; [ -x \"$ROOT/$d/yi-agent\" ] || continue; [ \"$d\" = \"$KEEP\" ] && continue; [ -n \"$RUNNING\" ] && [ \"$d\" = \"$RUNNING\" ] && continue; if [ -z \"$KEPT\" ]; then KEPT=\"$d\"; else rm -rf \"$ROOT/$d\"; fi; done; fi"
    )
}

// ---- 顶层入口 ----

/// 一次安装上传请求。
pub struct UploadRequest<'a> {
    pub home: &'a Path,
    pub host: &'a str,
    pub port: Option<u16>,
    pub mux: Option<&'a Path>,
    pub version: &'a str,
    pub target: &'a str,
    pub source: TransferSource<'a>,
    pub tools: &'a RemoteTools,
    pub prev_version: Option<&'a str>,
    pub progress: Option<&'a dyn Fn(TransferProgress)>,
    pub on_stage: Option<&'a dyn Fn(&'static str)>,
}

/// 选路 → 准备载荷 → 上传（rsync 或纯 SSH 断点续传）→ 远端原子落位。
///
/// 失败降级对调用方透明：delta 生成/还原失败降级全量；rsync 失败降级纯 SSH；
/// 压缩工具不可用继续下探到 gzip/raw。
pub fn upload_resumable_and_install(request: &UploadRequest<'_>) -> Result<(), String> {
    if !version_is_safe(request.version) {
        return Err(format!(
            "binary version `{}` is not a safe path segment",
            request.version
        ));
    }
    if !version_is_safe(request.target) {
        return Err(format!(
            "binary target `{}` is not a safe path segment",
            request.target
        ));
    }
    let prev_version = request.prev_version.filter(|value| version_is_safe(value));
    let local_caps = LocalCapabilities::detect_local_capabilities();
    let is_from_file = matches!(request.source, TransferSource::RawBinary(_));
    let has_local_baseline = prev_version
        .map(|version| local_baseline_path(request.home, version, request.target).is_file())
        .unwrap_or(false);
    let remote_has_baseline = prev_version.is_some();
    let chosen = choose_transfer_mode(
        is_from_file,
        has_local_baseline,
        remote_has_baseline,
        request.tools,
        &local_caps,
    );
    let shell = SshShell::new(request.host, request.port, request.mux);

    let mut mode = chosen;
    let mut retrying = false;
    loop {
        if retrying {
            // 上一轮可能已经报过 "unpacking"（远端校验/解压失败后降级重传），
            // 重新进入上传阶段要让 UI 回到 "uploading"。
            if let Some(on_stage) = request.on_stage {
                on_stage("uploading");
            }
        }
        retrying = true;
        let failure = match prepare_for_mode(
            request.home,
            request.version,
            request.target,
            &request.source,
            prev_version,
            mode,
        ) {
            Ok(prepared) => {
                let outcome = if prepared.mode == TransferMode::Rsync {
                    run_rsync_transfer(&shell, &prepared, request, prev_version)
                } else {
                    run_pure_ssh_transfer(&shell, &prepared, request, prev_version)
                };
                match outcome {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        // 只有增量/rsync 失败才值得降级重传一次全量；网络失败直接报错。
                        if matches!(mode, TransferMode::DeltaZstd | TransferMode::Rsync) {
                            error
                        } else {
                            return Err(error);
                        }
                    }
                }
            }
            Err(error) => error,
        };
        match next_fallback(mode, &request.source, request.tools, &local_caps) {
            Some(next) => mode = next,
            None => return Err(failure),
        }
    }
}

fn run_pure_ssh_transfer(
    shell: &dyn Shell,
    prepared: &PreparedPayload,
    request: &UploadRequest<'_>,
    prev_version: Option<&str>,
) -> Result<(), String> {
    let dir_word = remote_dir_word(request.version);
    let part_name = upload_part_name(&prepared.payload_sha256);
    upload_part_resumable(
        shell,
        &prepared.path,
        &dir_word,
        &part_name,
        prepared.mode.as_str(),
        &DEFAULT_BACKOFFS,
        DEFAULT_IDLE_TIMEOUT,
        request.progress,
    )?;
    if let Some(on_stage) = request.on_stage {
        on_stage("unpacking");
    }
    let sha_tool = request.tools.sha256;
    let expected_payload = if sha_tool.is_some() {
        Some(prepared.payload_sha256.as_str())
    } else {
        None
    };
    let delta_prev = if prepared.mode == TransferMode::DeltaZstd {
        prev_version
    } else {
        None
    };
    let expected_bin = if sha_tool.is_some() {
        prepared.bin_sha256.as_deref()
    } else {
        None
    };
    let command = finalize_command(
        request.version,
        &prepared.payload_sha256,
        prepared.mode,
        sha_tool,
        expected_payload,
        delta_prev,
        expected_bin,
    );
    shell.run(&command).map(|_| ())
}

fn ssh_e_string(port: Option<u16>, mux: Option<&Path>) -> String {
    let mut command =
        String::from("ssh -o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=yes");
    if let Some(port) = port {
        command.push_str(&format!(" -p {port}"));
    }
    if let Some(mux) = mux {
        command.push_str(&format!(
            " -o ControlMaster=auto -o ControlPath={} -o ControlPersist=60",
            sh_quote(&mux.to_string_lossy())
        ));
    }
    command
}

/// 解析 rsync `--info=progress2` 的一行输出：返回（百分比, 速率字节/秒）。
fn parse_rsync_progress_line(line: &str) -> Option<(u64, Option<u64>)> {
    let percent_index = line.find('%')?;
    let prefix = &line[..percent_index];
    let digits: String = prefix
        .chars()
        .rev()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if digits.is_empty() {
        return None;
    }
    let percent: u64 = digits.parse().ok()?;
    let mut bytes_per_sec = None;
    for token in line.split_whitespace() {
        if !token.ends_with("/s") || token.contains('%') {
            continue;
        }
        let number_part = token.trim_end_matches("/s");
        let split_at = number_part
            .char_indices()
            .find(|(_, ch)| !ch.is_ascii_digit() && *ch != '.')
            .map(|(index, _)| index)
            .unwrap_or(number_part.len());
        let (number, unit) = number_part.split_at(split_at);
        let Ok(value) = number.parse::<f64>() else {
            continue;
        };
        let multiplier = match unit.trim().to_ascii_lowercase().as_str() {
            "b" | "" => 1.0,
            "k" | "kb" | "kib" => 1024.0,
            "m" | "mb" | "mib" => 1024.0 * 1024.0,
            "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
            _ => continue,
        };
        bytes_per_sec = Some((value * multiplier) as u64);
        break;
    }
    Some((percent, bytes_per_sec))
}

fn run_rsync_transfer(
    shell: &dyn Shell,
    prepared: &PreparedPayload,
    request: &UploadRequest<'_>,
    prev_version: Option<&str>,
) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("rsync transfer is only supported on unix".to_string());
    }
    let stage_id = uuid::Uuid::new_v4().simple().to_string();
    let stage_dir = format!(".stage-{stage_id}");
    let remote_stage = format!("\"$HOME/.yi-agent/bin/{}/{stage_dir}\"", request.version);
    let prep_command = match prev_version {
        Some(prev) => format!(
            "mkdir -p {remote_stage} && (cp -f \"$HOME/.yi-agent/bin/{prev}/yi-agent\" \"$HOME/.yi-agent/bin/{}/{stage_dir}/yi-agent\" 2>/dev/null || true)",
            request.version
        ),
        None => format!("mkdir -p {remote_stage}"),
    };
    shell.run(&prep_command)?;

    let total = std::fs::metadata(&prepared.path)
        .map_err(|error| format!("{}: {error}", prepared.path.display()))?
        .len();
    let mut cmd = Command::new("rsync");
    configure_no_window(&mut cmd);
    cmd.arg("-az")
        .arg("--partial")
        .arg("--inplace")
        .arg("--timeout=45")
        .arg("--info=progress2")
        .arg("-e")
        .arg(ssh_e_string(request.port, shell.effective_mux()))
        .arg(&prepared.path)
        .arg(format!(
            "{}:.yi-agent/bin/{}/{stage_dir}/yi-agent",
            request.host, request.version
        ));
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|error| format!("failed to start rsync: {error}"))?;
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stderr.read_to_end(&mut buffer);
            String::from_utf8_lossy(&buffer).into_owned()
        })
    });
    if let Some(mut stdout) = child.stdout.take() {
        let mut chunk = [0u8; 1024];
        let mut pending = String::new();
        let mut last_percent: Option<u64> = None;
        let mut last_rate: Option<u64> = None;
        loop {
            let read = match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            pending.push_str(&String::from_utf8_lossy(&chunk[..read]));
            let segments: Vec<String> = pending.split(['\r', '\n']).map(str::to_string).collect();
            let tail = segments.last().cloned().unwrap_or_default();
            for segment in &segments[..segments.len().saturating_sub(1)] {
                if let Some((percent, rate)) = parse_rsync_progress_line(segment) {
                    last_percent = Some(percent);
                    if rate.is_some() {
                        last_rate = rate;
                    }
                }
            }
            if let Some((percent, rate)) = parse_rsync_progress_line(&tail) {
                last_percent = Some(percent);
                if rate.is_some() {
                    last_rate = rate;
                }
            }
            pending = tail;
            if let (Some(percent), Some(callback)) = (last_percent, request.progress) {
                callback(TransferProgress {
                    transferred_bytes: total.saturating_mul(percent.min(100)) / 100,
                    total_bytes: Some(total),
                    bytes_per_sec: last_rate,
                    resumed: false,
                    mode: TransferMode::Rsync.as_str(),
                });
            }
        }
    }
    let status = child
        .wait()
        .map_err(|error| format!("waiting for rsync failed: {error}"))?;
    let stderr = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if !status.success() {
        return Err(format!("rsync failed ({status}): {}", stderr.trim()));
    }
    if let Some(callback) = request.progress {
        callback(TransferProgress {
            transferred_bytes: total,
            total_bytes: Some(total),
            bytes_per_sec: None,
            resumed: false,
            mode: TransferMode::Rsync.as_str(),
        });
    }

    if let Some(on_stage) = request.on_stage {
        on_stage("unpacking");
    }
    let sha_tool = request.tools.sha256;
    let expected_bin = if sha_tool.is_some() {
        prepared.bin_sha256.as_deref()
    } else {
        None
    };
    let command = finalize_command_with_stage(
        request.version,
        &prepared.payload_sha256,
        TransferMode::Rsync,
        sha_tool,
        None,
        None,
        expected_bin,
        &stage_id,
    );
    shell.run(&command).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(zstd: bool, xz: bool, rsync: bool) -> RemoteTools {
        RemoteTools {
            zstd,
            xz,
            rsync,
            sha256: None,
        }
    }

    fn caps(zstd: bool, xz: bool, rsync: bool) -> LocalCapabilities {
        LocalCapabilities { zstd, xz, rsync }
    }

    #[test]
    fn choose_transfer_mode_prefers_delta_zstd_then_rsync_then_zstd_xz_gzip() {
        let all_remote = tools(true, true, true);
        let all_local = caps(true, true, true);

        // Raw binary sources (FromFile / local sidecar): only recompress or raw.
        assert_eq!(
            choose_transfer_mode(true, false, false, &all_remote, &all_local),
            TransferMode::Zstd
        );
        assert_eq!(
            choose_transfer_mode(true, true, true, &tools(false, true, true), &all_local),
            TransferMode::Xz,
            "from-file falls to xz when remote zstd is missing"
        );
        assert_eq!(
            choose_transfer_mode(
                true,
                true,
                true,
                &tools(true, true, false),
                &caps(false, true, true)
            ),
            TransferMode::Xz,
            "from-file needs local zstd too"
        );
        assert_eq!(
            choose_transfer_mode(true, false, false, &tools(false, false, false), &all_local),
            TransferMode::Raw,
            "from-file falls back to raw when no compressor is usable"
        );

        // Cached tar: priority order and every fallback.
        assert_eq!(
            choose_transfer_mode(false, true, true, &all_remote, &all_local),
            TransferMode::DeltaZstd
        );
        assert_eq!(
            choose_transfer_mode(false, false, true, &all_remote, &all_local),
            TransferMode::Rsync,
            "no local baseline skips delta"
        );
        assert_eq!(
            choose_transfer_mode(false, true, false, &all_remote, &all_local),
            TransferMode::Rsync,
            "no remote baseline skips delta"
        );
        assert_eq!(
            choose_transfer_mode(false, true, true, &tools(true, true, false), &all_local),
            TransferMode::DeltaZstd,
            "delta still wins over rsync when rsync is missing"
        );
        assert_eq!(
            choose_transfer_mode(false, false, true, &tools(true, true, false), &all_local),
            TransferMode::Zstd,
            "no remote rsync skips rsync and falls to zstd"
        );
        assert_eq!(
            choose_transfer_mode(false, true, true, &all_remote, &caps(true, true, false)),
            TransferMode::DeltaZstd,
            "delta does not depend on rsync"
        );
        assert_eq!(
            choose_transfer_mode(false, true, false, &all_remote, &caps(true, true, false)),
            TransferMode::Zstd,
            "no local rsync skips rsync and falls to zstd"
        );
        assert_eq!(
            choose_transfer_mode(
                false,
                true,
                true,
                &tools(true, true, true),
                &caps(false, true, true)
            ),
            TransferMode::Rsync,
            "no local zstd skips delta"
        );
        assert_eq!(
            choose_transfer_mode(false, false, false, &tools(true, true, true), &all_local),
            TransferMode::Rsync
        );
        assert_eq!(
            choose_transfer_mode(
                false,
                false,
                false,
                &tools(true, true, false),
                &caps(true, true, false)
            ),
            TransferMode::Zstd
        );
        assert_eq!(
            choose_transfer_mode(
                false,
                false,
                false,
                &tools(false, true, false),
                &caps(true, true, false)
            ),
            TransferMode::Xz
        );
        assert_eq!(
            choose_transfer_mode(
                false,
                false,
                false,
                &tools(true, false, false),
                &caps(false, true, false)
            ),
            TransferMode::Gzip,
            "needs both sides for any compressor"
        );
        assert_eq!(
            choose_transfer_mode(
                false,
                false,
                false,
                &tools(false, false, false),
                &caps(false, false, false)
            ),
            TransferMode::Gzip
        );
    }

    #[test]
    fn transfer_mode_strings_are_stable() {
        assert_eq!(TransferMode::DeltaZstd.as_str(), "delta-zstd");
        assert_eq!(TransferMode::Rsync.as_str(), "rsync");
        assert_eq!(TransferMode::Zstd.as_str(), "zstd");
        assert_eq!(TransferMode::Xz.as_str(), "xz");
        assert_eq!(TransferMode::Gzip.as_str(), "gzip");
        assert_eq!(TransferMode::Raw.as_str(), "raw");
    }

    #[test]
    fn part_filename_includes_sha16_prefix() {
        let dir = tempfile::TempDir::new().unwrap();
        let file_a = dir.path().join("alpha");
        let file_b = dir.path().join("beta");
        std::fs::write(&file_a, b"alpha").unwrap();
        std::fs::write(&file_b, b"beta").unwrap();
        let sha_a = sha256_file_hex(&file_a).unwrap();
        let sha_b = sha256_file_hex(&file_b).unwrap();
        assert_ne!(sha_a, sha_b, "different content must hash differently");

        let part_a = upload_part_name(&sha_a);
        let part_b = upload_part_name(&sha_b);
        assert_ne!(part_a, part_b, "different payloads must not share a .part");
        assert_eq!(part_a, format!(".upload.{}.part", &sha_a[..16]));
        assert_eq!(upload_tag(&sha_a), &sha_a[..16]);
        assert_eq!(part_a.len(), ".upload.".len() + 16 + ".part".len());
        let tag = &part_a[".upload.".len()..part_a.len() - ".part".len()];
        assert!(tag.chars().all(|ch| ch.is_ascii_hexdigit()), "{tag}");
    }

    #[test]
    fn local_cache_paths_include_the_target() {
        let home = Path::new("/h");
        let x86 = local_baseline_path(home, "0.1.19", "x86_64-unknown-linux-gnu");
        let arm = local_baseline_path(home, "0.1.19", "aarch64-apple-darwin");
        assert_ne!(
            x86, arm,
            "different arches for the same version must not share a baseline"
        );
        assert_eq!(
            x86,
            home.join("remote-cache")
                .join("0.1.19")
                .join("x86_64-unknown-linux-gnu")
                .join("yi-agent")
        );
        assert_eq!(
            payload_cache_dir(home, "0.1.19", "x86_64-unknown-linux-gnu"),
            home.join("remote-cache")
                .join("0.1.19")
                .join("x86_64-unknown-linux-gnu")
        );
        assert!(
            x86.starts_with(home.join("remote-cache").join("0.1.19")),
            "payload artifacts must stay under the version directory: {}",
            x86.display()
        );
    }

    #[test]
    fn compressed_artifact_names_are_keyed_for_raw_binaries() {
        let cache = Path::new("/cache/0.1.19/t");
        let tar_source = TransferSource::CachedTar(Path::new("/cache/tar.gz"));
        let raw_source = TransferSource::RawBinary(Path::new("/from/yi-agent"));
        let sha_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        // Cached tar keeps the stable cached names.
        assert_eq!(
            compressed_artifact_path(cache, "zst", &tar_source, sha_a),
            cache.join("yi-agent.zst")
        );
        assert_eq!(
            compressed_artifact_path(cache, "xz", &tar_source, sha_a),
            cache.join("yi-agent.xz")
        );
        // Raw binaries are keyed by source content; changing --from must not reuse stale output.
        let zst_a = compressed_artifact_path(cache, "zst", &raw_source, sha_a);
        let zst_b = compressed_artifact_path(cache, "zst", &raw_source, sha_b);
        assert_ne!(zst_a, zst_b);
        assert_eq!(zst_a, cache.join("yi-agent.aaaaaaaaaaaaaaaa.zst"));
        let xz_a = compressed_artifact_path(cache, "xz", &raw_source, sha_a);
        let xz_b = compressed_artifact_path(cache, "xz", &raw_source, sha_b);
        assert_ne!(xz_a, xz_b);
        assert_eq!(xz_a, cache.join("yi-agent.aaaaaaaaaaaaaaaa.xz"));
    }

    #[test]
    fn raw_binary_zstd_artifacts_are_not_reused_after_the_source_changes() {
        if !local_tool_available("zstd") {
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().join("home");
        let source_a = dir.path().join("yi-agent-a");
        let source_b = dir.path().join("yi-agent-b");
        let bytes_a = deterministic_bytes(4096);
        let bytes_b = deterministic_bytes(8192);
        std::fs::write(&source_a, &bytes_a).unwrap();
        std::fs::write(&source_b, &bytes_b).unwrap();

        let prepared_a = prepare_for_mode(
            &home,
            "0.1.19",
            "x86_64-unknown-linux-gnu",
            &TransferSource::RawBinary(&source_a),
            None,
            TransferMode::Zstd,
        )
        .unwrap();
        let prepared_b = prepare_for_mode(
            &home,
            "0.1.19",
            "x86_64-unknown-linux-gnu",
            &TransferSource::RawBinary(&source_b),
            None,
            TransferMode::Zstd,
        )
        .unwrap();

        assert_ne!(
            prepared_a.path, prepared_b.path,
            "changing --from must not reuse the previous compressed artifact"
        );
        for (prepared, original, expected_bytes) in [
            (&prepared_a, &source_a, &bytes_a),
            (&prepared_b, &source_b, &bytes_b),
        ] {
            assert_eq!(
                prepared.payload_sha256,
                sha256_file_hex(&prepared.path).unwrap()
            );
            let expected_bin_sha = sha256_file_hex(original).unwrap();
            assert_eq!(
                prepared.bin_sha256.as_deref(),
                Some(expected_bin_sha.as_str()),
                "bin sha must come from the current source"
            );
            let decoded = dir.path().join("decoded");
            let status = Command::new("zstd")
                .args(["-q", "-d", "-f"])
                .arg(&prepared.path)
                .arg("-o")
                .arg(&decoded)
                .status()
                .unwrap();
            assert!(status.success(), "zstd -d must decode the artifact");
            assert_eq!(
                std::fs::read(&decoded).unwrap().as_slice(),
                expected_bytes.as_slice(),
                "cached artifact must decode to the current source bytes"
            );
            std::fs::remove_file(&decoded).unwrap();
        }
    }

    #[test]
    fn ssh_e_string_quotes_the_control_path_and_forwards_the_port() {
        let mux = Path::new("/tmp/yi mux.sock");
        let line = ssh_e_string(Some(2222), Some(mux));
        assert!(line.contains("ControlPath='/tmp/yi mux.sock'"), "{line}");
        assert!(line.contains("-p 2222"), "{line}");
        let plain = ssh_e_string(None, None);
        assert!(!plain.contains("ControlPath"), "{plain}");
        assert!(!plain.contains(" -p "), "{plain}");
    }

    #[test]
    fn ssh_shell_stops_using_mux_after_a_mux_failure() {
        let mux = Path::new("/tmp/yi-mux.sock");
        let shell = SshShell::new("dev@host", Some(22), Some(mux));
        assert_eq!(shell.effective_mux(), Some(mux));
        shell.note_failure("muxserver_listen: ControlMaster failed");
        assert_eq!(
            shell.effective_mux(),
            None,
            "after a mux failure the effective mux must disappear"
        );
    }

    #[test]
    fn unsafe_version_finalize_command_exits_non_zero() {
        let cmd = finalize_command(
            "../evil",
            "0123456789abcdef",
            TransferMode::Raw,
            None,
            None,
            None,
            None,
        );
        assert!(cmd.contains("refusing unsafe version"), "{cmd}");
        assert!(cmd.contains("exit 1"), "{cmd}");
    }

    #[test]
    fn parse_offset_uses_the_last_numeric_line() {
        assert_eq!(parse_offset("12345\n"), 12345);
        assert_eq!(parse_offset("Welcome to server\n  4096  \n"), 4096);
        assert_eq!(parse_offset(""), 0);
        assert_eq!(parse_offset("no digits here\n"), 0);
    }

    #[test]
    fn parse_rsync_progress_line_reads_percent_and_rate() {
        assert_eq!(
            parse_rsync_progress_line("    42%   5.20MB/s    0:00:03"),
            Some((42, Some((5.20 * 1024.0 * 1024.0) as u64)))
        );
        assert_eq!(
            parse_rsync_progress_line(" 100%  512.00kB/s    0:00:00 (xfr#1, to-chk=0/1)"),
            Some((100, Some(512 * 1024)))
        );
        assert_eq!(parse_rsync_progress_line("no percentage"), None);
    }

    #[test]
    fn unpack_and_install_command_stages_in_same_dir_and_prunes_old_versions() {
        let cmd = finalize_command(
            "0.1.19",
            "0123456789abcdef",
            TransferMode::Zstd,
            Some(Sha256Tool::Sha256Sum),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            None,
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        );
        assert!(
            !cmd.contains("\"$PART\" \"$PART\""),
            "sha256 must hash the part exactly once: {cmd}"
        );
        assert!(
            !cmd.contains("\"$STAGE/yi-agent\" \"$STAGE/yi-agent\""),
            "sha256 must hash the staged binary exactly once: {cmd}"
        );
        assert!(
            cmd.contains("ACTUAL=$(sha256sum \"$PART\" 2>/dev/null"),
            "sha256 command must receive the part path once: {cmd}"
        );
        assert!(
            cmd.contains("STAGE_SHA=$(sha256sum \"$STAGE/yi-agent\" 2>/dev/null"),
            "sha256 command must receive the staged path once: {cmd}"
        );
        assert!(
            !cmd.contains("DIR=\"\""),
            "DIR must not double-quote the already-quoted dir word: {cmd}"
        );
        assert!(cmd.contains("$HOME/.yi-agent/bin/0.1.19"), "{cmd}");
        assert!(cmd.contains(".stage-"), "{cmd}");
        assert!(cmd.contains(".upload.0123456789abcdef.part"), "{cmd}");
        assert!(cmd.contains("sha256sum"), "{cmd}");
        assert!(cmd.contains("chmod +x"), "{cmd}");
        assert!(cmd.contains("mv -f"), "{cmd}");
        assert!(cmd.contains("zstd -d -f"), "{cmd}");
        assert!(cmd.contains("rm -f \"$DIR\"/.upload.*.part"), "{cmd}");
        assert!(cmd.contains("rm -rf \"$DIR\"/.stage-*"), "{cmd}");
        assert!(cmd.contains("KEEP='0.1.19'"), "{cmd}");
        assert!(
            cmd.contains("STAGE=\"$DIR/.stage-"),
            "stage must live in the same version dir: {cmd}"
        );
        assert!(
            !cmd.contains('\n'),
            "remote command must stay single-line: {cmd}"
        );

        let delta = finalize_command(
            "0.1.19",
            "0123456789abcdef",
            TransferMode::DeltaZstd,
            Some(Sha256Tool::Shasum),
            Some("aaaa"),
            Some("0.1.18"),
            Some("bbbb"),
        );
        assert!(delta.contains("shasum -a 256"), "{delta}");
        assert!(
            delta.contains("--patch-from=\"$HOME/.yi-agent/bin/0.1.18/yi-agent\""),
            "{delta}"
        );

        let xz = finalize_command(
            "0.1.19",
            "0123456789abcdef",
            TransferMode::Xz,
            None,
            None,
            None,
            None,
        );
        assert!(
            xz.contains("xz -dc \"$PART\" > \"$STAGE/yi-agent\""),
            "{xz}"
        );
        let gzip = finalize_command(
            "0.1.19",
            "0123456789abcdef",
            TransferMode::Gzip,
            None,
            None,
            None,
            None,
        );
        assert!(gzip.contains("tar -xzf \"$PART\" -C \"$STAGE\""), "{gzip}");
        let raw = finalize_command(
            "0.1.19",
            "0123456789abcdef",
            TransferMode::Raw,
            None,
            None,
            None,
            None,
        );
        assert!(raw.contains("mv -f \"$PART\" \"$STAGE/yi-agent\""), "{raw}");
    }

    #[cfg(unix)]
    fn available_sha_tool() -> Option<Sha256Tool> {
        for (probe, tool) in [
            ("sha256sum", Sha256Tool::Sha256Sum),
            ("shasum", Sha256Tool::Shasum),
        ] {
            let found = Command::new("/bin/sh")
                .args(["-c", &format!("command -v {probe} >/dev/null 2>&1")])
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if found {
                return Some(tool);
            }
        }
        None
    }

    #[cfg(unix)]
    fn run_finalize(home: &Path, command: &str) -> std::process::Output {
        let script = format!("HOME={} {command}", sh_quote(&home.to_string_lossy()));
        Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .expect("failed to run /bin/sh")
    }

    /// Critical regression: the sha command must hash the file exactly once, and the
    /// generated command must actually verify + chmod + atomically place the binary.
    #[cfg(unix)]
    #[test]
    fn finalize_command_verifies_the_upload_chmods_and_places_the_binary() {
        let Some(tool) = available_sha_tool() else {
            return;
        };
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let version = "0.1.19";
        let bin_dir = home.join(".yi-agent").join("bin").join(version);
        std::fs::create_dir_all(&bin_dir).unwrap();

        let payload = b"#!/bin/sh\necho installed\n".to_vec();
        let payload_file = dir.path().join("payload");
        std::fs::write(&payload_file, &payload).unwrap();
        let expected_sha = sha256_file_hex(&payload_file).unwrap();
        let part_path = bin_dir.join(upload_part_name(&expected_sha));
        std::fs::write(&part_path, &payload).unwrap();

        let command = finalize_command(
            version,
            &expected_sha,
            TransferMode::Raw,
            Some(tool),
            Some(&expected_sha),
            None,
            Some(&expected_sha),
        );
        let output = run_finalize(home, &command);
        assert!(
            output.status.success(),
            "finalize failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let installed = bin_dir.join("yi-agent");
        assert_eq!(std::fs::read(&installed).unwrap(), payload);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
        assert!(
            mode & 0o111 != 0,
            "installed binary must be executable: {mode:o}"
        );
        assert!(
            !part_path.exists(),
            "the .part file must be consumed/cleaned"
        );
        let leftovers: Vec<String> = std::fs::read_dir(&bin_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".stage-") || name.starts_with(".upload."))
            .collect();
        assert!(leftovers.is_empty(), "staging leftovers: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn finalize_command_decodes_a_zstd_payload_and_places_the_binary() {
        let Some(tool) = available_sha_tool() else {
            return;
        };
        if !local_tool_available("zstd") {
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let version = "0.2.0";
        let bin_dir = home.join(".yi-agent").join("bin").join(version);
        std::fs::create_dir_all(&bin_dir).unwrap();

        let binary = b"#!/bin/sh\necho zstd payload\n".to_vec();
        let binary_file = dir.path().join("binary");
        std::fs::write(&binary_file, &binary).unwrap();
        let expected_bin_sha = sha256_file_hex(&binary_file).unwrap();

        let payload_file = dir.path().join("payload.zst");
        let status = Command::new("zstd")
            .args(["-q", "-19", "-f"])
            .arg(&binary_file)
            .arg("-o")
            .arg(&payload_file)
            .status()
            .unwrap();
        assert!(status.success(), "zstd compression must succeed");
        let payload_sha = sha256_file_hex(&payload_file).unwrap();
        let part_path = bin_dir.join(upload_part_name(&payload_sha));
        std::fs::copy(&payload_file, &part_path).unwrap();

        let command = finalize_command(
            version,
            &payload_sha,
            TransferMode::Zstd,
            Some(tool),
            Some(&payload_sha),
            None,
            Some(&expected_bin_sha),
        );
        let output = run_finalize(home, &command);
        assert!(
            output.status.success(),
            "finalize failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let installed = bin_dir.join("yi-agent");
        assert_eq!(std::fs::read(&installed).unwrap(), binary);
        assert!(!part_path.exists());
    }

    #[test]
    fn remote_prune_old_versions_cmd_names_the_kept_version() {
        let cmd = remote_prune_old_versions_cmd("0.1.19");
        assert!(cmd.contains("ROOT=\"$HOME/.yi-agent/bin\""), "{cmd}");
        assert!(cmd.contains("KEEP='0.1.19'"), "{cmd}");
        assert!(cmd.contains("[ \"$d\" = \"$KEEP\" ] && continue"), "{cmd}");
        assert!(cmd.contains("rm -rf \"$ROOT/$d\""), "{cmd}");
        assert!(!cmd.contains('\n'), "{cmd}");
        // 正在运行的那一版由常驻进程自己写在 meta.json 里，必须一并保护：
        // 删掉它等于给一个活着的 daemon 抽掉二进制（升级到新版后旧目录被清）。
        assert!(
            cmd.contains(
                "RUNNING=$(sed -n 's/.*\"version\"[[:space:]]*:[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p' \"$HOME/.yi-agent/remote-app-server.meta.json\" 2>/dev/null | head -n 1)"
            ),
            "{cmd}"
        );
        assert!(
            cmd.contains("[ -n \"$RUNNING\" ] && [ \"$d\" = \"$RUNNING\" ] && continue"),
            "{cmd}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_prune_old_versions_protects_the_running_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let yi_agent_root = home.join(".yi-agent");
        let bin_root = yi_agent_root.join("bin");
        // 新→旧：0.1.31（目标）> 0.1.30（最新旧版）> 0.1.29（正在运行）> 0.1.28（更老）
        for (version, mtime) in [
            ("0.1.28", 1_000_000u64),
            ("0.1.29", 2_000_000),
            ("0.1.30", 3_000_000),
            ("0.1.31", 4_000_000),
        ] {
            let version_dir = bin_root.join(version);
            std::fs::create_dir_all(&version_dir).unwrap();
            let binary = version_dir.join("yi-agent");
            std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(mtime);
            std::fs::File::open(&version_dir)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        // 常驻 app-server 自报正在运行的版本：0.1.29 的目录不能删。
        std::fs::create_dir_all(&yi_agent_root).unwrap();
        std::fs::write(
            yi_agent_root.join("remote-app-server.meta.json"),
            r#"{"pid":4242,"version":"0.1.29","socket_path":"/home/u/.yi-agent/remote-app-server.sock","started_at":1767225600}"#,
        )
        .unwrap();

        let script = format!(
            "HOME={}; {}",
            sh_quote(&home.to_string_lossy()),
            remote_prune_old_versions_cmd("0.1.31")
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "prune script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            bin_root.join("0.1.31").exists(),
            "keep_version must survive"
        );
        assert!(
            bin_root.join("0.1.30").exists(),
            "newest old version must survive"
        );
        assert!(
            bin_root.join("0.1.29").exists(),
            "the version a persistent app-server is running from must survive"
        );
        assert!(
            !bin_root.join("0.1.28").exists(),
            "anything older than the newest old version must be pruned"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_prune_old_versions_keeps_current_and_newest_old() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let bin_root = home.join(".yi-agent").join("bin");
        for (version, mtime) in [
            ("0.1.17", 1_000_000u64),
            ("0.1.18", 3_000_000),
            ("0.1.19", 2_000_000),
        ] {
            let version_dir = bin_root.join(version);
            std::fs::create_dir_all(&version_dir).unwrap();
            let binary = version_dir.join("yi-agent");
            std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(mtime);
            std::fs::File::open(&version_dir)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        // Non-version directory must survive.
        std::fs::create_dir_all(bin_root.join("notes")).unwrap();

        let script = format!(
            "HOME={}; {}",
            sh_quote(&home.to_string_lossy()),
            remote_prune_old_versions_cmd("0.1.19")
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "prune script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            bin_root.join("0.1.19").exists(),
            "keep_version must survive"
        );
        assert!(
            bin_root.join("0.1.18").exists(),
            "newest old version must survive"
        );
        assert!(!bin_root.join("0.1.17").exists(), "oldest must be pruned");
        assert!(
            bin_root.join("notes").exists(),
            "non-version dirs must survive"
        );
    }

    // ---- 本地 /bin/sh 环回断点续传测试 ----

    #[cfg(unix)]
    struct LocalShell;

    #[cfg(unix)]
    impl Shell for LocalShell {
        fn run(&self, command: &str) -> Result<String, String> {
            let output = Command::new("/bin/sh")
                .args(["-c", command])
                .output()
                .map_err(|error| format!("failed to start /bin/sh: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "/bin/sh -c failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }

        fn spawn_with_stdin(&self, command: &str) -> Result<Child, String> {
            Command::new("/bin/sh")
                .args(["-c", command])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("failed to start /bin/sh: {error}"))
        }
    }

    fn deterministic_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|index| (index % 251) as u8).collect()
    }

    #[cfg(unix)]
    #[test]
    fn resumable_stream_resumes_from_existing_offset_on_local_shell() {
        let dir = tempfile::TempDir::new().unwrap();
        let remote_dir = dir.path().join("remote");
        std::fs::create_dir_all(&remote_dir).unwrap();
        let local = dir.path().join("payload.bin");
        let source = deterministic_bytes(200_000);
        std::fs::write(&local, &source).unwrap();

        let sha = sha256_file_hex(&local).unwrap();
        let part_name = upload_part_name(&sha);
        let part_path = remote_dir.join(&part_name);
        let initial_len = source.len() * 40 / 100;
        std::fs::write(&part_path, &source[..initial_len]).unwrap();

        let events: std::sync::Mutex<Vec<TransferProgress>> = std::sync::Mutex::new(Vec::new());
        let record = |progress: TransferProgress| events.lock().unwrap().push(progress);
        let dir_word = sh_quote(&remote_dir.to_string_lossy());

        upload_part_resumable(
            &LocalShell,
            &local,
            &dir_word,
            &part_name,
            "raw",
            &[Duration::ZERO, Duration::ZERO, Duration::ZERO],
            Duration::from_secs(5),
            Some(&record),
        )
        .unwrap();

        let events = events.into_inner().unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.resumed && event.transferred_bytes >= initial_len as u64),
            "callback must report a resumed event at/after the existing offset: {events:?}"
        );
        assert_eq!(
            events.last().unwrap().transferred_bytes,
            source.len() as u64,
            "{events:?}"
        );
        assert_eq!(events.last().unwrap().mode, "raw");
        let final_bytes = std::fs::read(&part_path).unwrap();
        assert!(
            final_bytes == source,
            "final .part must equal the source exactly (got {} bytes, want {})",
            final_bytes.len(),
            source.len()
        );
    }

    #[cfg(unix)]
    struct TruncatingShell {
        inner: LocalShell,
        calls: std::sync::atomic::AtomicUsize,
        part_path: PathBuf,
    }

    #[cfg(unix)]
    impl Shell for TruncatingShell {
        fn run(&self, command: &str) -> Result<String, String> {
            self.inner.run(command)
        }

        fn spawn_with_stdin(&self, command: &str) -> Result<Child, String> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call == 0 {
                // 模拟首轮中途截断：保留已有 `.part` 前缀，只把下一段 40000 字节
                // 追加进去后非零退出（`dd of=` 会截断已有前缀，语义不符）。
                let script = format!(
                    "head -c 40000 2>/dev/null >> {}; exit 1",
                    sh_quote(&self.part_path.to_string_lossy())
                );
                Command::new("/bin/sh")
                    .args(["-c", &script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|error| format!("failed to start /bin/sh: {error}"))
            } else {
                // 第二轮走真实命令，从当前 offset 续传。
                let _ = &command;
                self.inner.spawn_with_stdin(command)
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn resumable_stream_retries_after_a_truncated_first_round() {
        let dir = tempfile::TempDir::new().unwrap();
        let remote_dir = dir.path().join("remote");
        std::fs::create_dir_all(&remote_dir).unwrap();
        let local = dir.path().join("payload.bin");
        let source = deterministic_bytes(180_000);
        std::fs::write(&local, &source).unwrap();

        let sha = sha256_file_hex(&local).unwrap();
        let part_name = upload_part_name(&sha);
        let part_path = remote_dir.join(&part_name);
        let initial_len = source.len() * 40 / 100;
        std::fs::write(&part_path, &source[..initial_len]).unwrap();

        let shell = TruncatingShell {
            inner: LocalShell,
            calls: std::sync::atomic::AtomicUsize::new(0),
            part_path: part_path.clone(),
        };
        let events: std::sync::Mutex<Vec<TransferProgress>> = std::sync::Mutex::new(Vec::new());
        let record = |progress: TransferProgress| events.lock().unwrap().push(progress);
        let dir_word = sh_quote(&remote_dir.to_string_lossy());

        upload_part_resumable(
            &shell,
            &local,
            &dir_word,
            &part_name,
            "raw",
            &[Duration::ZERO, Duration::ZERO, Duration::ZERO],
            Duration::from_secs(5),
            Some(&record),
        )
        .unwrap();

        assert_eq!(
            shell.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the first round must fail and the second must resume"
        );
        let final_bytes = std::fs::read(&part_path).unwrap();
        assert!(
            final_bytes == source,
            "after a truncated round the retry must complete byte-for-byte (got {} bytes, want {})",
            final_bytes.len(),
            source.len()
        );
        assert_eq!(sha256_file_hex(&part_path).unwrap(), sha);
    }
}
