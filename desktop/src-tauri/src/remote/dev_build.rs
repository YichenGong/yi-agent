//! dev 通道的本机二进制解析与自动交叉编译。
//!
//! 背景：`dev` 桌面端必须把**与自身同一 commit**的 `yi-agent` 装上远端，绝不
//! 回退去下载 GitHub Release。远端探测说「没装 / 版本不符」时，这里按固定优先级
//! 找本机现成的二进制：
//!
//! 1. 用户显式选的 `--from` 路径；
//! 2. 环境变量 `YI_AGENT_REMOTE_DEV_BIN`；
//! 3. 同架构的 sidecar（仅干净 commit 可用）；
//! 4. 本机 dev 缓存 `<home>/remote-dev/<dir_key>/<target>/yi-agent`（仅干净 commit 可用）；
//! 5. 本地交叉编译（`cargo zigbuild` / `cargo build`），编译过程实时回报进度。
//!
//! 第 5 步只允许**干净的已提交仓库**：脏工作区、commit 不一致、桌面端自身
//! 构建自脏工作区，一律在调用 cargo 之前就失败，并给出可操作的原因。

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 本机 dev 缓存根目录名（在 `instance_home` 下）。
const DEV_CACHE_DIR: &str = "remote-dev";
/// dev 缓存最多保留几个 `<dir_key>` 目录。
const KEEP_DEV_CACHE_DIRS: usize = 3;
/// 失败时随错误一起上报的 stderr 末尾行数。
const STDERR_TAIL_LINES: usize = 12;
/// 直接指定本机 dev 二进制的环境变量（优先级低于 `--from`，高于 sidecar 与缓存）。
pub const DEV_BIN_ENV: &str = "YI_AGENT_REMOTE_DEV_BIN";

#[cfg(windows)]
const PATH_SEP: char = ';';
#[cfg(not(windows))]
const PATH_SEP: char = ':';

/// dev 通道解析或编译本机二进制失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevBuildError {
    /// 当前桌面端自身就是从脏工作区构建的，不能用它去对齐远端。
    DesktopBuiltDirty,
    /// 桌面端没有编译期 git SHA（`nogit` 构建），无法对齐。
    MissingGitSha,
    /// 找不到本地仓库根（或 `<repo>/yi-agent-rs/Cargo.toml` 不存在）。
    RepoNotFound(PathBuf),
    /// 本地仓库 HEAD 与桌面端编译时的 commit 不一致。
    CommitMismatch { expected: String, actual: String },
    /// 本地仓库有未提交的已跟踪改动。
    DirtyWorkingTree(PathBuf),
    /// 交叉编译所需工具链缺失。
    ToolchainMissing { tool: String, hint: String },
    /// cargo 编译以非零状态退出。
    BuildFailed { target: String, stderr_tail: String },
    /// 其它 IO / 进程启动错误。
    Io(String),
}

impl std::fmt::Display for DevBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DevBuildError::DesktopBuiltDirty => write!(
                f,
                "current dev desktop app was built from uncommitted changes; \
                 commit your changes and rebuild the desktop app, or install a local binary manually"
            ),
            DevBuildError::MissingGitSha => write!(
                f,
                "dev desktop app carries no committed git sha; \
                 rebuild the app from a clean commit, or install a local binary manually"
            ),
            DevBuildError::RepoNotFound(path) if path.as_os_str().is_empty() => write!(
                f,
                "local repository root is unknown (`YI_AGENT_DEV_REPO_ROOT` is not set); \
                 rebuild the desktop app inside the repo, or install a local binary manually"
            ),
            DevBuildError::RepoNotFound(path) => write!(
                f,
                "local repository not found at {} (expected {}/yi-agent-rs/Cargo.toml)",
                path.display(),
                path.display()
            ),
            DevBuildError::CommitMismatch { expected, actual } => write!(
                f,
                "local repo is on {actual}, but the running dev app is {expected}; \
                 checkout {expected} or rebuild the desktop app"
            ),
            DevBuildError::DirtyWorkingTree(path) => write!(
                f,
                "local repo has uncommitted tracked changes; dev remote builds only allow \
                 clean commits (repo: {})",
                path.display()
            ),
            DevBuildError::ToolchainMissing { tool, hint } => {
                write!(f, "missing local build toolchain `{tool}`; {hint}")
            }
            DevBuildError::BuildFailed {
                target,
                stderr_tail,
            } => {
                if stderr_tail.is_empty() {
                    write!(f, "local dev build for {target} failed with no stderr output")
                } else {
                    write!(f, "local dev build for {target} failed:\n{stderr_tail}")
                }
            }
            DevBuildError::Io(message) => write!(f, "dev build io error: {message}"),
        }
    }
}

