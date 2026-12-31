# 远程 SSH 安装加速、弱网断点续传与进度条设计

- **日期**: 2026-12-31
- **状态**: 已评审通过
- **范围**: P0（连接复用与探测合并）+ P1（Release 瘦身、高压缩率传输、下载增强）+ P2（纯 SSH 断点续传、条件增量升级、旧版本清理、同架构本地复用）+ 桌面端安装进度条 UX

---

## 1. 背景与约束

### 1.1 核心痛点

在远端服务器网络较差（高延迟、低带宽、经过 ProxyJump 跳板机）且可能为**纯内网（无法访问互联网）**的场景下，现有远程 SSH 安装流程存在四个叠加瓶颈：

1. **串行 4~6 次独立 SSH 握手**：
   - `desktop/src-tauri/src/bridge.rs::ensure_installed` 先跑 `remote_reports_version`，再跑 `probe_command`（`uname -sm`），紧接着在升级路径里又重复跑了一次完全相同的 `remote_reports_version`；
   - 随后 `scp_to_remote`、`run_remote`（解压）与 `spawn_remote_once`（启动 `app-server`）各自建立全新的 TCP + SSH 连接，无连接复用；
   - 每次 `run_remote` / `scp_to_remote` 还同步 spawn 一次 `ssh -V` / `scp -V`。
2. **传输体积大、无增量与断点续传**：
   - 实测 `v0.1.30` 的 `yi-agent-x86_64-unknown-linux-gnu.tar.gz` 为 **21.9 MB**（解压后 **54.6 MB**）；
   - `yi-agent-rs/Cargo.toml` 未配置 `[profile.release]`；
   - 传输固定使用默认级别 gzip（对比实测：`zstd -19` 为 15.2 MB，减重 30.5%；`xz -6` 为 14.3 MB，减重 34.7%）；
   - 弱网中断或超过 `SCP_TIMEOUT`（180s）后必须从 0 字节重新传输；每次小版本升级都要全量重传 21.9 MB。
3. **远端 `/tmp` 额外 IO 与跨分区 `mv` 风险**：
   - 先 `scp` 到 `/tmp/yi-agent-xxx.tar.gz`，再解压到 `/tmp/yi-agent-stage-xxx`，最后 `mv -f` 到 `$HOME/.yi-agent/bin/<version>/yi-agent`。当 `/tmp`（常见 `tmpfs`）与 `$HOME`（磁盘 / NFS）不在同一文件系统时，`mv` 退化为 52 MB 跨分区拷贝并失去原子替换语义。
4. **下载链路与 UI 反馈缺失**：
   - `desktop/src-tauri/src/remote/fetch.rs` 每次 `get` 新建 `reqwest::blocking::Client`，串行下载 `.sha256` 与 `.tar.gz`，无断点续传、无镜像源覆盖、无下载进度；
   - UI 仅展示 `probing` / `downloading` / `uploading` / `unpacking` 四个静态阶段文案，弱网下长时间无数字变化，用户体感像卡死。

### 1.2 硬约束

- **远端可无公网**：绝不假设远端服务器能访问 GitHub 或任何公网地址，所有外网下载仍由本机完成。
- **不改 GitHub Release 产物矩阵**：本轮保持单一 `yi-agent-<target>.tar.gz`（及 `.sha256`）发布命名，零破坏性兼容既有版本与升级路径。
- **跨平台兼容**：macOS / Linux 启用 SSH `ControlMaster` 复用；Windows OpenSSH 客户端不支持 `ControlMaster`，自动退化为普通连接参数，并保留既有 `CREATE_NO_WINDOW` 与路径规范化契约。
- **安全与并发不退化**：保持 `BatchMode=yes`、`StrictHostKeyChecking=yes`、版本号与主机名白名单校验、进程内 `install_lock`，以及同分区 `mv -f` 原子落位（不直接覆写运行中二进制，避免 `Text file busy`）。

---

## 2. 总体架构与执行流

