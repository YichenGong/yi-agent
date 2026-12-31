# 远程 SSH 安装加速、弱网断点续传与进度条 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在远端弱网/纯内网假设下，通过合并探测、Unix SSH `ControlMaster` 连接复用、Release 瘦身、高压缩/条件增量传输、纯 SSH 断点续传，以及桌面端设置页与侧边栏实时进度条，显著缩短远程 SSH 安装耗时并消除无反馈等待体验。

**Architecture:** 后端在 `desktop/src-tauri/src/remote/` 保持纯函数选路与 IO 边界分离：`probe.rs` 一次 SSH 返回平台/版本/远端工具/旧版本基线；`install.rs` 管理 Unix `ControlMaster` 套接字与客户端探测缓存；`fetch.rs` 复用 `reqwest::Client` 并实现 HTTP Range 断点续传下载；新增 `transfer.rs` 负责智能选路（`delta-zstd` / `rsync` / `zstd` / `xz` / `gzip` / `raw`）、纯 SSH 断点续传与同分区原子落位；`bridge.rs` 扩展可选 `InstallProgress` 并按 150ms / 1% 节流推送。前端通过 `useRemoteEnvironments.ts` + `unifiedWorkspace.ts` 透传 `progress`，由共用组件 `InstallProgressBar.tsx` 在 `RemoteSettings.tsx` 与 `ThreadSidebar.tsx` 渲染。

**Tech Stack:** Rust (Tauri 2, `reqwest::blocking`, `sha2`, `serde`), TypeScript / React / Tailwind CSS, Vitest, Cargo / Nextest.

## Global Constraints

- **分支规范**：严禁在 `main` 上直接修改或提交；所有实现必须在独立 git worktree 分支完成并通过门禁后 `git merge --no-ff`。
- **零公网假设**：远端服务器可能处于纯内网，绝不让远端直连互联网下载二进制；不改动 GitHub Release 产物矩阵（保持 `yi-agent-<target>.tar.gz` + `.sha256`）。
- **跨平台契约**：`ControlMaster` 仅在 `cfg(unix)` 启用，Windows 自动退化为无 mux 参数且保留 `CREATE_NO_WINDOW` 与路径规范化。
- **安全与原子性**：保留 `BatchMode=yes`、`StrictHostKeyChecking=yes`、host/version 白名单校验与同分区 `mv -f` 原子落位。
- **向后兼容**：`StatusPayload.progress` 使用 `#[serde(skip_serializing_if = "Option::is_none")]`，不破坏既有无 `progress` 字段的契约与测试。
- **验证命令**：
  - Tauri Rust 单测：`cd desktop/src-tauri && cargo test --lib remote::` / `cargo test --lib bridge::`
  - 前端单测：`cd desktop && npx vitest run`
  - Workspace CI（合并前/后）：`cd yi-agent-rs && just ci`

---

### Task 1: Release Profile 体积优化（方案 B）

**Files:**
- Modify: `yi-agent-rs/Cargo.toml:145-166`

**Interfaces:**
- Consumes: 现有 workspace `yi-agent-rs/Cargo.toml`
- Produces: `[profile.release]`（`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`）

- [ ] **Step 1: 在 `yi-agent-rs/Cargo.toml` 末尾添加 `[profile.release]`**

在 `yi-agent-rs/Cargo.toml` 末尾追加：

```toml
# 远端 SSH 安装与 CLI 分发体积优化：thin LTO + 单 CGU + 剥离符号表，
# 在不显著拖慢发布编译的前提下缩小 release 二进制体积。
[profile.release]
lto = "thin"
codegen-units = 1
strip = "symbols"
```

- [ ] **Step 2: 验证 release profile 配置合法且可通过 cargo check**

