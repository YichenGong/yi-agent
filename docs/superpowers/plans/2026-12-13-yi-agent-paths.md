# `yi-agent-paths` 零依赖路径单源化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新建零第三方依赖的 `yi-agent-paths` crate，统一全仓 7 份独立 `instance_home` 解析实现，修复 `yi-agent-kanban-runner/src/resident.rs:24` 忽略 `YI_AGENT_HOME` 的真实缺陷，且不向轻量 crate 或桌面壳引入 `rusqlite`/`tokio`。

**Architecture:** 在 `yi-agent-rs/crates/yi-agent-paths` 实现纯 `std` 的二源/三源路径解析器并统一忽略纯空白覆盖值；`yi-agent-store::{scope, paths}` 做薄转发保持向后兼容；各轻量 crate 与 `desktop/src-tauri` 改直接依赖 `yi-agent-paths`。

**Tech Stack:** Rust (`std` only, edition 2024, MSRV 1.89), Cargo workspace, Tauri (`desktop/src-tauri`).

## Global Constraints

- **零第三方依赖**：`yi-agent-paths` 仅使用 Rust `std`，`[dependencies]` 必须为空。
- **MSRV**：继承 workspace `rust-version = "1.89"` 与 `edition = "2024"`。
- **桌面壳体积约束**：`desktop/src-tauri` 依赖树中不得新增 `rusqlite`、`tokio` 或任何第三方 crate。
- **空白覆盖统一语义**：纯空白字符串（`s.trim().is_empty()`）在 `YI_AGENT_HOME` 与 `YI_AGENT_INSTANCE_HOME` 中一律视为未设置，回退到下一优先级；非 UTF-8 非空 `OsStr` 保持有效。
- **契约测试保留**：`contracts/fixtures/daemon-socket.json` 与 `yi-agent-kanban-ipc` 的跨进程对照测试必须继续通过。
- **项目进度文档同步**：新增 crate 必须在同一 PR/commit 中新增 `docs/project-management/yi-agent-paths.md` 并在 `docs/project-management/README.md` 登记。

---

### Task 1: 创建 `yi-agent-paths` crate 并实现全部单元测试

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-paths/Cargo.toml`
- Create: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`
- Modify: `yi-agent-rs/Cargo.toml` (加入 `workspace.members` 与 `workspace.dependencies`)

**Interfaces:**
- Consumes: Rust `std` only.
- Produces:
  - `pub const INSTANCE_DIR_NAME: &str = ".yi-agent";`
  - `pub const ENV_INSTANCE_HOME: &str = "YI_AGENT_INSTANCE_HOME";`
  - `pub const ENV_HOME_OVERRIDE: &str = "YI_AGENT_HOME";`
  - `pub fn os_home() -> Option<PathBuf>`
  - `pub fn instance_home_from_env(override_value: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf>`
  - `pub fn instance_home_from_values(instance_home: Option<&OsStr>, override_value: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf>`
  - `pub fn instance_home() -> Option<PathBuf>`
  - `pub fn instance_home_for_sockets() -> Option<PathBuf>`
  - `pub fn home_join(rel: impl AsRef<Path>) -> Option<PathBuf>`

- [ ] **Step 1: 创建 `Cargo.toml` 并注册到 workspace**

创建 `yi-agent-rs/crates/yi-agent-paths/Cargo.toml`：

```toml
[package]
name = "yi-agent-paths"
version.workspace = true
edition.workspace = true
rust-version.workspace = true

[dependencies]
```

在 `yi-agent-rs/Cargo.toml` 的 `workspace.members` 加入 `"crates/yi-agent-paths"`，在 `workspace.dependencies` 加入 `yi-agent-paths = { path = "crates/yi-agent-paths" }`。

- [ ] **Step 2: 先写 `src/lib.rs` 的核心 API 骨架与完整单元测试（TDD 红灯）**

在 `yi-agent-rs/crates/yi-agent-paths/src/lib.rs` 中先写占位实现（`todo!()`）和单元测试模块 `tests`，覆盖：
- `none_when_no_env_or_home`
- `home_only_appends_dot_yi_agent`
- `override_without_suffix_appends_dot_yi_agent`
- `override_with_suffix_is_kept_as_is`
- `empty_or_whitespace_override_falls_back_to_home`（含 `""` 与 `"   \t\n"`）
- `three_source_instance_home_wins_verbatim_without_suffix`
- `three_source_whitespace_instance_home_falls_back_to_override`
- `three_source_whitespace_all_falls_back_to_home`

- [ ] **Step 3: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-paths`
Expected: FAIL (`not yet implemented`)

- [ ] **Step 4: 实现 `src/lib.rs` 全部函数**

```rust
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub const INSTANCE_DIR_NAME: &str = ".yi-agent";
pub const ENV_INSTANCE_HOME: &str = "YI_AGENT_INSTANCE_HOME";
pub const ENV_HOME_OVERRIDE: &str = "YI_AGENT_HOME";