```
remote_connect(server_id, from_path)
  │
  ├─ [Unix] 准备 ControlMaster socket 路径（instance_home/ssh-mux/<sha256_16>.sock）
  │
  ├─ 阶段 1: 合并探测 (stage = "probing")
  │    ├─ 若 server.remote_arch 已知且 from_path 为空：
  │    │    与「本机准备 artifact」并行启动（本地 sidecar 复用或 HTTP Range 续传下载）
  │    └─ 单次 SSH 执行 probe_command(version)：
  │         返回 YI_UNAME / YI_VERSION_OK / YI_TOOLS / YI_PREV_BIN / YI_PREV_VER
  │         若 YI_VERSION_OK == 1 且 from_path 为空 → 直接短路进入 spawn_remote_once
  │
  ├─ 阶段 2: 本机准备目标载荷 (stage = "downloading"，若未命中缓存/本地复用)
  │    ├─ 同架构同版本 → 直接复用本机 sidecar 二进制（免下载）
  │    └─ 否则走 HttpFetcher（复用 Client + HTTP Range 断点续传 + 重试 + 实时进度 + sha256 校验）
  │
  ├─ 阶段 3: 智能选路与编码（不改远端最终产物，只优化传输载荷）
  │    ├─ 路线 A (delta): 远端有 zstd + YI_PREV_BIN 且本机缓存有对应旧版本二进制
  │    │                  → 本地用 zstd --patch-from 生成差分补丁
  │    ├─ 路线 B (rsync): 双端均有 rsync（复用 ControlMaster）
  │    │                  → rsync --partial --inplace --compress --info=progress2
  │    ├─ 路线 C (zstd/xz): 远端有 zstd 或 xz 且本机有对应工具
  │    │                  → 本地将二进制重压为 .zst 或 .xz（省 30%~35% 流量）
  │    └─ 路线 D (gzip / raw): 回退直接传缓存的 .tar.gz（或 FromFile 原始二进制）
  │
  ├─ 阶段 4: 纯 SSH 断点续传上传 (stage = "uploading"，实时进度条)
  │    ├─ 目标同分区暂存：$HOME/.yi-agent/bin/<ver>/.upload.<sha16>.part
  │    ├─ 查询远端 .part 当前字节数 offset（0 < offset < total 时跳过已传字节，resumed = true）
  │    ├─ 本地流式写入 ssh stdin (`cat >> "$PART"`)，每 150ms 或 >= 1% 推送进度与速率
  │    └─ 弱网断连自动重试（最多 3 次，退避 2s/5s/10s），每次重查远端 offset 续传
  │
  ├─ 阶段 5: 远端校验、解压、原子落位与清理 (stage = "unpacking")
  │    ├─ 校验 .part 的 sha256（远端有 sha256sum/shasum 时；不匹配则删除 .part 并返回明确错误）
  │    ├─ 解压/差分还原到同目录 .stage-<uuid>/yi-agent → chmod +x → mv -f 原子替换
  │    ├─ 清理 .upload.*.part 与 .stage-*
  │    └─ 清理远端 $HOME/.yi-agent/bin/ 旧版本目录（保留当前版本 + 最近 1 个旧版本）
  │
  └─ 阶段 6: 启动 app-server（复用同一 ControlMaster 连接）
```

---

## 3. 模块详细设计

### 3.1 合并探测（`desktop/src-tauri/src/remote/probe.rs`）

- 将 `probe_command()` 升级为 `probe_command(version: &str) -> String`（保留单行无换行约束，确保不被远端 shell 拆分）。
- 命令在单次 SSH 往返内按 `YI_` 前缀输出 5 个字段（解析仍按标记前缀扫描，忽略 motd/banner 噪声）：
  - `YI_UNAME=<uname -sm>`
  - `YI_VERSION_OK=1|0`：检查 `"[ -x \"$BIN\" ] && \"$BIN\" --version 2>/dev/null | grep -Fq '<version>'"`
  - `YI_TOOLS=<逗号分隔的可用命令>`：检测 `zstd`, `xz`, `rsync`, `sha256sum`, `shasum`
  - `YI_PREV_VER=<最近一个不同于 version 且存在可执行 yi-agent 的版本目录名>`（按修改时间倒序取第一条）