/// 一次 dev 二进制解析所需的通道信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevBuildSpec<'a> {
    /// 安全的远端目录段，如 `0.1.31-dev-797f59856`。
    pub dir_key: &'a str,
    /// 桌面端编译时的短 commit SHA；`nogit` 构建为空。
    pub git_sha: Option<&'a str>,
    /// 桌面端二进制自身是否构建自脏工作区。
    pub desktop_dirty: bool,
}

/// 编译过程中回报给上层的进度（映射成 `InstallProgress.detail`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevBuildProgress {
    /// `"zigbuild"` 或 `"cargo"`。
    pub mode: &'static str,
    /// 直接展示给用户的一行说明，如 `yi-agent-app-server (18, 12s)`。
    pub detail: String,
}

/// 本机 dev 缓存里的二进制路径。
pub fn dev_cache_path(home: &Path, dir_key: &str, target: &str) -> PathBuf {
    home.join(DEV_CACHE_DIR)
        .join(dir_key)
        .join(target)
        .join("yi-agent")
}

/// 保留 `keep_dir_key` 以及最多 `keep_count - 1` 个最近修改的旧 dev 目录。
///
/// 与 `cache::prune_keeping_recent` 同一套规则（只动首字符是数字的目录，
/// 新→旧按 mtime 排序，mtime 相同按路径名兜底），只是根目录换成 `remote-dev/`。
pub fn prune_dev_cache(
    home: &Path,
    keep_dir_key: &str,
    keep_count: usize,
) -> std::io::Result<Vec<PathBuf>> {
    let root = home.join(DEV_CACHE_DIR);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || name == keep_dir_key || !name.starts_with(|c: char| c.is_ascii_digit())
        {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        candidates.push((path, modified));
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let keep_others = keep_count.saturating_sub(1);
    let mut removed = Vec::new();
    for (path, _) in candidates.into_iter().skip(keep_others) {
        std::fs::remove_dir_all(&path)?;
        removed.push(path);
    }
    Ok(removed)
}

/// 给从 Finder / Dock 拉起的 App 补上 `PATH`。
///
/// launchd 只给 `/usr/bin:/bin:/usr/sbin:/sbin`，`cargo` / `zig` / `brew` 全都
/// 找不到。这里把标准安装位置前置（去重、跳过空段），再原样接上继承来的列表。
pub fn augmented_path(inherited: Option<&str>, user_home: Option<&Path>) -> String {
    let mut segments: Vec<String> = Vec::new();
    if let Some(home) = user_home {
        push_unique_path(&mut segments, home.join(".cargo").join("bin"));
        push_unique_path(&mut segments, home.join(".local").join("bin"));
    }
    push_unique_path(&mut segments, PathBuf::from("/opt/homebrew/bin"));
    push_unique_path(&mut segments, PathBuf::from("/usr/local/bin"));
    if let Some(inherited) = inherited {
        for segment in inherited.split(PATH_SEP) {
            let trimmed = segment.trim();
            if trimmed.is_empty() {
                continue;
            }
            push_unique_path(&mut segments, PathBuf::from(trimmed));
        }
    }
    segments.join(&PATH_SEP.to_string())
}

fn push_unique_path(segments: &mut Vec<String>, value: PathBuf) {
    let value = value.to_string_lossy().into_owned();
    if value.is_empty() || segments.iter().any(|existing| existing == &value) {
        return;
    }
    segments.push(value);
}

/// 在 `PATH` 里找可执行文件（Windows 上补 `.exe`）。
fn find_in_path(bin_name: &str, path_env: &str) -> Option<PathBuf> {
    let file_name = if cfg!(windows) && !bin_name.ends_with(".exe") {
        format!("{bin_name}.exe")
    } else {
        bin_name.to_string()
    };
    path_env.split(PATH_SEP).find_map(|segment| {
        let segment = segment.trim();
        if segment.is_empty() {
            return None;
        }
        let candidate = Path::new(segment).join(&file_name);
        candidate.is_file().then_some(candidate)
    })
}

/// 把 cargo 的 stderr 归纳成「当前在编哪个 crate、编到第几个、过了几秒」。
#[derive(Debug, Default)]
pub struct CargoProgressParser {
    tail: VecDeque<String>,
    compiled_count: usize,
    current_crate: Option<String>,
    finishing: bool,
}

impl CargoProgressParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 吃一行 stderr；识别到 `Compiling <crate>` 时返回该 crate 名。
    /// 非空行一律进滚动末尾缓冲（供失败诊断用，最多 12 行）。
    pub fn feed_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.tail.len() == STDERR_TAIL_LINES {
            self.tail.pop_front();
        }
        self.tail.push_back(trimmed.to_string());
        if let Some(rest) = trimmed.strip_prefix("Compiling ") {
            if let Some(name) = rest.split_whitespace().next() {
                self.compiled_count += 1;
                self.current_crate = Some(name.to_string());
                return Some(name.to_string());
            }
        } else if trimmed.starts_with("Finished ") {
            self.finishing = true;
        }
        None
    }

    /// 当前可展示的一行进度。
    pub fn current_detail(&self, elapsed_secs: u64) -> String {
        if self.finishing {
            format!(
                "finishing ({} crates, {elapsed_secs}s)",
                self.compiled_count
            )
        } else if let Some(crate_name) = &self.current_crate {
            format!("{crate_name} ({}, {elapsed_secs}s)", self.compiled_count)
        } else {
            format!("preparing ({elapsed_secs}s)")
        }
    }

    /// 最后至多 12 行 stderr。
    pub fn stderr_tail(&self) -> String {
        self.tail
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// 给远端的 dev 二进制：按优先级解析，必要时本地交叉编译，并把产物写进本机
/// dev 缓存。**从不发起任何网络下载。**
pub fn resolve_dev_binary(
    home: &Path,
    spec: &DevBuildSpec<'_>,
    target: &str,
    from: Option<&Path>,
    sidecar: Option<&Path>,
    on_stage: &dyn Fn(&'static str),
    on_progress: &dyn Fn(DevBuildProgress),
) -> Result<PathBuf, DevBuildError> {
    let env_override = std::env::var_os(DEV_BIN_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    resolve_dev_binary_with(
        home,
        spec,
        target,
        from,
        env_override.as_deref(),
        sidecar,
        |spec, target| build_and_cache(home, spec, target, on_stage, on_progress),
    )
}

/// 可注入的解析主流程：`build` 是最后一步「没有现成二进制时怎么产出」。
///
/// 优先级：`from` > `env_override` > 干净同架构 `sidecar` > 干净 dev 缓存 >
/// `build`。桌面端自身脏（`desktop_dirty`）时既不复用 sidecar 也不复用缓存
/// ——产物同样不可信，直接交给 `build` 去报 `DesktopBuiltDirty`。
fn resolve_dev_binary_with<F>(
    home: &Path,
    spec: &DevBuildSpec<'_>,
    target: &str,
    from: Option<&Path>,
    env_override: Option<&Path>,
    sidecar: Option<&Path>,
    build: F,
) -> Result<PathBuf, DevBuildError>
where
    F: Fn(&DevBuildSpec<'_>, &str) -> Result<PathBuf, DevBuildError>,
{
    if let Some(path) = from {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = env_override.filter(|path| path.is_file()) {
        return Ok(path.to_path_buf());
    }
    if !spec.desktop_dirty {
        if let Some(path) = sidecar.filter(|path| path.is_file()) {
            return Ok(path.to_path_buf());
        }
        let cached = dev_cache_path(home, spec.dir_key, target);
        if cached.is_file() {
            return Ok(cached);
        }
    }
    build(spec, target)
}

/// 真正编译一次，并把产物原子写进本机 dev 缓存。
fn build_and_cache(
    home: &Path,
    spec: &DevBuildSpec<'_>,
    target: &str,
    on_stage: &dyn Fn(&'static str),
    on_progress: &dyn Fn(DevBuildProgress),
) -> Result<PathBuf, DevBuildError> {
    let path_env = augmented_path(
        std::env::var("PATH").ok().as_deref(),
        user_home().as_deref(),
    );
    let repo_root = preflight_check(spec, target, &path_env)?;

    // 同一 `(dir_key, target)` 的编译在进程内串行，避免两个远端连接各编一遍。
    let lock = dev_build_lock(spec.dir_key, target);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let cached = dev_cache_path(home, spec.dir_key, target);
    if cached.is_file() {
        return Ok(cached);
    }

    on_stage("building");
    let built = run_cargo_build(&repo_root, target, &path_env, on_progress)?;
    install_into_cache(&built, &cached).map_err(|error| {
        DevBuildError::Io(format!(
            "install {} -> {}: {error}",
            built.display(),
            cached.display()
        ))
    })?;
    let _ = prune_dev_cache(home, spec.dir_key, KEEP_DEV_CACHE_DIRS);
    Ok(cached)
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

type BuildLockMap = Mutex<HashMap<(String, String), Arc<Mutex<()>>>>;

/// 按 `(dir_key, target)` 分键的进程内编译锁。
fn dev_build_lock(dir_key: &str, target: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<BuildLockMap> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .entry((dir_key.to_string(), target.to_string()))
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn needs_zigbuild(target: &str) -> bool {
    target.contains("linux") && !cfg!(target_os = "linux")
}

/// 仓库根：运行期 `YI_AGENT_DEV_REPO_ROOT` 优先，退回编译期注入的值。
fn resolve_repo_root() -> Option<PathBuf> {
    if let Some(runtime) = std::env::var_os("YI_AGENT_DEV_REPO_ROOT") {
        let trimmed = runtime.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    option_env!("YI_AGENT_DEV_REPO_ROOT")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn git_output(repo_root: &Path, path_env: &str, args: &[&str]) -> Option<String> {
    let git = find_in_path("git", path_env).unwrap_or_else(|| PathBuf::from("git"));
    let out = Command::new(git)
        .args(args)
        .current_dir(repo_root)
        .env("PATH", path_env)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|text| text.trim().to_string())
}

/// 编译前的全部护栏。任何一条不过都不应该去拉起 cargo（慢且报错更难懂）。
/// 通过时返回已校验过的仓库根。
fn preflight_check(
    spec: &DevBuildSpec<'_>,
    target: &str,
    path_env: &str,
) -> Result<PathBuf, DevBuildError> {
    if spec.desktop_dirty {
        return Err(DevBuildError::DesktopBuiltDirty);
    }
    let Some(expected_sha) = spec.git_sha.map(str::trim).filter(|sha| !sha.is_empty()) else {
        return Err(DevBuildError::MissingGitSha);
    };
    let repo_root = match resolve_repo_root() {
        Some(root) if root.join("yi-agent-rs").join("Cargo.toml").is_file() => root,
        Some(root) => return Err(DevBuildError::RepoNotFound(root)),
        None => return Err(DevBuildError::RepoNotFound(PathBuf::new())),
    };

    let head =
        git_output(&repo_root, path_env, &["rev-parse", "--short", "HEAD"]).ok_or_else(|| {
            DevBuildError::Io(format!(
                "git rev-parse --short HEAD failed in {}",
                repo_root.display()
            ))
        })?;
    if head != expected_sha {
        return Err(DevBuildError::CommitMismatch {
            expected: expected_sha.to_string(),
            actual: head,
        });
    }
    let status = git_output(
        &repo_root,
        path_env,
        &["status", "--porcelain", "--untracked-files=no"],
    )
    .ok_or_else(|| DevBuildError::Io(format!("git status failed in {}", repo_root.display())))?;
    if !status.is_empty() {
        return Err(DevBuildError::DirtyWorkingTree(repo_root));
    }

    if find_in_path("cargo", path_env).is_none() {
        return Err(DevBuildError::ToolchainMissing {
            tool: "cargo".to_string(),
            hint: "install the Rust toolchain (https://rustup.rs) and make sure cargo is on PATH"
                .to_string(),
        });
    }
    let rustup_hint = format!("rustup target add {target}");
    if let Some(rustup) = find_in_path("rustup", path_env) {
        let installed = Command::new(rustup)
            .args(["target", "list", "--installed"])
            // 必须和真正的 cargo 构建跑在同一目录：`yi-agent-rs/rust-toolchain.toml`
            // 把工具链钉在 `stable`，而在别处查询会命中开发者的 default 工具链，
            // 于是装在 `stable` 里的 target 被误报缺失（提示又会装到错的工具链）。
            .current_dir(repo_root.join("yi-agent-rs"))
            .env("PATH", path_env)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
        let has_target = installed
            .map(|list| list.lines().any(|line| line.trim() == target))
            .unwrap_or(false);
        if !has_target {
            return Err(DevBuildError::ToolchainMissing {
                tool: format!("rustup target {target}"),
                hint: rustup_hint,
            });
        }
    }
    if needs_zigbuild(target) {
        let hint = format!(
            "brew install zig && cargo install cargo-zigbuild --locked && rustup target add {target}"
        );
        for tool in ["cargo-zigbuild", "zig"] {
            if find_in_path(tool, path_env).is_none() {
                return Err(DevBuildError::ToolchainMissing {
                    tool: tool.to_string(),
                    hint: hint.clone(),
                });
            }
        }
    }
    Ok(repo_root)
}

/// 编译产出的二进制位置（尊重 `CARGO_TARGET_DIR`）。
fn built_binary_path(repo_root: &Path, target: &str) -> PathBuf {
    let workdir = repo_root.join("yi-agent-rs");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| {
            if dir.is_absolute() {
                dir
            } else {
                workdir.join(dir)
            }
        })
        .unwrap_or_else(|| workdir.join("target"));
    target_dir.join(target).join("release").join("yi-agent")
}

/// 跑一次 cargo，边跑边把 `Compiling <crate>` 行与 1 秒心跳转成进度事件。
fn run_cargo_build(
    repo_root: &Path,
    target: &str,
    path_env: &str,
    on_progress: &dyn Fn(DevBuildProgress),
) -> Result<PathBuf, DevBuildError> {
    let workdir = repo_root.join("yi-agent-rs");
    let (subcommand, mode): (&str, &'static str) = if needs_zigbuild(target) {
        ("zigbuild", "zigbuild")
    } else {
        ("build", "cargo")
    };
    let cargo = find_in_path("cargo", path_env).unwrap_or_else(|| PathBuf::from("cargo"));
    let mut child = Command::new(cargo)
        .current_dir(&workdir)
        .args([
            subcommand,
            "--release",
            "--target",
            target,
            "-p",
            "yi-agent",
            "--bin",
            "yi-agent",
        ])
        .env("PATH", path_env)
        .env("CARGO_TERM_PROGRESS_WHEN", "never")
        // 子进程必须自己推 dev 版本：`crates/yi-agent/build.rs` 读到非 `release` 的
        // `YI_AGENT_BUILD_KIND` 会直接 panic，而 dev 桌面端（`scripts/rebuild.sh`）
        // 的环境里这个变量就是 `dev`。
        .env_remove("YI_AGENT_BUILD_KIND")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| DevBuildError::Io(format!("spawn cargo {subcommand}: {error}")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| DevBuildError::Io("cargo stderr pipe unavailable".to_string()))?;

    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        // 按字节读行再 `from_utf8_lossy`：`BufRead::lines()` 遇到第一行非法 UTF-8
        // 就停止（`Result::ok` 把 `Err` 变 `None`），会截断 stderr 尾巴并提前关掉
        // 管道。cargo 报错里混进非 UTF-8 字节（源码注释、路径）并不罕见。
        let mut reader = BufReader::new(stderr);
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            let raw = String::from_utf8_lossy(&buf);
            let line = raw.trim_end_matches(['\r', '\n']).to_string();
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut parser = CargoProgressParser::new();
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(line) => {
                parser.feed_line(&line);
                on_progress(DevBuildProgress {
                    mode,
                    detail: parser.current_detail(started.elapsed().as_secs()),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => on_progress(DevBuildProgress {
                mode,
                detail: parser.current_detail(started.elapsed().as_secs()),
            }),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = reader.join();
    let status = child
        .wait()
        .map_err(|error| DevBuildError::Io(format!("wait cargo {subcommand}: {error}")))?;
    if !status.success() {
        return Err(DevBuildError::BuildFailed {
            target: target.to_string(),
            stderr_tail: parser.stderr_tail(),
        });
    }
    Ok(built_binary_path(repo_root, target))
}

/// 原子写进 dev 缓存：先写临时文件（0755），再 rename 盖过去。
fn install_into_cache(src: &Path, dest: &Path) -> std::io::Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| std::io::Error::other("dev cache path has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".yi-agent.tmp-{}", uuid::Uuid::new_v4().simple()));
    std::fs::copy(src, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn never_build() -> impl Fn(&DevBuildSpec<'_>, &str) -> Result<PathBuf, DevBuildError> {
        |_, _| panic!("build must not be invoked when a local candidate exists")
    }

    #[test]
    fn priority_prefers_explicit_from_over_env_sidecar_cache_and_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let spec = DevBuildSpec {
            dir_key: "0.1.31-dev-797f59856",
            git_sha: Some("797f59856"),
            desktop_dirty: false,
        };
        let target = "x86_64-unknown-linux-gnu";
        let from = home.join("chosen").join("yi-agent");
        let env_bin = home.join("env").join("yi-agent");
        let sidecar = home.join("sidecar").join("yi-agent");
        let cached = dev_cache_path(home, spec.dir_key, target);
        for path in [&from, &env_bin, &sidecar, &cached] {
            write_file(path, b"bin");
        }

        let resolved = resolve_dev_binary_with(
            home,
            &spec,
            target,
            Some(&from),
            Some(&env_bin),
            Some(&sidecar),
            never_build(),
        )
        .unwrap();

        assert_eq!(resolved, from);
    }

    #[test]
    fn priority_uses_env_override_before_sidecar_and_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let spec = DevBuildSpec {
            dir_key: "0.1.31-dev-797f59856",
            git_sha: Some("797f59856"),
            desktop_dirty: false,
        };
        let target = "x86_64-unknown-linux-gnu";
        let env_bin = home.join("env").join("yi-agent");
        let sidecar = home.join("sidecar").join("yi-agent");
        let cached = dev_cache_path(home, spec.dir_key, target);
        for path in [&env_bin, &sidecar, &cached] {
            write_file(path, b"bin");
        }

        let resolved = resolve_dev_binary_with(
            home,
            &spec,
            target,
            None,
            Some(&env_bin),
            Some(&sidecar),
            never_build(),
        )
        .unwrap();
        assert_eq!(resolved, env_bin);

        // 环境变量指向不存在的文件时不该命中，继续落到 sidecar。
        let missing = home.join("env").join("missing");
        let resolved = resolve_dev_binary_with(
            home,
            &spec,
            target,
            None,
            Some(&missing),
            Some(&sidecar),
            never_build(),
        )
        .unwrap();
        assert_eq!(resolved, sidecar);
    }

    #[test]
    fn priority_uses_clean_sidecar_before_cache_but_skips_when_desktop_dirty() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let target = "aarch64-apple-darwin";
        let sidecar = home.join("sidecar").join("yi-agent");
        let cached = dev_cache_path(home, "0.1.31-dev-797f59856", target);
        for path in [&sidecar, &cached] {
            write_file(path, b"bin");
        }
        let clean = DevBuildSpec {
            dir_key: "0.1.31-dev-797f59856",
            git_sha: Some("797f59856"),
            desktop_dirty: false,
        };

        let resolved = resolve_dev_binary_with(
            home,
            &clean,
            target,
            None,
            None,
            Some(&sidecar),
            never_build(),
        )
        .unwrap();
        assert_eq!(resolved, sidecar);

        // 桌面端自身脏：sidecar 与缓存都不能信，必须走 build（由它报 DesktopBuiltDirty）。
        let dirty = DevBuildSpec {
            desktop_dirty: true,
            ..clean
        };
        let built = home.join("built").join("yi-agent");
        let build_marker = built.clone();
        let resolved = resolve_dev_binary_with(
            home,
            &dirty,
            target,
            None,
            None,
            Some(&sidecar),
            move |_, _| Ok(build_marker.clone()),
        )
        .unwrap();
        assert_eq!(resolved, built);
    }

    #[test]
    fn priority_uses_dev_cache_before_invoking_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let spec = DevBuildSpec {
            dir_key: "0.1.31-dev-797f59856",
            git_sha: Some("797f59856"),
            desktop_dirty: false,
        };
        let target = "x86_64-unknown-linux-gnu";
        let cached = dev_cache_path(home, spec.dir_key, target);
        write_file(&cached, b"bin");

        let resolved =
            resolve_dev_binary_with(home, &spec, target, None, None, None, never_build()).unwrap();
        assert_eq!(resolved, cached);
    }

    #[test]
    fn preflight_rejects_dirty_desktop_and_missing_sha() {
        let dirty = DevBuildSpec {
            dir_key: "0.1.31-dev-797f59856",
            git_sha: Some("797f59856"),
            desktop_dirty: true,
        };
        assert_eq!(
            preflight_check(&dirty, "x86_64-unknown-linux-gnu", ""),
            Err(DevBuildError::DesktopBuiltDirty)
        );

        let clean_without_sha = DevBuildSpec {
            git_sha: None,
            desktop_dirty: false,
            ..dirty
        };
        assert_eq!(
            preflight_check(&clean_without_sha, "x86_64-unknown-linux-gnu", ""),
            Err(DevBuildError::MissingGitSha)
        );

        let blank_sha = DevBuildSpec {
            git_sha: Some("   "),
            ..clean_without_sha
        };
        assert_eq!(
            preflight_check(&blank_sha, "x86_64-unknown-linux-gnu", ""),
            Err(DevBuildError::MissingGitSha)
        );
    }

    /// 只有这个测试会动 `YI_AGENT_DEV_REPO_ROOT`，用锁串起来避免相互干扰。
    static REPO_ROOT_ENV: Mutex<()> = Mutex::new(());

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn preflight_rejects_commit_mismatch_and_dirty_working_tree() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.email", "dev@example.com"]);
        git(repo, &["config", "user.name", "Dev"]);
        write_file(
            &repo.join("yi-agent-rs").join("Cargo.toml"),
            b"[workspace]\n",
        );
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "init"]);
        let head = git(repo, &["rev-parse", "--short", "HEAD"]);

        let _guard = REPO_ROOT_ENV.lock().unwrap();
        let previous = std::env::var_os("YI_AGENT_DEV_REPO_ROOT");
        std::env::set_var("YI_AGENT_DEV_REPO_ROOT", repo);

        let path_env = augmented_path(
            std::env::var("PATH").ok().as_deref(),
            user_home().as_deref(),
        );
        let target = "x86_64-unknown-linux-gnu";

        let mismatched = DevBuildSpec {
            dir_key: "0.1.31-dev-deadbeef",
            git_sha: Some("deadbeef"),
            desktop_dirty: false,
        };
        assert_eq!(
            preflight_check(&mismatched, target, &path_env),
            Err(DevBuildError::CommitMismatch {
                expected: "deadbeef".to_string(),
                actual: head.clone(),
            })
        );

        // 同一 commit，但有未提交的已跟踪改动 → DirtyWorkingTree。
        std::fs::write(
            repo.join("yi-agent-rs").join("Cargo.toml"),
            b"[workspace]\n# dirty\n",
        )
        .unwrap();
        let matching = DevBuildSpec {
            git_sha: Some(head.as_str()),
            ..mismatched
        };
        assert_eq!(
            preflight_check(&matching, target, &path_env),
            Err(DevBuildError::DirtyWorkingTree(repo.to_path_buf()))
        );

        match previous {
            Some(value) => std::env::set_var("YI_AGENT_DEV_REPO_ROOT", value),
            None => std::env::remove_var("YI_AGENT_DEV_REPO_ROOT"),
        }
    }

    #[test]
    fn augmented_path_prepends_standard_dirs_without_duplicates() {
        let home = Path::new("/Users/dev");
        let out = augmented_path(
            Some("/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin::/usr/bin"),
            Some(home),
        );
        let parts: Vec<&str> = out.split(PATH_SEP).collect();
        assert_eq!(
            &parts[..4],
            &[
                "/Users/dev/.cargo/bin",
                "/Users/dev/.local/bin",
                "/opt/homebrew/bin",
                "/usr/local/bin",
            ]
        );
        assert_eq!(&parts[4..], &["/usr/bin", "/bin"]);
        assert!(parts.iter().all(|segment| !segment.is_empty()));

        assert_eq!(
            augmented_path(None, None),
            "/opt/homebrew/bin:/usr/local/bin"
        );
    }

    #[test]
    fn cargo_progress_parser_counts_crates_tracks_finishing_and_caps_tail_at_12_lines() {
        let mut parser = CargoProgressParser::new();
        assert_eq!(parser.current_detail(0), "preparing (0s)");
        assert_eq!(parser.feed_line("   "), None, "blank lines are ignored");

        for index in 0..14 {
            let parsed = parser.feed_line(&format!("   Compiling crate{index:02} v0.1.0"));
            assert_eq!(parsed.as_deref(), Some(format!("crate{index:02}").as_str()));
        }
        assert_eq!(parser.current_detail(5), "crate13 (14, 5s)");
        let tail = parser.stderr_tail();
        assert_eq!(tail.lines().count(), 12, "tail capped at 12 lines");
        assert!(tail.lines().next().unwrap().contains("crate02"));
        assert!(tail.lines().last().unwrap().contains("crate13"));

        for index in 0..12 {
            parser.feed_line(&format!("error[E{index:04}]: boom {index}"));
        }
        let tail = parser.stderr_tail();
        assert_eq!(tail.lines().count(), 12);
        assert!(tail.contains("error[E0000]: boom 0"));

        parser.feed_line("    Finished `release` profile [optimized] target(s) in 12.34s");
        assert_eq!(parser.current_detail(12), "finishing (14 crates, 12s)");
    }

    #[test]
    fn prune_dev_cache_keeps_three_most_recent_dirs() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let keys = [
            "0.1.27-dev-aaa",
            "0.1.28-dev-bbb",
            "0.1.29-dev-ccc",
            "0.1.30-dev-ddd",
        ];
        for key in keys {
            write_file(&dev_cache_path(home, key, "t"), b"x");
        }
        let notes = home.join(DEV_CACHE_DIR).join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let set_mtime = |key: &str, secs: u64| {
            let path = home.join(DEV_CACHE_DIR).join(key);
            let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        set_mtime("0.1.27-dev-aaa", 1_000_000);
        set_mtime("0.1.28-dev-bbb", 3_000_000);
        set_mtime("0.1.29-dev-ccc", 2_000_000);
        // 当前 key 反而是最老的：保留它必须按名字，而不是按时间。
        set_mtime("0.1.30-dev-ddd", 500_000);

        let removed = prune_dev_cache(home, "0.1.30-dev-ddd", 3).unwrap();

        assert_eq!(
            removed,
            vec![home.join(DEV_CACHE_DIR).join("0.1.27-dev-aaa")],
            "{removed:?}"
        );
        assert!(
            dev_cache_path(home, "0.1.30-dev-ddd", "t").exists(),
            "kept by name"
        );
        assert!(
            dev_cache_path(home, "0.1.28-dev-bbb", "t").exists(),
            "newest kept"
        );
        assert!(
            dev_cache_path(home, "0.1.29-dev-ccc", "t").exists(),
            "second newest kept"
        );
        assert!(!dev_cache_path(home, "0.1.27-dev-aaa", "t").exists());
        assert!(notes.exists(), "a non-version directory must survive");
    }

    #[test]
    fn install_into_cache_writes_atomically_with_exec_bit() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let src = home.join("release").join("yi-agent");
        write_file(&src, b"binary-bytes");
        let dest = dev_cache_path(home, "0.1.31-dev-797f59856", "x86_64-unknown-linux-gnu");

        install_into_cache(&src, &dest).unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"binary-bytes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "dev artifacts must be executable");
        }
        let leftovers: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".yi-agent.tmp-")
            })
            .collect();
        assert!(leftovers.is_empty(), "tmp file must be renamed away");
    }

    #[test]
    fn build_failures_surface_a_displayable_reason() {
        let err = DevBuildError::BuildFailed {
            target: "x86_64-unknown-linux-gnu".to_string(),
            stderr_tail: "error[E0425]: boom".to_string(),
        };
        let text = err.to_string();
        assert!(text.contains("x86_64-unknown-linux-gnu"), "{text}");
        assert!(text.contains("error[E0425]: boom"), "{text}");
        assert!(DevBuildError::DesktopBuiltDirty
            .to_string()
            .contains("uncommitted changes"));
    }
}