Run: `cd yi-agent-rs && cargo check --release -p yi-agent-paths`
Expected: PASS（exit 0，无 profile 解析警告）

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/Cargo.toml
git commit -m "build(release): enable thin LTO and symbol stripping for smaller binaries"
```

---

### Task 2: 单次合并探测 `probe_command(version)` 与 `RemoteProbe` 解析

**Files:**
- Modify: `desktop/src-tauri/src/remote/probe.rs:1-84`

**Interfaces:**
- Consumes: `crate::remote::arch::normalize_target`, `crate::remote::argv::remote_binary_expr`
- Produces:
  - `pub enum Sha256Tool { Sha256Sum, Shasum }`
  - `pub struct RemoteTools { pub zstd: bool, pub xz: bool, pub rsync: bool, pub sha256: Option<Sha256Tool> }`
  - `pub struct RemoteProbe { pub target: &'static str, pub version_installed: bool, pub tools: RemoteTools, pub prev_version: Option<String> }`
  - `pub fn probe_command(version: &str) -> String`
  - `pub fn parse_probe(output: &str) -> Result<RemoteProbe, String>`

- [ ] **Step 1: 在 `desktop/src-tauri/src/remote/probe.rs` 中先写失败单测**

在 `mod tests` 中添加以下单测，覆盖 5 个标记解析、噪声过滤、工具探测与旧版本识别：

```rust
    #[test]
    fn parse_probe_extracts_arch_version_tools_and_prev_version() {
        let out = "\
Welcome to Ubuntu 24.04 LTS
YI_UNAME=Linux x86_64
YI_VERSION_OK=0
YI_TOOLS=zstd,rsync,sha256sum
YI_PREV_VER=0.1.29
";
        let probed = parse_probe(out).unwrap();
        assert_eq!(probed.target, "x86_64-unknown-linux-gnu");
        assert!(!probed.version_installed);
        assert!(probed.tools.zstd);
        assert!(!probed.tools.xz);
        assert!(probed.tools.rsync);
        assert_eq!(probed.tools.sha256, Some(Sha256Tool::Sha256Sum));
        assert_eq!(probed.prev_version.as_deref(), Some("0.1.29"));
    }

    #[test]
    fn parse_probe_handles_installed_version_and_empty_optional_fields() {
        let out = "YI_UNAME=Darwin arm64\nYI_VERSION_OK=1\nYI_TOOLS=shasum\nYI_PREV_VER=\n";
        let probed = parse_probe(out).unwrap();
        assert_eq!(probed.target, "aarch64-apple-darwin");
        assert!(probed.version_installed);
        assert_eq!(probed.tools.sha256, Some(Sha256Tool::Shasum));
        assert_eq!(probed.prev_version, None);
    }

    #[test]
    fn probe_command_is_single_line_and_checks_version_tools_and_prev() {
        let cmd = probe_command("0.1.30");
        assert!(!cmd.contains('\n'), "{cmd}");
        assert!(cmd.contains("YI_UNAME="), "{cmd}");
        assert!(cmd.contains("YI_VERSION_OK="), "{cmd}");
        assert!(cmd.contains("YI_TOOLS="), "{cmd}");
        assert!(cmd.contains("YI_PREV_VER="), "{cmd}");
        assert!(cmd.contains("0.1.30"), "{cmd}");
    }
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop/src-tauri && cargo test --lib remote::probe`
Expected: FAIL（`parse_probe` / `RemoteProbe` 未定义，`probe_command` 参数不匹配）

- [ ] **Step 3: 实现 `RemoteProbe`、`probe_command(version)` 与 `parse_probe`**

在 `desktop/src-tauri/src/remote/probe.rs` 中实现：

```rust
use crate::remote::arch::normalize_target;
use crate::remote::argv::remote_binary_expr;
use crate::remote::install::sh_quote;
use crate::remote::profile::version_is_safe;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sha256Tool {
    Sha256Sum,
    Shasum,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteTools {
    pub zstd: bool,
    pub xz: bool,
    pub rsync: bool,
    pub sha256: Option<Sha256Tool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbe {
    pub target: &'static str,
    pub version_installed: bool,
    pub tools: RemoteTools,
    pub prev_version: Option<String>,
}

/// 一次 SSH 往返同时探测远端平台、目标版本是否已安装、可用压缩/同步工具与最近旧版本。
pub fn probe_command(version: &str) -> String {
    let bin = remote_binary_expr(version);
    let quoted_ver = sh_quote(version);
    format!(
        "echo YI_UNAME=$(uname -sm); \
         if [ -x \"{bin}\" ] && \"{bin}\" --version 2>/dev/null | grep -Fq {quoted_ver}; then \
           echo YI_VERSION_OK=1; \
         else \
           echo YI_VERSION_OK=0; \
         fi; \
         T=''; \
         for c in zstd xz rsync sha256sum shasum; do \
           command -v \"$c\" >/dev/null 2>&1 && T=\"${{T:+$T,}}$c\"; \
         done; \
         echo \"YI_TOOLS=$T\"; \
         PREV=''; \
         if [ -d \"$HOME/.yi-agent/bin\" ]; then \
           for d in $(ls -1t \"$HOME/.yi-agent/bin\" 2>/dev/null); do \
             if [ \"$d\" != {quoted_ver} ] && [ -x \"$HOME/.yi-agent/bin/$d/yi-agent\" ]; then \
               PREV=\"$d\"; break; \
             fi; \
           done; \
         fi; \
         echo \"YI_PREV_VER=$PREV\""
    )
}

pub fn parse_probe(output: &str) -> Result<RemoteProbe, String> {
    let target = parse_arch(output)?;
    let version_installed = tagged(output, "YI_VERSION_OK=") == Some("1");
    let tools_raw = tagged(output, "YI_TOOLS=").unwrap_or("");
    let mut tools = RemoteTools::default();
    for item in tools_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match item {
            "zstd" => tools.zstd = true,
            "xz" => tools.xz = true,
            "rsync" => tools.rsync = true,
            "sha256sum" => tools.sha256 = Some(Sha256Tool::Sha256Sum),
            "shasum" if tools.sha256.is_none() => tools.sha256 = Some(Sha256Tool::Shasum),
            _ => {}
        }
    }
    let prev_version = tagged(output, "YI_PREV_VER=")
        .filter(|v| !v.is_empty() && version_is_safe(v))
        .map(str::to_string);
    Ok(RemoteProbe {
        target,
        version_installed,
        tools,
        prev_version,
    })
}
```

同时保留 `pub fn parse_arch(output: &str) -> Result<&'static str, String>`（供 `parse_probe` 与既有单测复用）。

- [ ] **Step 4: 运行单测确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib remote::probe`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/probe.rs
git commit -m "feat(remote): merge arch, version, tool, and baseline checks into one SSH probe"
```

---

### Task 3: Unix `ControlMaster` 连接复用与 SSH 客户端探测缓存

**Files:**
- Modify: `desktop/src-tauri/src/remote/install.rs:99-134, 276-300, 384-412`
- Modify: `desktop/src-tauri/src/remote/argv.rs:21-53`

**Interfaces:**
- Consumes: `sha2::Sha256`, `std::sync::OnceLock`
- Produces:
  - `pub fn mux_socket_path(home: &Path, host: &str, port: Option<u16>) -> Option<PathBuf>`（Unix 返回 `Some(path)`，Windows 返回 `None`）
  - `pub fn ssh_args_with_mux(host: &str, port: Option<u16>, mux: Option<&Path>, command: &str) -> Vec<String>`
  - `pub fn run_remote_with_mux(host: &str, port: Option<u16>, mux: Option<&Path>, command: &str) -> Result<String, String>`
  - `pub fn remote_argv_with_mux(server: &RemoteServer, version: &str, mux: Option<&Path>) -> Result<Vec<String>, ProfileError>`

- [ ] **Step 1: 在 `install.rs` 与 `argv.rs` 中先写失败单测**

在 `desktop/src-tauri/src/remote/install.rs` 的 `mod tests` 添加：

```rust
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
        assert!(fallback.to_string_lossy().len() < 95, "{}", fallback.display());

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
```

在 `desktop/src-tauri/src/remote/argv.rs` 的 `mod tests` 添加：

```rust
    #[test]
    fn remote_argv_with_mux_appends_control_master_options() {
        let argv = remote_argv_with_mux(&server(), "0.1.30", Some(Path::new("/tmp/m.sock"))).unwrap();
        assert!(argv.windows(2).any(|p| p[0] == "-o" && p[1] == "ControlMaster=auto"));
        assert!(argv.windows(2).any(|p| p[0] == "-o" && p[1] == "ControlPath=/tmp/m.sock"));
    }
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop/src-tauri && cargo test --lib remote::install remote::argv`
Expected: FAIL

- [ ] **Step 3: 实现 `mux_socket_path`、`ssh_args_with_mux`、`run_remote_with_mux`（含 mux 失败自动降级）、`remote_argv_with_mux` 与 `OnceLock` 客户端缓存**

关键要点：
- `mux_socket_path_for(windows: bool, home: &Path, host: &str, port: Option<u16>) -> Option<PathBuf>`：
  - `windows == true` 返回 `None`；
  - 用 `sha2::Sha256` 对 `format!("{host}:{}", port.unwrap_or(22))` 取前 16 位 hex，生成 `mux-<hex16>.sock`；
  - 优先 `<home>/ssh-mux/mux-<hex16>.sock`，若 UTF-8 长度 `>= 95` 则回退 `std::env::temp_dir().join(format!("yi-ssh-mux-{hex16}.sock"))`。
- `run_remote_with_mux` 在传入 `Some(sock)` 且首次执行失败且错误含 `ControlPath` / `ControlMaster` / `mux` 时，自动以 `mux = None` 重试一次。
- `ensure_ssh_client_available` 使用 `static AVAILABLE_CLIENTS: OnceLock<Mutex<HashSet<String>>>` 缓存已通过 `-V` 检查的程序名。
- `remote_argv` 委托 `remote_argv_with_mux(server, version, None)` 保持既有签名不变。

- [ ] **Step 4: 运行单测确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib remote::install remote::argv`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/install.rs desktop/src-tauri/src/remote/argv.rs
git commit -m "feat(remote): add Unix SSH ControlMaster multiplexing and client check caching"
```

---

### Task 4: 本机下载增强（Client 复用、镜像源覆盖、HTTP Range 断点续传、流式进度与缓存保留 2 版本）

**Files:**
- Modify: `desktop/src-tauri/src/remote/fetch.rs:1-125`
- Modify: `desktop/src-tauri/src/remote/cache.rs:19-45`

**Interfaces:**
- Consumes: `reqwest::blocking::Client`, `sha2::Sha256`
- Produces:
  - `pub fn resolve_release_base() -> String`
  - `pub struct DownloadProgress { pub transferred_bytes: u64, pub total_bytes: Option<u64>, pub resumed: bool }`
  - `pub fn download_verified_with_progress(fetcher: &dyn Fetcher, base: &str, target: &str, version: &str, dest: &Path, on_progress: Option<&dyn Fn(DownloadProgress)>) -> Result<PathBuf, String>`
  - `cache::prune_keeping_recent(home: &Path, keep_version: &str, keep_count: usize) -> std::io::Result<Vec<PathBuf>>`

- [ ] **Step 1: 在 `fetch.rs` 与 `cache.rs` 中先写失败单测**

在 `desktop/src-tauri/src/remote/fetch.rs` 添加单测：
- `resolve_release_base_trims_trailing_slash`（验证纯函数 `resolve_release_base_from(Some("https://mirror.test/rel/")) == "https://mirror.test/rel"`，空串回落 `RELEASE_BASE`）；
- `download_verified_with_progress_reports_bytes_and_writes_verified_file`（验证进度回调收到递增字节且最终校验落盘）；
- `download_verified_resumes_from_existing_part_file`（通过 FakeFetcher 的 `download_to_file` 模拟 `.part` 已存在前半段，续传后半段后 sha256 校验通过并原子 rename）。

在 `desktop/src-tauri/src/remote/cache.rs` 添加单测：
- `prune_keeping_recent_keeps_current_and_one_previous_version`（3 个版本目录时保留当前 + 最近修改的 1 个旧版本，删除最老的 1 个）。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop/src-tauri && cargo test --lib remote::fetch remote::cache`
Expected: FAIL

- [ ] **Step 3: 实现 `HttpFetcher`（持有可复用 `Client` + Range 断点续传 + 重试 3 次）与 `cache::prune_keeping_recent`**

关键实现：
- `HttpFetcher` 改为内部持有 `client: reqwest::blocking::Client`（提供 `HttpFetcher::new() -> Result<Self, String>`，并保留 `Default` 方便既有调用）；
- `Fetcher` trait 新增默认方法 `download_to_file(&self, url: &str, part: &Path, on_progress: Option<&dyn Fn(DownloadProgress)>) -> Result<(), String>`：默认实现回退 `self.get(url)`（兼容所有既有 `FakeFetcher`），`HttpFetcher` 覆写为真正的流式读取 + `Range: bytes=<offset>-` 断点续传（处理 `206` 追加、`200` 覆写、`416` 清空重试、最多 3 次退避重试）；
- `download_verified_with_progress` 将 `.part` 写到 `dest.with_extension("part")`，下载完毕流式计算 sha256 校验后原子 `rename` 到 `dest`；校验失败删除 `.part`；
- `cache::prune_keeping_recent(home, keep_version, 2)` 按目录 mtime 降序保留 `keep_version` 与最多 `keep_count - 1` 个最近旧版本。

- [ ] **Step 4: 运行单测确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib remote::fetch remote::cache`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/fetch.rs desktop/src-tauri/src/remote/cache.rs
git commit -m "feat(remote): add resumable HTTP download with progress and keep baseline cache"
```

---

### Task 5: 智能传输选路、纯 SSH 断点续传与同分区原子落位（`remote/transfer.rs`）

**Files:**
- Create: `desktop/src-tauri/src/remote/transfer.rs`
- Modify: `desktop/src-tauri/src/remote/mod.rs:1-16`
- Modify: `desktop/src-tauri/src/remote/install.rs:302-383`

**Interfaces:**
- Consumes: `RemoteProbe`, `RemoteTools`, `Sha256Tool`, `ssh_args_with_mux`, `run_remote_with_mux`, `sh_quote`, `remote_binary_expr`
- Produces:
  - `pub struct TransferProgress { pub transferred_bytes: u64, pub total_bytes: Option<u64>, pub bytes_per_sec: Option<u64>, pub resumed: bool, pub mode: &'static str }`
  - `pub enum TransferMode { DeltaZstd, Rsync, Zstd, Xz, Gzip, Raw }`
  - `pub struct LocalCapabilities { pub zstd: bool, pub xz: bool, pub rsync: bool }`
  - `pub fn choose_transfer_mode(is_from_file: bool, has_local_baseline: bool, remote_has_baseline: bool, remote_tools: &RemoteTools, local_caps: &LocalCapabilities) -> TransferMode`
  - `pub fn upload_resumable_and_install(...) -> Result<(), String>`
  - `pub fn remote_prune_old_versions_cmd(keep_version: &str) -> String`

- [ ] **Step 1: 创建 `desktop/src-tauri/src/remote/transfer.rs` 并先写核心单测（含纯函数选路 + 本地 `/bin/sh` 断点续传环回测试）**

单测必须覆盖：
1. `choose_transfer_mode_prefers_delta_zstd_then_rsync_then_zstd_xz_gzip`：验证所有 6 种模式优先级与回退条件；
2. `part_filename_includes_sha16_prefix`：验证不同内容不会复用到同一个 `.upload.<sha16>.part`；
3. `resumable_stream_resumes_from_existing_offset_on_local_shell`（`#[cfg(unix)]`）：用本地 `/bin/sh` 作为传输命令，先在临时目标目录写入前 40% 的 `.part` 文件，再运行断点续传上传函数，断言：
   - 回调收到 `resumed == true`；
   - 最终 `.part` 文件字节与原始文件逐字节相等；
   - 模拟首轮中途截断后第 2 轮自动从断点补齐并成功。
4. `unpack_and_install_command_stages_in_same_dir_and_prunes_old_versions`：断言生成的远端命令在 `$HOME/.yi-agent/bin/<version>/` 同目录建 `.stage-*`、校验 sha256、`chmod +x`、`mv -f` 原子落位并清理超过 2 个的旧版本目录。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop/src-tauri && cargo test --lib remote::transfer`
Expected: FAIL

- [ ] **Step 3: 实现 `desktop/src-tauri/src/remote/transfer.rs` 并接入 `install.rs`**

核心实现要点：
1. **本地载荷准备**：
   - 缓存 `.tar.gz` 需要生成 `DeltaZstd` / `Zstd` / `Xz` / `Rsync` 时，先解压出本地二进制到 `<cache_dir>/yi-agent`（只解压一次，复用）；
   - `DeltaZstd`：`zstd -19 --patch-from=<prev_bin> <new_bin> -o <patch>`，若生成失败或补丁体积 >= 全量压缩包的 80%，自动降级到 `Zstd`；
   - `Zstd`：`zstd -19 -f <new_bin> -o <new_bin>.zst`；
   - `Xz`：`xz -6 -kc <new_bin> > <new_bin>.xz`。
2. **纯 SSH 断点续传（`upload_part_resumable`）**：
   - 最多 3 次尝试，退避 `2s / 5s / 10s`；
   - 每轮先查远端 `.upload.<sha16>.part` 大小 `offset`（`offset > total` 时删掉重置为 0）；
   - `offset < total` 时本地 `File::seek(SeekFrom::Start(offset))`，通过 `ssh`（带 `mux`）执行 `mkdir -p "$DIR" && cat >> "$PART"`，以 64 KiB buffer 流式写入 `stdin`；
   - 用独立写线程 + `recv_timeout(45s)` 检测停滞（45 秒无字节写入即 kill `ssh` 触发下一轮续传）；
   - 计算滑动窗口速率 `bytes_per_sec` 并上报 `TransferProgress`。
3. **Rsync 路线（`TransferMode::Rsync`，仅 Unix）**：
   - 若远端有 `prev_version`，先在复用 SSH 中 `mkdir -p "$STAGE" && cp -f "$PREV" "$STAGE/yi-agent"`；
   - 执行 `rsync -az --partial --inplace --info=progress2 -e "ssh <mux_opts>" <local_bin> <host>:<stage>/yi-agent`，解析 stdout 进度百分比与速率上报；若 `rsync` 退出失败则自动回退到纯 SSH 断点续传。
4. **远端单步校验 + 解压/还原 + 原子落位 + 清理**：
   - 校验 `.upload.<sha16>.part` 的 sha256（若 `remote_tools.sha256.is_some()`）；若 `DeltaZstd` 还原后校验或退出失败，自动降级为全量 `Zstd`/`Gzip` 重传一次；
   - 同目录 `mv -f "$STAGE/yi-agent" "$BIN"`，删除 `.upload.*.part` 和 `.stage-*`，保留最近 2 个版本目录。
5. **在 `install.rs` 中将 `install_for_server` 接入 `transfer::upload_resumable_and_install`**，支持接收 `mux: Option<&Path>`、`probe: &RemoteProbe`、`local_sidecar: Option<&Path>` 以及结构化进度回调 `InstallEvent`。

- [ ] **Step 4: 运行单测确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib remote::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/mod.rs desktop/src-tauri/src/remote/transfer.rs desktop/src-tauri/src/remote/install.rs
git commit -m "feat(remote): add smart transfer routing, resumable SSH upload, and atomic remote staging"
```

---

### Task 6: 后端状态契约扩展（`InstallProgress` + 节流 + 探测/下载并行 + 同架构本地复用）

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:52-125, 1368-1555, 1570-1615, 2267-2295`

**Interfaces:**
- Consumes: `remote::probe::{probe_command, parse_probe}`, `remote::install::{mux_socket_path, install_for_server}`, `remote::argv::remote_argv_with_mux`
- Produces:
  - `pub struct InstallProgress { pub transferred_bytes: u64, pub total_bytes: Option<u64>, pub bytes_per_sec: Option<u64>, pub resumed: Option<bool>, pub mode: Option<String> }`
  - `SlotState::Installing { stage: String, progress: Option<InstallProgress> }`
  - `StatusPayload` 与 `remote_status` 中的可选 `progress` 字段（camelCase）
  - `ProgressThrottle`（150ms 或 >= 1% 节流）

- [ ] **Step 1: 在 `bridge.rs` 中先写失败单测**

在 `desktop/src-tauri/src/bridge.rs` 的 `mod tests` 添加：
- `status_payload_omits_progress_when_none_and_serializes_camel_case_when_some`：断言 `progress: None` 时 JSON 不含 `"progress"` 键；`Some(...)` 时序列化为 `transferredBytes`/`totalBytes`/`bytesPerSec`/`resumed`/`mode`；
- `progress_throttle_coalesces_high_frequency_updates_and_flushes_completion`：断言 10ms 连续回调被合并，>= 150ms 或 >= 1% 或 `transferred == total` 时放行。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop/src-tauri && cargo test --lib bridge::tests::status_payload`
Expected: FAIL

- [ ] **Step 3: 改造 `bridge.rs`**

1. 扩展 `SlotState::Installing { stage: String, progress: Option<InstallProgress> }` 与 `StatusPayload`、`remote_status` 序列化；
2. 实现 `ProgressThrottle` 并在 `connect_remote` 的进度回调中使用；
3. 重构 `ensure_installed`：
   - 计算 `mux = mux_socket_path(&home, &server.host, server.port)`；
   - 若 `from.is_none()` 且 `server.remote_arch.is_some()`，用 `std::thread::scope` 并行运行「远端单次 `probe_command(version)`」与「本机准备缓存（或复用本机同架构 sidecar）」；
   - 解析 `RemoteProbe`：若 `from.is_none() && probe.version_installed`，直接短路返回 `Ok(Some(probe.target.to_string()))`；
   - 否则调用 `install_for_server`（复用 `mux`、带 `probe` 与节流进度回调）；
4. `spawn_remote_once` 也使用 `remote_argv_with_mux(server, &version, mux.as_deref())`，与安装阶段共享同一条 ControlMaster 连接。
5. 清理已废弃的 `remote_reports_version` 函数。

- [ ] **Step 4: 运行 `bridge` 全部单测确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib bridge::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "feat(bridge): emit throttled install progress, parallelize probe/download, and reuse SSH mux"
```

---

### Task 7: 前端进度条组件、格式化工具与状态透传

**Files:**
- Create: `desktop/src/lib/formatTransfer.ts`
- Create: `desktop/src/lib/formatTransfer.test.ts`
- Create: `desktop/src/components/InstallProgressBar.tsx`
- Create: `desktop/src/components/InstallProgressBar.test.tsx`
- Modify: `desktop/src/hooks/useRemoteEnvironments.ts:30-98`
- Modify: `desktop/src/lib/unifiedWorkspace.ts:28-43, 115-140`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts:199-210`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts:199-210`

**Interfaces:**
- Consumes: `app-server://status/<slot>` 与 `remote_status` 的 `progress` 字段
- Produces:
  - `export interface RemoteInstallProgress { transferredBytes: number; totalBytes?: number; bytesPerSec?: number; resumed?: boolean; mode?: string }`
  - `export function formatBytes(bytes: number): string`
  - `export function formatSpeed(bytesPerSec: number): string`
  - `export function progressPercent(progress: RemoteInstallProgress | null | undefined): number | null`
  - `export function InstallProgressBar(props: { label: string; progress?: RemoteInstallProgress | null; compact?: boolean }): JSX.Element`

- [ ] **Step 1: 写 `formatTransfer.test.ts` 与 `InstallProgressBar.test.tsx` 失败单测**

- `formatTransfer.test.ts`：测试 `0 B`、`512 KB`、`6.4 MB`、`320 KB/s`、`1.5 MB/s`、`progressPercent` 边界（`totalBytes` 缺失返回 `null`，超 100% clamp 到 `100`）。
- `InstallProgressBar.test.tsx`：
  - 确定进度（42%、6.4 / 15.2 MB、320 KB/s、resumed、delta）渲染 `role="progressbar"` 且 `aria-valuenow="42"`，显示百分比、速率与微标；
  - 无 `totalBytes`（`probing` / `unpacking`）渲染不确定态进度条（无 `aria-valuenow`）；
  - `compact` 模式渲染紧凑布局。

- [ ] **Step 2: 运行前端单测确认失败**

Run: `cd desktop && npx vitest run src/lib/formatTransfer.test.ts src/components/InstallProgressBar.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `formatTransfer.ts`、`InstallProgressBar.tsx`、i18n 文案与 `useRemoteEnvironments.ts` / `unifiedWorkspace.ts` 透传**

- 在 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 新增：
  - `settings.remoteServer.badge.resumed`: `"已续传"` / `"Resumed"`
  - `settings.remoteServer.badge.delta`: `"增量"` / `"Delta"`
- 在 `useRemoteEnvironments.ts` 中将 `progress?: RemoteInstallProgress | null` 加入 `StatusEventPayload`、`StatusRow`、`statusRowOf`、`sameStatusRow`（按值比较 `transferredBytes` / `totalBytes` / `bytesPerSec` / `resumed` / `mode` 保住引用稳定）。
- 在 `unifiedWorkspace.ts` 的远端分支透传 `progress: statusRow?.progress ?? null`。

- [ ] **Step 4: 运行相关前端单测确认全绿**

Run: `cd desktop && npx vitest run src/lib/formatTransfer.test.ts src/components/InstallProgressBar.test.tsx src/hooks/useRemoteEnvironments.test.tsx src/lib/unifiedWorkspace.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/formatTransfer.ts desktop/src/lib/formatTransfer.test.ts \
  desktop/src/components/InstallProgressBar.tsx desktop/src/components/InstallProgressBar.test.tsx \
  desktop/src/hooks/useRemoteEnvironments.ts desktop/src/lib/unifiedWorkspace.ts \
  desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "feat(desktop): add InstallProgressBar component and pipe remote install progress"
```

---

### Task 8: 接入设置页与侧边栏进度条 + 视觉验收与全量门禁

**Files:**
- Modify: `desktop/src/RemoteSettings.tsx:50-65, 235-296, 450-560`
- Modify: `desktop/src/components/ThreadSidebar.tsx:2770-2785`
- Test: `desktop/src/RemoteSettings.test.tsx`, `desktop/src/components/ThreadSidebar.remote.test.tsx`

**Interfaces:**
- Consumes: `InstallProgressBar`, `RemoteInstallProgress`
- Produces: 设置页与侧边栏完整的安装进度条体验

- [ ] **Step 1: 在 `RemoteSettings.test.tsx` 与 `ThreadSidebar.remote.test.tsx` 中补充进度条断言**

- `RemoteSettings.test.tsx`：发送 `{ state: "installing", stage: "uploading", progress: { transferredBytes: 6400000, totalBytes: 15200000, bytesPerSec: 327680, resumed: true, mode: "zstd" } }`，断言界面出现 `role="progressbar"`、`aria-valuenow="42"`、`320 KB/s` 与 `已续传`（或英文 `Resumed`）。
- `ThreadSidebar.remote.test.tsx`：传入带 `progress` 的 `remoteWorkspace({ connectionState: "installing", stage: "uploading", progress: ... })`，断言 `data-remote-status-row="installing"` 内渲染紧凑进度条与百分比。

- [ ] **Step 2: 运行单测确认新用例失败**

Run: `cd desktop && npx vitest run src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx`
Expected: FAIL

- [ ] **Step 3: 改造 `RemoteSettings.tsx` 与 `ThreadSidebar.tsx`**

- `RemoteSettings.tsx`：`RemoteSlotState` 增加 `progress?: RemoteInstallProgress | null`；`refresh` 与 `app-server://status/<id>` 监听器解析 `progress`；当 `slot.status === "installing"` 时渲染 `<InstallProgressBar label={stageLabel(slot.stage)} progress={slot.progress} />`。
- `ThreadSidebar.tsx`：在 `viewState === "installing"` 分支替换为 `<InstallProgressBar compact label={...} progress={ws.progress} />`，保持窄侧边栏内不换行溢出。

- [ ] **Step 4: 运行桌面端全部单测**

Run: `cd desktop && npx vitest run`
Expected: PASS

- [ ] **Step 5: 使用 `ui-screenshot` 技能检查进度条渲染效果（亮/暗主题）**

按 `ui-screenshot` 规范截图查看 `RemoteSettings` 与侧边栏 `installing` 状态（验证宽度、对比度与文字截断），确认无异常。

- [ ] **Step 6: 跑 Rust + Workspace 门禁并提交**

Run:
```bash
cd desktop/src-tauri && cargo test --lib
cd ../../yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: 全部 PASS

```bash
git add desktop/src/RemoteSettings.tsx desktop/src/RemoteSettings.test.tsx \
  desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.remote.test.tsx
git commit -m "feat(desktop): show live remote SSH install progress bar in settings and sidebar"
```

---

### Task 9: 同步项目进度文档并完成合并前全量验收

**Files:**
- Modify: `docs/project-management/remote-ssh.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 更新 `docs/project-management/remote-ssh.md` 与 `docs/project-management/README.md`**

按 `CLAUDE.md` 规范记录本次远程 SSH 安装加速、断点续传、增量传输与进度条条目（附代码位置与验证命令，仅使用 `[x]`）。

- [ ] **Step 2: 合并前在 worktree 内跑完整 `just ci`**

Run: `cd yi-agent-rs && just ci`
Expected: 全绿

- [ ] **Step 3: Commit 并回 `main` 执行 `git merge --no-ff` 与合并后 `just ci`**

```bash
git add docs/project-management/remote-ssh.md docs/project-management/README.md
git commit -m "docs(project-management): record remote SSH install speedup and progress UX"
```