- 解析结果为强类型结构体 `RemoteProbe`：
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct RemoteProbe {
      pub target: &'static str,
      pub version_installed: bool,
      pub tools: RemoteTools,
      pub prev_version: Option<String>,
  }

  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct RemoteTools {
      pub zstd: bool,
      pub xz: bool,
      pub rsync: bool,
      pub sha256: Option<Sha256Tool>, // Sha256Sum | Shasum
  }
  ```
- 删除 `bridge.rs::remote_reports_version` 及其重复调用：所有版本检查统一走 `probe_command(version)` 一次完成。

### 3.2 SSH 连接复用与客户端探测缓存（`desktop/src-tauri/src/remote/install.rs`、`argv.rs`）

- **ControlMaster（仅 `cfg(unix)`）**：
  - 新增纯函数 `mux_socket_path(home: &Path, host: &str, port: Option<u16>) -> PathBuf`：
    - 目录固定为 `<home>/ssh-mux/`（启动时 `create_dir_all` 并 `0700`）；
    - 文件名为 `mux-<sha256(host:port)[..16]>.sock`，总路径严格短于 macOS/Linux 104 字节 `sun_path` 限制（若 `home` 路径过长导致总长 >= 95 字节，则回退到 `std::env::temp_dir().join("yi-ssh-mux-<sha16>.sock")`）。
  - `ssh_args_with_mux(host, port, mux: Option<&Path>, command)` 与 `remote_argv_with_mux(server, version, mux: Option<&Path>)` 在 `mux` 存在时注入：
    - `-o ControlMaster=auto`
    - `-o ControlPath=<path>`
    - `-o ControlPersist=60`
  - 当 `ControlMaster` 建连失败且 stderr 含控制套接字错误时，自动降级为 `mux = None` 重试一次，保证老旧环境或权限受限目录不阻断连接。
- **客户端存在性缓存**：
  - `ensure_ssh_client_available` 用 `OnceLock<Mutex<HashMap<String, bool>>>` 缓存已探测通过的程序名（仅缓存 `Ok(())`，失败不缓存以便用户安装 OpenSSH 后立刻生效）。

### 3.3 Release 产物瘦身（`yi-agent-rs/Cargo.toml`）

- 在 `yi-agent-rs/Cargo.toml` 末尾新增 `[profile.release]`：
  ```toml
  [profile.release]
  lto = "thin"
  codegen-units = 1
  strip = "symbols"
  ```
- 选用 `lto = "thin"`（而非 `lto = true`）兼顾链接耗时与体积缩减；不影响 `dev` / `test` profile 与既有构建磁盘治理注释。

### 3.4 本机下载增强与本地缓存保留（`desktop/src-tauri/src/remote/fetch.rs`、`cache.rs`）

- **环境变量覆盖源**：新增 `resolve_release_base() -> String`，优先读取非空 `YI_AGENT_RELEASE_BASE`（去掉末尾 `/`），未设置时回落 `RELEASE_BASE`。
- **复用 Client + HTTP Range 断点续传 + 流式校验**：
  - `HttpFetcher` 内部持有单个可复用的 `reqwest::blocking::Client`（`connect_timeout = 15s`，读取单次 chunk 超时通过 `timeout = 300s` 放宽以兼容慢速流，配合分片读取）。
  - 新增 `Fetcher::download_to_file(&self, url: &str, dest_part: &Path, on_progress: &dyn Fn(u64, Option<u64>)) -> Result<(), String>`：
    - 若 `dest_part` 已存在且非空，发 `Range: bytes=<existing>-` 请求；
    - 收到 `206 Partial Content` 时以追加模式写入并标记 `resumed = true`；收到 `200 OK` 时截断重写；收到 `416 Range Not Satisfiable` 时清空 `.part` 重试一次；
    - 流式读取（64 KiB buffer）边写盘边回调进度；传输中断最多自动重试 3 次（退避 1s / 3s / 6s）。
  - 下载完成后流式计算 `.part` 的 sha256，与 `.sha256` 一致后原子 `rename` 到最终缓存路径；校验失败删除 `.part` 并报错。
- **缓存保留策略（`cache.rs`）**：
  - `prune` 默认保留当前 `keep_version` 与最近 1 个旧版本目录（`keep_recent_count = 2`），为后续版本升级的 `zstd --patch-from` 差分保留本地基线。
- **同架构本地复用**：
  - 新增 `local_sidecar_candidate(target: &str, version: &str) -> Option<PathBuf>`：当 `target == current_host_target()` 且 `version == env!("CARGO_PKG_VERSION")` 时，查找本机已打包的 `yi-agent` sidecar 路径；命中后跳过 GitHub 下载，直接进入本地编码与上传流程。

### 3.5 弱网上传引擎：选路、重压、增量与纯 SSH 断点续传（`desktop/src-tauri/src/remote/transfer.rs`）

新建独立模块 `desktop/src-tauri/src/remote/transfer.rs`，把传输选路、载荷准备、断点续传循环与远端落位拆成纯逻辑 + 可测 IO 边界：

1. **选路函数 `choose_transfer_plan(...) -> TransferPlan`**（纯函数，全分支单测）：
   - `FromFile`：若远端有 `zstd`/`xz` 且本机有对应 CLI，可重压后传输，否则直接 `Raw` 断点续传。
   - `LocalDownload`（缓存为 `.tar.gz` 或本地 sidecar 二进制）：
     1. **`DeltaZstd`**：远端有 `zstd` && 本机有 `zstd` && 远端存在 `prev_version` && 本机缓存存在该 `prev_version` 二进制 → 本地执行 `zstd -19 --patch-from=<prev_bin> <new_bin> -o <patch>`（仅当补丁大小 < 全量压缩包 80% 时采用，否则降级全量）。
     2. **`Rsync`**：远端有 `rsync` && 本机有 `rsync`（仅 Unix，复用 ControlMaster）→ 直接把解压后的目标二进制通过 `rsync -az --partial --inplace --info=progress2` 同步到同目录 `.stage/yi-agent`（若远端存在 `prev_bin`，先在远端 `cp -f "$PREV" "$STAGE"` 再 rsync 实现块级增量）。
     3. **`Zstd`** / **`Xz`**：远端与本机均有 `zstd`（优先，解压极快）或 `xz` → 本地将二进制重压为 `.zst` 或 `.xz`（缓存在同版本目录下，重试不重复压缩）。
     4. **`Gzip`**：直接传原 `.tar.gz`，零额外依赖。

2. **纯 SSH 断点续传协议（覆盖 `DeltaZstd` / `Zstd` / `Xz` / `Gzip` / `Raw`）**：
   - 本地计算待传载荷文件的 `sha256`（取前 16 位作 `<tag>`）与总字节数 `total_bytes`。
   - 远端暂存路径固定为同分区：`$HOME/.yi-agent/bin/<version>/.upload.<tag>.part`。
   - 最多尝试 **3 轮**（退避 2s / 5s / 10s）：
     1. 查询远端 `.part` 大小：单条命令 `mkdir -p "$DIR" && wc -c < "$PART" 2>/dev/null || echo 0`（若 `offset > total_bytes`，说明脏文件，直接 `rm -f "$PART"` 重置 `offset = 0`）。
     2. 若 `offset == total_bytes`，跳过上传直接进入解压与校验。
     3. 否则本地打开文件 `seek(offset)`，拉起 `ssh ... 'mkdir -p "$DIR" && cat >> "$PART"'`（`stdin = piped`），按 64 KiB 块循环写入 `stdin`；
        - 写入过程带有**空闲停滞检测**（连续 45 秒无法写出任何字节则 kill 进程并触发重连续传，取代过去粗暴的 180 秒总时长硬上限——弱网慢但持续有流量时不再误杀！）；
        - 持续上报 `InstallProgress { transferred_bytes: offset + sent, total_bytes: Some(total_bytes), bytes_per_sec, resumed: Some(offset > 0), mode }`。
     4. 全部写完并关闭 `stdin`，等 `ssh` 退出 0 即上传完成。

3. **远端单步校验 + 解压/还原 + 原子落位 + 旧版本清理**：
   - 在复用连接内执行一条远端命令：
     - 若远端有 `sha256sum` / `shasum`，先校验 `.upload.<tag>.part` 的 sha256 与本地一致（不匹配则删除 `.part` 并返回明确错误）；
     - 根据 `TransferMode` 解压/还原到 `$HOME/.yi-agent/bin/<version>/.stage-<uuid>/yi-agent`：
       - `DeltaZstd`：`zstd -d -f --patch-from="$PREV" "$PART" -o "$STAGE/yi-agent"`
       - `Zstd`：`zstd -d -f "$PART" -o "$STAGE/yi-agent"`
       - `Xz`：`xz -dc "$PART" > "$STAGE/yi-agent"`
       - `Gzip`：`tar -xzf "$PART" -C "$STAGE"`
       - `Raw`：`mv -f "$PART" "$STAGE/yi-agent"`
     - `chmod +x "$STAGE/yi-agent" && mv -f "$STAGE/yi-agent" "$BIN"`（同分区原子替换）；
     - 清理 `.upload.*.part`、`.stage-*`；
     - 清理 `$HOME/.yi-agent/bin/` 下超过 2 个的旧版本目录（按 mtime 保留当前版本 + 最近 1 个旧版本，不删除正在使用的版本）。

### 3.6 进度契约与前端 UI

#### 后端事件契约（`desktop/src-tauri/src/bridge.rs`）

- 新增结构体（camelCase 序列化，缺失字段省略）：
  ```rust
  #[derive(Debug, Clone, Serialize, PartialEq, Eq)]
  #[serde(rename_all = "camelCase")]
  pub struct InstallProgress {
      pub transferred_bytes: u64,
      #[serde(skip_serializing_if = "Option::is_none")]
      pub total_bytes: Option<u64>,
      #[serde(skip_serializing_if = "Option::is_none")]
      pub bytes_per_sec: Option<u64>,
      #[serde(skip_serializing_if = "Option::is_none")]
      pub resumed: Option<bool>,
      #[serde(skip_serializing_if = "Option::is_none")]
      pub mode: Option<String>,
  }
  ```
- `SlotState::Installing { stage: String, progress: Option<InstallProgress> }`；
- `StatusPayload` 与 `remote_status` 快照条目新增 `#[serde(skip_serializing_if = "Option::is_none")] progress: Option<InstallProgress>`；
- 节流器 `ProgressThrottle`：在 `downloading` / `uploading` 阶段，满足「距上次发射 >= 150ms」或「百分比变化 >= 1%」或「已完成（`transferred == total`）」或「阶段切换」时才发射事件。