fn non_blank_os(value: Option<&OsStr>) -> Option<&OsStr> {
    let val = value?;
    if val.is_empty() {
        return None;
    }
    if let Some(s) = val.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(val)
}

fn non_blank_path(value: Option<&Path>) -> Option<&Path> {
    let p = value?;
    non_blank_os(Some(p.as_os_str())).map(|_| p)
}

pub fn os_home() -> Option<PathBuf> {
    let val: OsString = std::env::var_os("HOME")?;
    non_blank_os(Some(val.as_os_str())).map(PathBuf::from)
}

pub fn instance_home_from_env(
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = non_blank_os(override_value) {
        let path = PathBuf::from(raw);
        if path.file_name() == Some(OsStr::new(INSTANCE_DIR_NAME)) {
            return Some(path);
        }
        return Some(path.join(INSTANCE_DIR_NAME));
    }
    non_blank_path(home).map(|h| h.join(INSTANCE_DIR_NAME))
}

pub fn instance_home_from_values(
    instance_home: Option<&OsStr>,
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = non_blank_os(instance_home) {
        return Some(PathBuf::from(raw));
    }
    instance_home_from_env(override_value, home)
}

pub fn instance_home() -> Option<PathBuf> {
    let override_val = std::env::var_os(ENV_HOME_OVERRIDE);
    let home = os_home();
    instance_home_from_env(override_val.as_deref(), home.as_deref())
}

pub fn instance_home_for_sockets() -> Option<PathBuf> {
    let inst = std::env::var_os(ENV_INSTANCE_HOME);
    let override_val = std::env::var_os(ENV_HOME_OVERRIDE);
    let home = os_home();
    instance_home_from_values(inst.as_deref(), override_val.as_deref(), home.as_deref())
}

pub fn home_join(rel: impl AsRef<Path>) -> Option<PathBuf> {
    instance_home().map(|dir| dir.join(rel))
}
```

- [ ] **Step 5: 运行测试与 `cargo fmt` 验证通过并提交**

Run: `cd yi-agent-rs && cargo test -p yi-agent-paths && cargo fmt --all -- --check`
Expected: PASS

```bash
git add yi-agent-rs/Cargo.toml yi-agent-rs/crates/yi-agent-paths
git commit -m "feat(paths): add zero-dependency yi-agent-paths crate"
```

---

### Task 2: `yi-agent-store` 与 `yi-agent-flags` 转发至 `yi-agent-paths`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/scope.rs:220-265`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/paths.rs:1-40`
- Modify: `yi-agent-rs/crates/yi-agent-flags/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/store.rs:45-65`

**Interfaces:**
- Consumes: `yi_agent_paths::{os_home, instance_home, instance_home_from_env, instance_home_for_sockets, home_join}`.
- Produces: 保持 `yi_agent_store::{scope, paths}` 现有全部公开签名不变。

- [ ] **Step 1: 在 `yi-agent-store/src/scope.rs` 测试模块新增纯空白 `YI_AGENT_HOME` 回归测试（TDD 红灯）**

新增测试 `whitespace_override_falls_back_to_home`：调用 `instance_home_from_env(Some(OsStr::new("   ")), Some(Path::new("/tmp/h")))`，断言返回 `Some(PathBuf::from("/tmp/h/.yi-agent"))`。

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store whitespace_override_falls_back_to_home`
Expected: FAIL（当前返回 `Some("   /.yi-agent")`）

- [ ] **Step 3: 迁移 `yi-agent-store` 与 `yi-agent-flags` 调用 `yi-agent-paths`**

- `yi-agent-store/Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
- `yi-agent-store/src/scope.rs`：`instance_home_from_env` 与 `instance_home_for_sockets` 转发到 `yi_agent_paths`。
- `yi-agent-store/src/paths.rs`：`os_home`、`instance_home`、`home_join` 转发到 `yi_agent_paths`。
- `yi-agent-flags/Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
- `yi-agent-flags/src/store.rs` 删除私有 `instance_home` 实现，改为直接调用 `yi_agent_paths::instance_home()`（保留 `:217` 的跨 crate parity test）。

- [ ] **Step 4: 运行测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-store && just test-crate yi-agent-flags`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-store yi-agent-rs/crates/yi-agent-flags
git commit -m "refactor(paths): delegate store and flags instance_home to yi-agent-paths"
```

---

### Task 3: 迁移 `kanban-core`、`kanban-ipc`、`kanban-runner` 并修复 `resident.rs` 缺陷

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/layout.rs:40-60`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/daemon_socket.rs:65-95`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:35-55`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/resident.rs:20-40`

