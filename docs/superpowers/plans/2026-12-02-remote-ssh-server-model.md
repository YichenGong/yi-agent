# 远端 SSH 执行收敛重构 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将实验功能 `remote_ssh` 从「按项目建连接 + 远端手机中继 + 桌面未接线」重构收敛为「按服务器建连接 + 桌面端一等环境切换 + 远端目录浏览与模型配置闭环」，使桌面 GUI 能够真正端到端操作 SSH 服务器上的 agent。

**Architecture:**
- **Rust 侧（`yi-agent-app-server`）**：剥离 `rpc/remote.rs` 与 `remote_session.rs`；新增只读域 `rpc/fs.rs` 提供 `fs/listDir` 供远端目录浏览。
- **桌面壳（`desktop/src-tauri`）**：`remote.json` 升级至 v2（`servers` 列表，无 `local_path`/`remote_path`/`instance_root`）；精简安装路径为 2 条并加 `(host, port, version)` 互斥锁、唯一临时路径、原子 `mv` 与传输超时；`remote_argv` 补 `StrictHostKeyChecking=yes` 与 `-p <port>` 并新增 `remote_trust_host`；`Sidecar` 维护真实 `SlotState`（`disconnected`/`installing`/`connecting`/`connected`）并透出 SSH stderr；移除 `remote/status.rs` 与 `remote-status.json`。
- **桌面前端（`desktop/src`）**：清理 `relayTargets.ts`、`connectRemoteTargets`、`RemoteConfig.projects` 死分支；实现统一 `switchSlot(slot)` 与 4 处槽位隔离修复（全局 RPC 钉本机、审批绑定 `sourceSlot` + 后台红点、Diff 切槽位重置、灵动岛补 `slot`）；新增侧边栏环境切换器、顶栏/状态栏远端视觉标识、独立「远程服务器」设置分区、`RemoteDirPicker` 弹窗与远端模型引导。

**Tech Stack:** Rust (`yi-agent-app-server`, Tauri 2 `desktop/src-tauri`, `reqwest`, `sha2`, `tokio`, `uuid`), TypeScript / React (`desktop/src`, Vitest).

**Spec:** `docs/superpowers/specs/2026-12-02-remote-ssh-server-model-design.md`

---

## Global Constraints

1. **分支与 worktree**：所有代码改动必须在独立 worktree（`git worktree add .worktrees/<branch> -b feat/remote-ssh-server-model`）上进行，严禁在 `main` 上直接修改。
2. **闸门守卫**：`desktop/src-tauri/src/bridge.rs` 的静态测试 `every_remote_command_is_gated_or_is_cleanup` 必须始终通过；新增的 `remote_trust_host` 必须调用 `remote_gate()?`。
3. **不留 v1 兼容层**：`remote.json` 直接使用 `CONFIG_VERSION = 2`，不写 v1→v2 迁移逻辑。
4. **测试与门禁**：
   - Rust 侧改动后在 `yi-agent-rs/` 跑 `cargo fmt --all` 与对应 crate 测试；
   - Tauri 侧改动后在 `desktop/src-tauri/` 跑 `cargo test`；
   - 前端改动后在 `desktop/` 跑 `npm test` 与 `npm run build`；
   - 合并前在 `yi-agent-rs/` 跑 `just ci` 确保全绿。
5. **项目进度同步**：最后一个 Task 必须同步更新 `docs/project-management/remote-ssh.md` 与 `docs/project-management/README.md`。

---

## File Structure

### 新建文件
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs` — 只读 RPC `fs/listDir`
- `desktop/src/components/EnvironmentSwitcher.tsx` — 侧边栏顶部环境切换器组件（含状态点与后台审批红点）
- `desktop/src/components/RemoteDirPicker.tsx` — 远端目录浏览弹窗（消费 `fs/listDir` + `workspace/add`）
- `desktop/src/components/__tests__/EnvironmentSwitcher.test.tsx` — 环境切换器单测
- `desktop/src/components/__tests__/RemoteDirPicker.test.tsx` — 远端目录浏览弹窗单测

### 删除文件
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/remote.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/remote_session.rs`
- `desktop/src-tauri/src/remote/status.rs`
- `desktop/src/lib/relayTargets.ts`（及其测试文件，若存在）

### 修改文件
- `yi-agent-rs/crates/yi-agent-app-server/src/{lib.rs,rpc/mod.rs,server/transport/mod.rs}`
- `desktop/src-tauri/src/remote/{mod.rs,profile.rs,config.rs,rpc.rs,argv.rs,cache.rs,fetch.rs,probe.rs,install.rs}`
- `desktop/src-tauri/src/{bridge.rs,island.rs,lib.rs}`
- `desktop/src/{transportFactory.ts,RemoteSettings.tsx,App.tsx}`
- `desktop/src/lib/{remoteConfig.ts,threadStart.ts}`
- `desktop/src/hooks/{connectionLifecycle.ts,useHandshakeRecovery.ts,useNotificationRouter.ts,useDiffState.ts}`
- `desktop/src/components/{ThreadSidebar.tsx,SettingsDialog.tsx,StatusBar.tsx,OnboardingWizard.tsx,SettingsModelsTab.tsx}`
- `docs/project-management/{remote-ssh.md,README.md}`

