# `yi-agent-paths` 零依赖路径单源化设计规范

日期：2026-12-13  
状态：Approved

## 1. 背景与问题

当前仓库中 `instance_home()` / `YI_AGENT_HOME` / `YI_AGENT_INSTANCE_HOME` 的解析逻辑存在 **1 个规范实现 + 7 个独立副本 + 1 个退化实现**：

| 位置 | 现状 |
|---|---|
| `yi-agent-store/src/scope.rs:245` / `:224` | 规范实现（二源 `instance_home_from_env` + 三源 `instance_home_for_sockets`） |
| `yi-agent-flags/src/store.rs:49` | 独立副本（避 `rusqlite`，靠 dev-dep 对照测试锁住） |
| `yi-agent-kanban-core/src/layout.rs:44` | 独立副本（无跨 crate 对照测试） |
| `yi-agent-kanban-ipc/src/daemon_socket.rs:71` | 独立三源副本（`contracts/fixtures/daemon-socket.json` 锁住） |
| `yi-agent-kanban-runner/src/service.rs:38` | 独立副本（无对照测试） |
| `yi-agent-tools/src/web/config.rs:174` | 独立副本（注释明确为避开 `rusqlite`） |
| `yi-agent-app-server/src/server/watchman.rs:39` | 独立副本 `skills_home_from`（空路径回退而非 `Option`） |
| `desktop/src-tauri/src/bridge.rs:759` | 独立副本（额外规则：纯空白覆盖视为未设置；用 `dirs::home_dir()`） |
| `yi-agent-kanban-runner/src/resident.rs:24` | **真实缺陷**：`default_dir()` 仅读 `HOME`，忽略 `YI_AGENT_HOME`，导致多实例并存时 `resident-daemons.json` 落点与宿主 `yi-agent-store::resident::default_dir()` 不一致 |

### 历史原因与当前解禁条件

1. 各轻量 crate 及桌面壳避开 `yi-agent-store`，是为了不链入 `rusqlite`（`bundled` SQLite C 源码）与 `tokio`。
2. `desktop/src-tauri/Cargo.toml:53` 已通过相对路径依赖 `yi-agent-flags`，跨 workspace path 依赖已有先例。
3. `yi-agent-kanban-ipc` 早期"禁止依赖任何 `yi-agent-*`"的独立插件发布约束已于 2026-11-26 并入主 workspace 后解除。

## 2. 全局约束（Global Constraints）

- **零第三方依赖**：`yi-agent-paths` 仅使用 Rust `std`（`std::env`、`std::path`、`std::ffi`），`[dependencies]` 必须为空。
- **MSRV**：继承 workspace `rust-version = "1.89"` 与 `edition = "2024"`。
- **桌面壳体积约束**：`desktop/src-tauri` 依赖树中不得新增 `rusqlite`、`tokio` 或任何第三方 crate。
- **空白覆盖统一语义**：纯空白字符串（`s.trim().is_empty()`）在 `YI_AGENT_HOME` 与 `YI_AGENT_INSTANCE_HOME` 中一律视为**未设置**，回退到下一优先级。
- **契约测试保留**：`contracts/fixtures/daemon-socket.json` 与 `yi-agent-kanban-ipc` 的跨进程对照测试必须继续通过。
- **项目进度文档同步**：按 `CLAUDE.md` 规定，新增 crate 必须在同一 PR/commit 中新增 `docs/project-management/yi-agent-paths.md` 并在 `docs/project-management/README.md` 登记。

## 3. 设计方案

### 3.1 新建 crate：`yi-agent-rs/crates/yi-agent-paths`

加入 `yi-agent-rs/Cargo.toml` 的 `workspace.members` 与 `workspace.dependencies`：
`yi-agent-paths = { path = "crates/yi-agent-paths" }`。

对外 API（`src/lib.rs`）：

```rust
pub const INSTANCE_DIR_NAME: &str = ".yi-agent";
pub const ENV_INSTANCE_HOME: &str = "YI_AGENT_INSTANCE_HOME";
pub const ENV_HOME_OVERRIDE: &str = "YI_AGENT_HOME";

/// 读取 `HOME` 环境变量，仅当存在且非纯空白时返回 `Some(PathBuf)`。
pub fn os_home() -> Option<PathBuf>;

/// 二源解析：`YI_AGENT_HOME` > `HOME`。
///
/// - `override_value` 若存在且非纯空白（按 UTF-8 trim 检查；非 UTF-8 非空原样保留）：
///   - 若末级分量等于 `.yi-agent`，原样返回；
///   - 否则追加 `.yi-agent`。
/// - 否则使用 `home.map(|h| h.join(".yi-agent"))`。
pub fn instance_home_from_env(
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf>;

/// 三源解析：`YI_AGENT_INSTANCE_HOME`（原样，不追加 `.yi-agent`）> `YI_AGENT_HOME` > `HOME`。
///
/// 每一级均忽略空字符串与纯空白字符串。
pub fn instance_home_from_values(
    instance_home: Option<&OsStr>,
    override_value: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf>;

/// 使用当前进程环境的二源解析。
pub fn instance_home() -> Option<PathBuf>;

/// 使用当前进程环境的三源解析（socket 专用）。
pub fn instance_home_for_sockets() -> Option<PathBuf>;

/// 在 `instance_home()` 下拼接相对路径。
pub fn home_join(rel: impl AsRef<Path>) -> Option<PathBuf>;
```