**Interfaces:**
- Consumes: `yi_agent_paths::{instance_home, instance_home_from_values}`.
- Produces: `yi_agent_kanban_runner::resident::default_dir()` 与 `yi_agent_store::resident::default_dir()` 行为完全一致。

- [ ] **Step 1: 为 `yi-agent-kanban-runner/src/resident.rs` 编写 `YI_AGENT_HOME` 回归测试（TDD 红灯）**

新增测试 `default_dir_respects_yi_agent_home_override`（注意进程级 env 串行锁，或拆纯函数 `default_dir_from(override_val, home)` 测无竞态）：断言当 `YI_AGENT_HOME=/tmp/isolated` 时返回 `/tmp/isolated/.yi-agent` 而非 `$HOME/.yi-agent`。

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner default_dir_respects_yi_agent_home_override`
Expected: FAIL

- [ ] **Step 3: 迁移三个 kanban crate 并修复 `resident.rs`**

- 三个 crate 的 `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
- `yi-agent-kanban-core/src/layout.rs:44` 改为调用 `yi_agent_paths::instance_home()`。
- `yi-agent-kanban-ipc/src/daemon_socket.rs:71` `instance_home_from_values` 内部改调 `yi_agent_paths::instance_home_from_values`，缺失时映射为原 `DaemonSocketError`。
- `yi-agent-kanban-runner/src/service.rs:38` 删除私有 `instance_home_from_env`，改调 `yi_agent_paths::instance_home()`。
- `yi-agent-kanban-runner/src/resident.rs:24` `default_dir()` 改调 `yi_agent_paths::instance_home()`。

- [ ] **Step 4: 运行三个 crate 测试（含 `daemon-socket.json` 跨进程契约测试）并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-core && just test-crate yi-agent-kanban-ipc && just test-crate yi-agent-kanban-runner`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core yi-agent-rs/crates/yi-agent-kanban-ipc yi-agent-rs/crates/yi-agent-kanban-runner
git commit -m "fix(kanban): unify instance_home via yi-agent-paths and fix resident default_dir"
```

---

### Task 4: 迁移 `yi-agent-tools`、`yi-agent-app-server`、`desktop/src-tauri` 与进度文档

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/config.rs:168-190`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchman.rs:35-55`
- Modify: `desktop/src-tauri/Cargo.toml`
- Modify: `desktop/src-tauri/src/bridge.rs:755-785`
- Create: `docs/project-management/yi-agent-paths.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `yi_agent_paths::{instance_home, instance_home_from_env}`.
- Produces: 全仓仅剩单一路径解析实现；`desktop/src-tauri` 保持零 `rusqlite` 依赖。

- [ ] **Step 1: 迁移 `yi-agent-tools` 与 `yi-agent-app-server`**

- `yi-agent-tools/Cargo.toml` 添加 `yi-agent-paths.workspace = true`，`src/web/config.rs:174` 删除私有 `instance_home()`，改调 `yi_agent_paths::instance_home()`。
- `yi-agent-app-server/Cargo.toml` 添加 `yi-agent-paths.workspace = true`，`src/server/watchman.rs:39` `skills_home_from` 改调 `yi_agent_paths::instance_home_from_env(override_home.as_deref(), home).unwrap_or_default()`。

- [ ] **Step 2: 迁移 `desktop/src-tauri/src/bridge.rs`**

- `desktop/src-tauri/Cargo.toml` 添加 `yi-agent-paths = { path = "../../yi-agent-rs/crates/yi-agent-paths" }`。
- `desktop/src-tauri/src/bridge.rs:759` `instance_home_from` 改为直接调用 `yi_agent_paths::instance_home_from_env(override_value.as_deref(), home.as_deref())`；`instance_home()` 保持传入 `dirs::home_dir()` 作为 `home`。

- [ ] **Step 3: 登记项目进度文档**

- 创建 `docs/project-management/yi-agent-paths.md`（按既有模块文档格式，列出三态 `[x]` 与精确 `file.rs:line` 判据）。
- 更新 `docs/project-management/README.md` 模块索引表。

- [ ] **Step 4: 验证依赖树与全量测试并提交**

Run:
```bash
cargo tree -p desktop --manifest-path desktop/src-tauri/Cargo.toml | grep -i rusqlite && exit 1 || true
cargo test --manifest-path desktop/src-tauri/Cargo.toml
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `rusqlite` grep 无输出，所有测试与 `just ci` 全绿。

```bash
git add yi-agent-rs/Cargo.lock yi-agent-rs/crates/yi-agent-tools yi-agent-rs/crates/yi-agent-app-server desktop/src-tauri docs/project-management
git commit -m "refactor(paths): migrate tools, app-server, and desktop bridge to yi-agent-paths"
```