#### 前端进度条组件与透传

- 新增轻量共用组件 `desktop/src/components/InstallProgressBar.tsx` + 纯格式化工具 `desktop/src/lib/formatTransfer.ts`（`formatBytes`、`formatSpeed`、`progressPercent`）：
  - **确定态**（`totalBytes > 0`）：`role="progressbar"`、`aria-valuenow`、`aria-valuemin=0`、`aria-valuemax=100`，带平滑宽度过渡（`transition-[width] duration-150`）；
  - **不确定态**（`probing` / `unpacking` 或无 `totalBytes`）：柔和脉冲/滑动条，避免用户误判卡死；
  - 支持 `compact` 模式（侧边栏用，2px 细条 + 精简一行文字）与默认模式（设置页用，4px 进度条 + 阶段文案 + `42% · 6.4 / 15.2 MB · 320 KB/s` + 可选微标 `已续传` / `增量`）。
- 消费点：
  1. `desktop/src/hooks/useRemoteEnvironments.ts`：`StatusEventPayload`、`StatusRow`、`sameStatusRow` 透传 `progress?: RemoteInstallProgress | null`；
  2. `desktop/src/lib/unifiedWorkspace.ts`：远端 `UnifiedWorkspace` 透传 `progress`；
  3. `desktop/src/RemoteSettings.tsx`：安装中在服务器卡片状态区域渲染 `<InstallProgressBar />`；
  4. `desktop/src/components/ThreadSidebar.tsx`：在 `data-remote-status-row="installing"` 内渲染 `<InstallProgressBar compact />`；
  5. `desktop/src/lib/i18n/messages/{zh,en}/settings.ts`：补齐 `已续传`/`Resumed`、`增量`/`Delta` 等微标文案。