---

### Task 1: App-server 清理远端中继死代码并新增 `fs/listDir` RPC

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/remote.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/remote_session.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

**Interfaces:**
- Produces: JSON-RPC method `fs/listDir` accepting `{ path?: string, includeHidden?: boolean }` and returning `{ path: string, parent: string | null, entries: [{ name: string, path: string, isDir: boolean }] }`.
- Removes: `remote/relayTargets`, `Domain::Remote`, `crate::remote_session`.

- [ ] **Step 1: 移除 `rpc/remote.rs` 与 `remote_session.rs` 及其引用**

先检查全仓是否有其他测试或文件引用 `remote/relayTargets` 或 `remote_session`：
```bash
rg -n "remote/relayTargets|remote_session|Domain::Remote" yi-agent-rs/
```
删除 `rpc/remote.rs`、`remote_session.rs`（以及 `tests/` 下专门测 `remote/relayTargets` 的集成测试，若有），并从 `src/lib.rs`、`src/rpc/mod.rs`、`src/server/transport/mod.rs` 移除 `mod remote`、`pub mod remote_session`、`Domain::Remote` 分支。

- [ ] **Step 2: 编写 `rpc/fs.rs` 单元测试与实现**

创建 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`，包含纯函数 `list_dir_entries(path: Option<&str>, include_hidden: bool) -> Result<serde_json::Value, String>` 与 `pub(crate) async fn handle(state: AppState<'_>) -> Flow`：

```rust
use std::path::{Path, PathBuf};
use serde_json::{json, Value};
use crate::protocol::{INVALID_PARAMS, METHOD_NOT_FOUND};
use crate::rpc::{send_err, send_ok, AppState, Flow};

fn resolve_target_path(raw: Option<&str>, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed == "~" {
        return home
            .map(Path::to_path_buf)
            .ok_or_else(|| "cannot determine home directory".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let base = home.ok_or_else(|| "cannot determine home directory".to_string())?;
        return Ok(base.join(rest));
    }
    let p = PathBuf::from(trimmed);
    if !p.is_absolute() {
        return Err(format!("path `{trimmed}` must be absolute or start with `~`"));
    }
    Ok(p)
}

pub(crate) fn list_dir_entries(
    raw_path: Option<&str>,
    include_hidden: bool,
    home: Option<&Path>,
) -> Result<Value, String> {
    let target = resolve_target_path(raw_path, home)?;
    let canonical = std::fs::canonicalize(&target)
        .map_err(|e| format!("cannot access `{}`: {e}", target.display()))?;
    if !canonical.is_dir() {
        return Err(format!("`{}` is not a directory", canonical.display()));
    }
    let rd = std::fs::read_dir(&canonical)
        .map_err(|e| format!("cannot read `{}`: {e}", canonical.display()))?;

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir() || (ft.is_symlink() && path.is_dir()))
            .unwrap_or(false);
        let item = json!({
            "name": name,
            "path": path.to_string_lossy(),
            "isDir": is_dir,
        });
        if is_dir {
            dirs.push((name.to_lowercase(), item));
        } else {
            files.push((name.to_lowercase(), item));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let entries: Vec<Value> = dirs
        .into_iter()
        .chain(files)
        .map(|(_, v)| v)
        .collect();
    let parent = canonical.parent().map(|p| p.to_string_lossy().into_owned());
    Ok(json!({
        "path": canonical.to_string_lossy(),
        "parent": parent,
        "entries": entries,
    }))
}

pub(crate) async fn handle(state: AppState<'_>) -> Flow {
    let AppState {
        hub,
        client,
        fatal_tx,
        req,
        ..
    } = state;
    match req.method.as_str() {
        "fs/listDir" => {
            let raw_path = req.params.get("path").and_then(Value::as_str);
            let include_hidden = req
                .params
                .get("includeHidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let home = dirs::home_dir();
            match list_dir_entries(raw_path, include_hidden, home.as_deref()) {
                Ok(result) => send_ok(hub, client, fatal_tx, req.id, result).await,
                Err(msg) => send_err(hub, client, fatal_tx, req.id, INVALID_PARAMS, msg).await,
            }
            Flow::Continue
        }
        _ => {
            send_err(
                hub,
                client,
                fatal_tx,
                req.id,
                METHOD_NOT_FOUND,
                format!("unknown method: {}", req.method),
            )
            .await;
            Flow::Continue
        }
    }
}
```

并在 `#[cfg(test)] mod tests` 中覆盖：
- 默认空路径展开到 `home`、`~/sub` 展开、隐藏文件过滤与开启、目录优先排序、不存在路径与文件路径返回错误。

- [ ] **Step 3: 在 `rpc/mod.rs` 与 `server/transport/mod.rs` 注册 `Domain::Fs`**

在 `rpc/mod.rs` 添加 `pub(crate) mod fs;`、`Domain::Fs`、`Some("fs") => Domain::Fs`；在 `server/transport/mod.rs` 添加 `crate::rpc::Domain::Fs => dispatch_domain!(crate::rpc::fs::handle),`。

- [ ] **Step 4: 验证 app-server 编译与测试**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::fs && cargo check -p yi-agent-app-server --all-targets
```
预期：全部通过，无 `remote_session` / `Domain::Remote` 残留编译错误。

- [ ] **Step 5: 提交 Task 1**

```bash
git add -A && git commit -m "feat(app-server): drop remote relayTargets and add read-only fs/listDir"
```

---

### Task 2: Tauri `remote.json` v2 数据模型、校验、配置与 `remote_argv`

**Files:**
- Delete: `desktop/src-tauri/src/remote/status.rs`
- Modify: `desktop/src-tauri/src/remote/mod.rs`
- Modify: `desktop/src-tauri/src/remote/profile.rs`
- Modify: `desktop/src-tauri/src/remote/config.rs`
- Modify: `desktop/src-tauri/src/remote/rpc.rs`
- Modify: `desktop/src-tauri/src/remote/argv.rs`
- Modify: `desktop/src-tauri/src/remote/cache.rs`

**Interfaces:**
- Produces:
  - `RemoteServer { id: String, label: String, host: String, port: Option<u16>, remote_arch: Option<String>, binary_version: Option<String> }`
  - `RemoteConfig { version: 2, servers: Vec<RemoteServer> }`
  - `generate_server_id(label_or_host: &str, existing_ids: &[String]) -> String`
  - `resolve_binary_version(configured: Option<&str>) -> String`（默认取本机版本常量 `DEFAULT_BINARY_VERSION`）
  - `remote_argv(server: &RemoteServer, version: &str) -> Result<Vec<String>, ProfileError>`（含 `-o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=yes`、可选 `-p <port>`，远端命令 `exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server --listen stdio://`，无 `--relay`）
  - `remote_binary_expr(version: &str) -> String`（`"$HOME/.yi-agent/bin/<version>/yi-agent"`）

- [ ] **Step 1: 删除 `remote/status.rs` 并更新 `remote/mod.rs`**

移除 `pub mod status;`，清理不再使用的 `derive_relay`、`derive_instance_root`。

- [ ] **Step 2: 重写 `remote/profile.rs` 与 `remote/config.rs` 到 v2**

在 `profile.rs` 中定义 `RemoteServer`（或重命名 `RemoteProfile` 为 `RemoteServer`）：
```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServer {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
}
```
实现 `generate_server_id(seed: &str, existing: &[String]) -> String`：将 `seed`（优先 `label`，空则 `host`）转小写、非 `[a-z0-9]` 替 `-`、合并连续 `-`、去首尾 `-`、截断至 28 字符，若为空或为 `"local"` 则用 `"server"`；若与 `existing` 冲突则追加 `-2`、`-3`... 确保结果通过 `validate_profile_id`。

在 `config.rs` 中升级：
- `pub const CONFIG_VERSION: u32 = 2;`
- `pub struct RemoteConfig { pub version: u32, pub servers: Vec<RemoteServer> }`
- 保留 `flock` + 唯一临时文件原子写 `save` 与容错读 `load`（v1 文件因 `version != 2` 自动视为空配置）。

- [ ] **Step 3: 更新 `remote/rpc.rs` 与 `remote/argv.rs`**

在 `rpc.rs` 中更新 `validate_server_payload(raw: &Value, existing_ids: &[String]) -> Result<RemoteServer, String>`：
- `host` 必填，走 `host_is_safe` 校验；
- `port` 可选，若存在须为 `1..=65535`；
- `id` 可选，存在则 `validate_profile_id`（编辑模式），缺失则调用 `generate_server_id`；
- `label` 为空时回退为 `host`；
- `remote_arch` 可选，非空时必须在 `SUPPORTED_ARCHES` 内；
- `binary_version` 可选/允许空串（归一化为 `None`），非空时仅允许 `[A-Za-z0-9._-]` 且禁止 `..`；
- 不再要求 `local_path`、`remote_path`、`instance_root`。

在 `argv.rs` 中更新 `remote_argv(server: &RemoteServer, version: &str) -> Result<Vec<String>, ProfileError>`：
```rust
let mut args = vec![
    "-o".to_string(),
    "BatchMode=yes".to_string(),
    "-o".to_string(),
    "ConnectTimeout=20".to_string(),
    "-o".to_string(),
    "StrictHostKeyChecking=yes".to_string(),
];
if let Some(port) = server.port {
    args.push("-p".to_string());
    args.push(port.to_string());
}
args.push(server.host.clone());
args.push(format!(
    "exec \"$HOME/.yi-agent/bin/{}/yi-agent\" app-server --listen stdio://",
    version
));
```
并在 `argv.rs` 单元测试中验证：`StrictHostKeyChecking=yes` 存在、`-p` 仅在有 port 时出现、无 `--relay`、非法 host/version 被拒。

- [ ] **Step 4: 更新 `remote/cache.rs` 并跑单测**

更新 `cache.rs` 中不再依赖 `instance_root` 的辅助函数，保留 `cache_path` 与 `prune`。
```bash
cd desktop/src-tauri && cargo test --lib remote::
```
注意：`bridge.rs` 与 `install.rs` 会在 Task 3/4 同步适配，本步若因跨模块引用暂未全编过，先在 Task 3 完成 `install.rs` 后一并跑通 `cargo test`。

---

### Task 3: 收敛安装器（2 条路径 + 并发锁 + 原子替换 + 超时 + `ssh-keyscan` 信任）

**Files:**
- Modify: `desktop/src-tauri/src/remote/fetch.rs`
- Modify: `desktop/src-tauri/src/remote/probe.rs`
- Modify: `desktop/src-tauri/src/remote/install.rs`

**Interfaces:**
- Produces:
  - `HttpFetcher` 带 `connect_timeout(15s)` 与 `timeout(120s)`。
  - `probe::probe_arch_command()` / `probe::parse_arch(output) -> Result<&'static str, String>`（不再探测 `tar`/`gzip` 降级分支）。
  - `install::install_for_server(fetcher, home, server, version, target, from, progress) -> Result<(), String>`：
    - 使用进程内 `OnceLock<Mutex<HashMap<(String, Option<u16>, String), Arc<Mutex<()>>>>>` 按 `(host, port, version)` 加锁；
    - 仅支持 `InstallRoute::LocalDownload` 与 `InstallRoute::FromFile`；
    - 远端临时路径使用 `/tmp/yi-agent-<uuid>.tar.gz` 与 `/tmp/yi-agent-stage-<uuid>`，原子 `mv -f` 到 `"$HOME/.yi-agent/bin/<version>/yi-agent"`；
    - `run_remote(host, port, cmd)` 与 `scp_to_remote(local, host, port, remote)` 均带 `-o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=yes` 及进程超时（`run_remote` 30s、`scp_to_remote` 180s），并在 stderr 出现 `Host key verification failed` 时返回可识别错误。
  - `install::trust_host_key(host: &str, port: Option<u16>) -> Result<String, String>`：调用 `ssh-keyscan` 并将指纹原子追加到 `~/.ssh/known_hosts`（已存在则不重复写）。
  - `install::is_host_key_error(msg: &str) -> bool`。

- [ ] **Step 1: 给 `HttpFetcher` 添加超时保护**

修改 `desktop/src-tauri/src/remote/fetch.rs` 的 `HttpFetcher::get`：
```rust
let client = reqwest::blocking::Client::builder()
    .connect_timeout(std::time::Duration::from_secs(15))
    .timeout(std::time::Duration::from_secs(120))
    .build()
    .map_err(|e| format!("http client init failed: {e}"))?;
let response = client.get(url).send().map_err(|e| format!("{url}: {e}"))?;
```

- [ ] **Step 2: 简化 `probe.rs` 只探测架构**

移除 `tar_supports_gzip` / `has_tar` / `expand_home_probe_command`，保留 `probe_command() -> &'static str`（`echo YI_UNAME=$(uname -sm)`）与 `parse_arch(output: &str) -> Result<&'static str, String>`，并更新单测。

- [ ] **Step 3: 重构 `install.rs`**

1. 删除 `InstallRoute::RemoteDownload`、`needs_local_extract`、`extract_binary`、`Staging`、`Plan`。
2. 为 `run_remote` 和 `scp_to_remote` 增加 `port: Option<u16>` 参数、`StrictHostKeyChecking=yes` 和子进程超时等待循环（超时后 `child.kill()` 并返回超时错误）。
3. 实现按 `(host, port, version)` 分桶的 `install_lock(host, port, version) -> Arc<Mutex<()>>`。
4. 路径 A（`LocalDownload`）使用唯一 `/tmp/yi-agent-<uuid>.tar.gz` 和 `/tmp/yi-agent-stage-<uuid>` 解压后原子 `mv -f` 到 `"$HOME/.yi-agent/bin/<version>/yi-agent"` 并清理临时目录。
5. 路径 B（`FromFile`）上传到 `/tmp/yi-agent-from-<uuid>` 后 `chmod +x` 并原子 `mv -f` 到目标路径。
6. 实现 `trust_host_key(host, port)` 与纯函数 `append_known_hosts(path, scanned)`（含单测验证去重与目录创建）。

- [ ] **Step 4: 为 `install.rs`、`fetch.rs`、`probe.rs` 补充并更新单测**

验证：
- 仅剩两条路径（`LocalDownload` / `FromFile`）；
- `append_known_hosts` 重复写入不产生重复行；
- `is_host_key_error` 准确匹配 `Host key verification failed`；
- 唯一临时路径两次调用不相同。

---

### Task 4: Tauri `bridge.rs` 真状态机、SSH stderr 透出、异步 `remote_upsert` 与 `remote_trust_host`

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/src/lib.rs`

**Interfaces:**
- Produces:
  - `SlotState` 枚举：`Disconnected`、`Installing { stage: String }`、`Connecting`、`Connected`。
  - `app-server://status/<slot>` 事件载荷：`{ state, stage?, reason?, errorCode? }`（`errorCode: "host_key_untrusted"` 在主机指纹未信任时附带）。
  - Tauri 命令：
    - `remote_list() -> { enabled, servers }`
    - `remote_upsert(server) -> { id, server }`（纯本地校验 + 原子写 `remote.json`，不发 SSH）
    - `remote_remove(server_id)`
    - `remote_connect(server_id, from_path?)`（`async`，先置 `Installing` 执行 `ensure_installed` 并在成功探测后回写 `remote_arch`，再启监督循环）
    - `remote_disconnect(server_id)`（置 `Disconnected`、推送事件、杀进程）
    - `remote_status() -> { slots: Record<id, { status, stage?, lastError?, errorCode? }> }`
    - `remote_trust_host(host, port?)`（`async`，受 `remote_gate()` 保护）
    - `kill_remote_slots()`（清理所有远端槽位并推送 `disconnected`）

- [ ] **Step 1: 在 `Sidecar` 中引入真实 `SlotState` 与 `error_codes`**

在 `bridge.rs` 中：
- 新增 `SlotState` 枚举及 `states: Mutex<HashMap<ProfileKey, SlotState>>`、`error_codes: Mutex<HashMap<ProfileKey, String>>`。
- 新增 `set_state(&self, app: &AppHandle, key: &ProfileKey, state: SlotState, reason: Option<String>, error_code: Option<String>)`，统一更新内存状态并 `app.emit(&event_name("status", key), payload)`。
- 删除 `REPORTED_CONNECTED`、`remote_status_path`、`publish_status`。
- `forward_stdout` 首次收到合法 JSON-RPC 帧时，将远端槽位状态从 `Connecting` 转为 `Connected` 并推送 `status` 事件。

- [ ] **Step 2: 在监督循环中透出 SSH stderr 并移除远端 `--relay`**

- 在 `spawn` 的事件循环中为每个远端尝试维护一个 `stderr_buf: String`（上限 4096 字节，保留尾部）。
- `CommandEvent::Stderr(bytes)` 同时记录到 `eprintln!` 和 `stderr_buf`。
- 若进程退出前从未进入 `Connected`，且 `stderr_buf` 非空：
  - 将 `stderr_buf.trim()` 写入 `last_errors`；
  - 若 `is_host_key_error(&stderr_buf)` 为真，置 `error_code = Some("host_key_untrusted")` 并立即停止自动重试（等用户确认指纹，不再白等 5 次退避）。
- `spawn_remote_once` 调用新的 `remote_argv(&server, &version)`，不再调用 `derive_relay`。

- [ ] **Step 3: 更新全部 `remote_*` 命令并在 `lib.rs` 注册 `remote_trust_host`**

- `remote_upsert`：去掉两次 `run_remote` 探测，调用 `validate_server_payload` 与 `config::save`，立即返回 `{ id, server }`。
- `remote_connect`：改为 `pub async fn`，在 `tokio::task::spawn_blocking` 中跑 `ensure_installed`（期间通过 `set_state` 推送 `Installing { stage }`；若 `server.remote_arch` 为 `None`，探测后回写 `remote.json`）；若安装失败，记 `last_errors` + `error_code`、置 `Disconnected` 并返回 `Err`。
- 新增 `#[tauri::command] pub async fn remote_trust_host(host: String, port: Option<u16>) -> Result<String, String>`：先调 `remote_gate()?`，校验 `host`，再 `spawn_blocking` 调 `trust_host_key`。
- 在 `desktop/src-tauri/src/lib.rs` 的 `invoke_handler` 注册 `bridge::remote_trust_host`。

- [ ] **Step 4: 更新 `bridge.rs` 单元测试并跑全量 Tauri Rust 测试**

```bash
cd desktop/src-tauri && cargo test
```
预期：包括 `every_remote_command_is_gated_or_is_cleanup` 在内的全部 Rust 测试通过。

- [ ] **Step 5: 提交 Task 2-4**

```bash
git add -A && git commit -m "feat(desktop-tauri): converge remote_ssh to server model with real state machine"
```

---

### Task 5: 灵动岛 Rust 侧补齐 `slot` 维度

**Files:**
- Modify: `desktop/src-tauri/src/island.rs`

**Interfaces:**
- Produces:
  - `IslandAwaiting`、`IslandRunning`、`IslandFinished` 均新增 `#[serde(default = "default_local_slot")] pub slot: String`。
  - `IslandSnapshot::contains(&self, slot: &str, thread_id: &str) -> bool`。
  - `island_open_thread(webview, thread_id: String, slot: Option<String>)`：默认 `slot = "local"`，校验 `snapshot.contains(&slot, &thread_id)`，向主窗口 `island://open-thread` 推送 `{ slot, threadId }`。

- [ ] **Step 1: 为 `island.rs` 添加跨槽位测试用例**

在 `island.rs` 的 `#[cfg(test)] mod tests` 新增测试：
- `the_snapshot_distinguishes_same_thread_id_across_slots`：远端槽位 `"gpu-1"` 的 `"t1"` 不匹配 `("local", "t1")`，仅匹配 `("gpu-1", "t1")`。
- `missing_slot_deserializes_as_local`：不带 `slot` 字段的 JSON 反序列化默认 `"local"`。

- [ ] **Step 2: 实现 `slot` 字段与 `island_open_thread` 载荷升级**

更新 `IslandAwaiting`、`IslandRunning`、`IslandFinished`、`IslandSnapshot::contains`、`island_open_thread` 及其既有测试。

- [ ] **Step 3: 运行 `island` 测试并提交**

```bash
cd desktop/src-tauri && cargo test --lib island::
git add desktop/src-tauri/src/island.rs && git commit -m "feat(island): track slot alongside threadId for cross-environment navigation"
```

---

### Task 6: 前端清理远端中继死代码并重构 `switchSlot` 与 4 处槽位隔离

**Files:**
- Delete: `desktop/src/lib/relayTargets.ts`（及 `desktop/src/lib/__tests__/relayTargets.test.ts` 若存在）
- Modify: `desktop/src/lib/remoteConfig.ts`
- Modify: `desktop/src/transportFactory.ts`
- Modify: `desktop/src/lib/threadStart.ts`
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/hooks/useDiffState.ts`
- Modify: `desktop/src/App.tsx`

**Interfaces:**
- Produces:
  - `switchSlot(slot: Slot): Promise<void>`（在 `App.tsx` 中统一收口，切换 `activeSlotRef`/`activeSlot`/`clientRegistry`/`clientRef`，按需建连，重置 Diff，刷新目标槽位的 workspaces、threads 与 models）。
  - 审批对象增加 `sourceSlot: Slot`；后台槽位审批存入 `pendingApprovalsBySlot: Record<Slot, ApprovalRequest[]>`，审批响应发往 `registryRef.current.get(approval.sourceSlot)`。
  - `flagsCall`、`ui/settings/read`、`ui/settings/write` 固定走本机槽位 `registryRef.current.get(LOCAL_SLOT)`。
  - `island://open-thread` 监听器兼容 `{ slot, threadId }`，跨槽位时先 `await switchSlot(slot)` 再 `selectThread(threadId)`。

- [ ] **Step 1: 清理前端死代码**

1. 删除 `desktop/src/lib/relayTargets.ts` 及相关测试。
2. 从 `desktop/src/lib/remoteConfig.ts` 移除 `RemoteProjectBinding`、`projects`、`parseProjectBindings` 及相关测试。
3. 从 `desktop/src/transportFactory.ts` 移除 `if (slot !== LOCAL_SLOT)` 读取 `config.projects` 的分支及相关测试。
4. 从 `desktop/src/hooks/connectionLifecycle.ts` 移除 `connectRemoteTargets`，从 `desktop/src/hooks/useHandshakeRecovery.ts` 移除对 `connectRemoteTargets` 的调用。
5. 更新 `desktop/src/lib/threadStart.ts`：按服务器连后，远端同样传用户选中的远端项目目录作为 `cwd`（`threadStartParams(cwd)` 直接返回 `cwd ? { cwd } : {}`），保留 `usesLocalPaths(slot)` 区分是否允许调本机文件对话框。

- [ ] **Step 2: 修复 4 处槽位隔离**

1. **全局 RPC 钉本机**：
   - `useHandshakeRecovery.ts` 中 `ui/settings/read` 改用 `forGlobalReads()`（即 `LOCAL_SLOT` client）。
   - `App.tsx` 中 `flagsCall`（`flags/list`、`flags/set`）与 `ui/settings/write` 固定取 `registryRef.current.get(LOCAL_SLOT)`。
   - 关 `remote_ssh` 开关回调中：调用 `invoke("kill_remote_slots")`、遍历 `registryRef.current` dispose 全部非 `LOCAL_SLOT` client、若 `activeSlotRef.current !== LOCAL_SLOT` 则 `void switchSlot(LOCAL_SLOT)`。
2. **审批绑定 `sourceSlot` + `ownsThreadView` 过滤**：
   - `useNotificationRouter.ts`：`client.onApproval((r) => ...)` 传入 `{ ...r, sourceSlot: slot }`；仅当 `ownsThreadView(slot)` 时直接设置当前审批弹窗，否则写入按槽位存储的待审批队列并通知上层刷新红点计数。
   - `App.tsx`：`onDecide` 改为通过 `registryRef.current.get(approval.sourceSlot ?? activeSlotRef.current)` 发 `respond(...)`。
3. **Diff 切槽位重置与复合归属**：
   - `useDiffState.ts`：引入 `activeSlotRef` 依赖，`owned()` 同时校验 `slot === activeSlotRef.current && threadId === currentIdRef.current`；`switchSlot` 时调用 `resetThreadDiff()`。
4. **灵动岛跨槽位**：
   - 上报 `island_report` 时给每条 `awaiting`/`running`/`finished` 带上 `slot: activeSlotRef.current`（以及后台已连槽位的运行态，若有）。
   - `App.tsx` 监听 `island://open-thread` 时解析 `{ slot, threadId }`（兼容旧字符串），若 `slot && slot !== activeSlotRef.current` 先 `await switchSlot(slot)` 再 `selectThread(threadId)`。

- [ ] **Step 3: 实现统一 `switchSlot(slot)` 并暴露给 UI**

在 `App.tsx` 中：
- 新增 `const [activeSlot, setActiveSlot] = useState<Slot>(LOCAL_SLOT);` 与 `activeSlotRef` 保持同步。
- 实现 `switchSlot(target: Slot)`：
  - 若 `target === activeSlotRef.current` 直接返回；
  - 更新 `activeSlotRef.current = target`、`setActiveSlot(target)`；
  - 若 `registryRef.current.get(target)` 不存在，调 `connectSlot(target)` 并触发握手；
  - 调 `syncActiveClient()`、`resetThreadDiff()`、切出旧槽位当前 `threadId` 缓存并恢复目标槽位上次 `threadId`（或置空），刷新目标槽位的 `workspace/list`、`thread/listAll`、`model/list`；
  - 若目标槽位有挂起的后台审批，切过去后自动弹出队首审批。

- [ ] **Step 4: 运行前端单元测试确认无回归**

```bash
cd desktop && npm test
```
预期：全部测试通过。

- [ ] **Step 5: 提交 Task 6**

```bash
git add -A && git commit -m "feat(desktop): add unified switchSlot and fix multi-slot isolation"
```

---

### Task 7: 环境切换器、视觉防呆与独立「远程服务器」设置分区

**Files:**
- Create: `desktop/src/components/EnvironmentSwitcher.tsx`
- Create: `desktop/src/components/__tests__/EnvironmentSwitcher.test.tsx`
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/StatusBar.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/RemoteSettings.tsx`
- Modify: `desktop/src/App.tsx`

**Interfaces:**
- Produces:
  - `EnvironmentSwitcher` props：`{ servers, statuses, activeSlot, pendingApprovalsBySlot, onSelectSlot, onManageServers }`。
  - `RemoteSettings` 升级为服务器管理表单（仅填 `label`、`host`、`port`、可选 `binary_version`），订阅 `app-server://status/<id>` 实时刷新状态、安装阶段与 stderr 错误；当 `errorCode === "host_key_untrusted"` 时展示「信任并重试」按钮（调 `invoke("remote_trust_host", { host, port })` 后自动重连）；提供「连接/断开」、「手动上传二进制」、「切换到此服务器」按钮。
  - `SettingsDialog` 在 `remoteEnabled` 为真时在左侧导航展示独立「远程服务器」分区。

- [ ] **Step 1: 编写 `EnvironmentSwitcher` 组件与单测**

创建 `desktop/src/components/EnvironmentSwitcher.tsx` 与 `desktop/src/components/__tests__/EnvironmentSwitcher.test.tsx`：
- 渲染当前环境按钮（本机显示电脑图标 + `本机`，远端显示服务器图标 + `server.label` + 状态点）。
- 展开下拉列出「本机」+ 全部服务器（含状态点：`connected` 绿、`installing`/`connecting` 黄、`disconnected` 灰、报错红；若有后台待审批则显示红点数字）。
- 底部「管理服务器...」按钮调用 `onManageServers()` 打开设置页的「远程服务器」分区。
- 单测覆盖：渲染状态点、点击切换回调、后台审批红点显示、管理入口回调。

- [ ] **Step 2: 改造 `RemoteSettings.tsx` 与 `SettingsDialog.tsx`**

- 更新 `RemoteSettings.tsx` 字段与类型：从 `profiles`（含 `local_path`/`remote_path`/`remote_arch`）改为 `servers`（`id`/`label`/`host`/`port`/`remote_arch`/`binary_version`）。
- 挂载时调用 `remote_list` + `remote_status`，并通过 Tauri `listen("app-server://status/<id>")` 实时更新每台服务器的状态、`stage`、`lastError`、`errorCode`。
- 新增「切换到此服务器」按钮（调用 `onSwitchSlot(server.id)` 并关闭设置弹窗）。
- 当 `errorCode === "host_key_untrusted"` 时显示引导文案与「信任主机并重试」按钮。
- 在 `SettingsDialog.tsx` 中：当 `remoteEnabled` 为真时，添加独立分区 tab `"remote"`（「远程服务器」），不再嵌套在实验功能页内。

- [ ] **Step 3: 接入 `ThreadSidebar.tsx`、`StatusBar.tsx` 与 `App.tsx` 视觉防呆**

- `ThreadSidebar.tsx` 顶部（当 `remoteEnabled` 为真时）渲染 `<EnvironmentSwitcher />`。
- `App.tsx` 顶栏与 `StatusBar.tsx` 在 `activeSlot !== LOCAL_SLOT` 时显示远端环境徽章（如 `SSH: <label> (<host>)`）与主题色细顶边提示条，空态提示改为「在 `<label>` 上开始对话」。
- 点击切换器中尚未连接的服务器时，自动 `await invoke("remote_connect", { serverId })` 并切入该槽位展示连接/安装进度。

- [ ] **Step 4: 运行前端测试与构建**

```bash
cd desktop && npm test && npm run build
```
预期：所有单测与 Vite 构建通过。

- [ ] **Step 5: 提交 Task 7**

```bash
git add -A && git commit -m "feat(desktop): add environment switcher, remote visual banner, and server settings"
```

---

### Task 8: 远端目录浏览弹窗（`RemoteDirPicker`）与远端模型配置引导

**Files:**
- Create: `desktop/src/components/RemoteDirPicker.tsx`
- Create: `desktop/src/components/__tests__/RemoteDirPicker.test.tsx`
- Modify: `desktop/src/components/OnboardingWizard.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/App.tsx`

**Interfaces:**
- Produces:
  - `RemoteDirPicker` props：`{ open, serverLabel, client, onSelect: (path: string) => Promise<void>, onClose: () => void }`。
  - `OnboardingWizard` 新增可选 prop `targetServer?: { label: string; host: string } | null`。
  - `SettingsModelsTab` 新增可选 prop `targetServer?: { label: string; host: string } | null`。

- [ ] **Step 1: 编写 `RemoteDirPicker` 组件与单测**

创建 `desktop/src/components/RemoteDirPicker.tsx`：
- 打开时调用 `client.request("fs/listDir", {})` 获取远端 `$HOME` 列表。
- 顶部路径输入框支持输入任意路径按回车跳转；支持「返回上级」按钮、`includeHidden` 勾选框。
- 列表双击目录进入，单击选中，底部「选择此目录」调用 `onSelect(currentPath)` 并关闭。
- 编写 `RemoteDirPicker.test.tsx` 覆盖：初始加载、双击进入子目录、路径回车跳转、报错展示、点击确认回调。

- [ ] **Step 2: 接线 `App.tsx` 的 `onBrowse` 到 `RemoteDirPicker`**

在 `App.tsx` 的 `onBrowse` 中：
- 若 `usesLocalPaths(activeSlotRef.current)` 为真，保持现有 `pickDirectory()` 本机文件对话框逻辑；
- 否则打开 `<RemoteDirPicker />`，确认后调用当前远端槽位的 `workspace/add` 并刷新工作区列表。

- [ ] **Step 3: 适配 `OnboardingWizard` 与 `SettingsModelsTab` 远端模式**

- 当 `targetServer` 非空时：
  - `OnboardingWizard.tsx` 与 `SettingsModelsTab.tsx` 的标题/提示文案改为「正在为服务器 `<label> (<host>)` 配置 `~/.yi-agent/models.json`（仅写入远端，不复制本机密钥）」。
  - `App.tsx` 中 `OnboardingWizard` 的 `onDone`：若 `activeSlotRef.current !== LOCAL_SLOT`，**不调用** `restartSidecar()`，改为直接刷新远端 `model/list` 并关闭引导弹窗。
  - 当切换到远端槽位且 `model/list` 为空（或收到 `-32027 model_not_configured`）时，自动弹出带 `targetServer` 的 `OnboardingWizard` 或在对话区展示一键「配置服务器模型」入口。

- [ ] **Step 4: 运行前端测试与构建**

```bash
cd desktop && npm test && npm run build
```

- [ ] **Step 5: 提交 Task 8**

```bash
git add -A && git commit -m "feat(desktop): add remote directory picker and remote model onboarding"
```

---

### Task 9: 同步项目进度文档与全量门禁验证

**Files:**
- Modify: `docs/project-management/remote-ssh.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 更新 `docs/project-management/remote-ssh.md` 与 `README.md`**

按照新 spec 的 12 项验收标准与实际代码位置更新 `docs/project-management/remote-ssh.md`（仅使用 `[x]` / `[ ]` / `[-]` 三态，标注精确 `file:line` 或验证命令），并同步 `docs/project-management/README.md` 索引表的完成计数。

- [ ] **Step 2: 格式化并运行全量校验**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop/src-tauri && cargo test
cd .. && npm test && npm run build
```
预期：所有 Rust / Tauri / 前端测试与 `just ci` 全绿。

- [ ] **Step 3: 提交文档并按分支规范合回 `main`**

```bash
git add docs/project-management/remote-ssh.md docs/project-management/README.md
git commit -m "docs: update remote-ssh progress for server-model convergence"
```
按 `finishing-a-development-branch` 流程合并回 `main` 后在 `main` 上再复跑一次 `just ci`。