非 UTF-8 `OsStr` 判定规则：
- 若 `val.to_str()` 为 `Some(s)`：`!s.trim().is_empty()` 才视为有效；
- 若 `val.to_str()` 为 `None`：`!val.is_empty()` 视为有效（不丢失合法非 UTF-8 Unix 路径）。

### 3.2 各 crate 迁移清单

1. **`yi-agent-store`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/scope.rs`：`instance_home_from_env`、`instance_home_for_sockets` 转发到 `yi_agent_paths`，保留既有签名。
   - `src/paths.rs`：`os_home`、`instance_home`、`home_join` 转发到 `yi_agent_paths`。
   - 补充纯空白 `YI_AGENT_HOME="   "` 回退到 `HOME` 的单元测试。
2. **`yi-agent-flags`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/store.rs:49` 删除私有 `instance_home` 副本，改调 `yi_agent_paths::instance_home()`。保留 `:217` 的跨 crate parity test。
3. **`yi-agent-kanban-core`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/layout.rs:44` `instance_home` 转发到 `yi_agent_paths::instance_home()`。
4. **`yi-agent-kanban-ipc`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/daemon_socket.rs:71` `instance_home_from_values` 内部调用 `yi_agent_paths::instance_home_from_values`，仅保留 `Option -> Result<PathBuf, DaemonSocketError>` 映射。
5. **`yi-agent-kanban-runner`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/service.rs:38` 删除私有 `instance_home_from_env`，改调 `yi_agent_paths::instance_home()`。
   - **修复 bug**：`src/resident.rs:24` `default_dir()` 改调 `yi_agent_paths::instance_home()`，并新增回归测试验证 `YI_AGENT_HOME` 生效。
6. **`yi-agent-tools`**：
   - `Cargo.toml` 添加 `yi-agent-paths.workspace = true`。
   - `src/web/config.rs:174` 删除私有 `instance_home()`，改调 `yi_agent_paths::instance_home()`。
7. **`yi-agent-app-server`**：
   - `src/server/watchman.rs:39` `skills_home_from` 改调 `yi_agent_paths::instance_home_from_env(override_home.as_deref(), home).unwrap_or_default()`（保留 `PathBuf` 签名）。
8. **`desktop/src-tauri`**：
   - `Cargo.toml` 添加 `yi-agent-paths = { path = "../../yi-agent-rs/crates/yi-agent-paths" }`。
   - `src/bridge.rs:759` `instance_home_from` 委托给 `yi_agent_paths::instance_home_from_env`；`instance_home()` 继续传入 `dirs::home_dir()` 作为 `home` 参数（保留 `HOME` 缺失时回退 passwd 的能力）。
   - `sidecar_cwd_from`（`:787`）与 `remote/argv.rs:16`（远端路径）职责不同，保持原样。

## 4. 非目标（Non-Goals）

- 不改动 `desktop/src-tauri/src/remote/argv.rs:16` 的远端 `$HOME/.yi-agent/bin/...` 路径构造。
- 不改变 `yi-agent-store::paths` 现有公开函数签名，避免牵连其余消费方。
- 不在 `yi-agent-paths` 中引入 `dirs` crate（保持绝对零依赖）。

## 5. 验证标准

- `cargo tree -p desktop --manifest-path desktop/src-tauri/Cargo.toml` 不含 `rusqlite`。
- `yi-agent-paths` 单元测试覆盖：无环境变量、仅 `HOME`、`HOME` 纯空白、`YI_AGENT_HOME` 带/不带 `.yi-agent` 后缀、`YI_AGENT_HOME` 空串与纯空白、三源 `YI_AGENT_INSTANCE_HOME` 优先级与纯空白回退。
- `yi-agent-kanban-runner::resident::default_dir` 测试验证设置 `YI_AGENT_HOME` 后落点与 `yi-agent-store::resident::default_dir` 一致。
- `yi-agent-rs` 下 `just ci` 全绿，且 `desktop/src-tauri` 下 `cargo test` 全绿。