---

## 4. 错误处理与边界条件

- **ControlMaster 故障降级**：若控制套接字目录不可写或 OpenSSH 报 `ControlPath too long` / mux 失败，自动回退普通 SSH 参数，绝不让加速机制反过来阻断连接。
- **远端 `sha256` 校验失败**：删除损坏的 `.upload.<tag>.part` 并返回明确错误（包含期望与实际哈希），引导重试。
- **远端旧版本与本地基线不匹配**：`zstd --patch-from` 还原后 sha256 不匹配或退出非零时，自动降级为全量高压缩包上传，对用户透明无感。
- **慢速流停滞 vs 正常慢传**：用「45 秒无字节进展」替代「180 秒硬超时」，保证 50 KB/s 的极弱网也能稳定传完，而真断网能在 45 秒内及时触发断点续传重试。
- **向后兼容**：`StatusPayload.progress` 为可选字段且 `None` 时不序列化，既有不关心 `progress` 的前端/后端单测全部保持语义兼容。

---

## 5. 验证标准

1. **Rust 单测**：覆盖 `probe` 5 字段解析与噪声过滤、`mux_socket_path` 长度与平台开关、`choose_transfer_plan` 全分支、断点续传 offset 查询/追加/重试、HTTP Range 续传、`ProgressThrottle` 节流、旧版本保留 2 个目录、`[profile.release]` 可正常编过。
2. **本地环回断点续传集成测试**：在 Unix 单测中用本地 `/bin/sh` 模拟远端截断 `.part`（先写前半段，再从 offset 续传后半段），验证最终落位文件字节与 sha256 完全一致。
3. **前端单测**：`formatTransfer.test.ts`、`InstallProgressBar.test.tsx`、`useRemoteEnvironments.test.tsx`、`RemoteSettings.test.tsx`、`ThreadSidebar.remote.test.tsx` 全绿。
4. **视觉验收**：使用 `ui-screenshot` 检查远程设置页与侧边栏在 `installing` 态下进度条的亮/暗色主题排版与文字截断表现。
5. **CI 门禁**：合并前在 worktree 内跑 `cargo fmt --all`、`just ci-fast` / `just ci`（含 `desktop` vitest）全绿。
