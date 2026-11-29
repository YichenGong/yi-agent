# yi-agent-lifecycle

## 模块说明

共享的**运行时生命周期控制协议**。它同时被桌面壳（Tauri）和 runtime 侧链接，因此
必须保持极轻：无 Tokio、无 SQLite、无 `yi-agent-core`、无 provider。设计见
[2026-11-02-shared-daemon-lifecycle-and-upgrade-design.md](../superpowers/specs/2026-11-02-shared-daemon-lifecycle-and-upgrade-design.md)，
实施计划见 [2026-11-02-shared-daemon-lifecycle-and-upgrade.md](../superpowers/plans/2026-11-02-shared-daemon-lifecycle-and-upgrade.md)。

## 范围边界

**做什么：**
- `types.rs`：线协议 DTO 与身份类型（`RuntimeScope`、`ArtifactIdentity`、
  `RuntimeIdentity`、`ClientGrant`、`RootAuthorization`、`OperationStatus`、
  `ReclaimResult`、`BundledArtifactManifest`）
- `codec.rs`：4 字节大端长度头 + JSON 体的有界帧，协议版本在帧内
- `deadline.rs`：单次操作的总预算，时间源为可注入的单调 `Clock`
- `client.rs`：阻塞式控制通道客户端（供桌面壳的专用 I/O worker 使用）

**不做什么：**
- 不做租约状态机（Task 4 加入 `leases.rs`）、不做服务端（supervisors 的 guardian）
- 不链接数据库或模型层——这是硬约束，见下方依赖守卫
- 不承担业务 RPC：业务仍走 `yi-agent-store` 原有 socket

## 关键不变量

- **帧上限包含 4 字节头**：`MAX_CONTROL_FRAME = 16384`，最大合法 body 为
  `16384 - 4`。解码在分配 body **之前**校验长度。
- **身份是字符串，不是 PID**：PID 会被复用，不能区分「登记的那次运行」和「继承了
  该号码的后续进程」。
- **凭据只出现在 `ClientGrant`**：`ClientGrant` 与 `RootAuthorization` 的 `Debug`
  是手写的，凭据一律打印为 `<redacted>`；结构化错误不回显凭据。
- **单一总预算**：`Deadline` 贯穿一次操作的所有 I/O，`clamp` 只取「请求值」与
  「剩余量」的较小者，不允许每对象各自计时从而随对象数相乘。
- **未知操作返回 `Unsupported`**，绝不静默成功。

## Features

- [x] 轻量 crate 注册进 workspace，依赖守卫成立 — `yi-agent-rs/Cargo.toml` 的 `members` 与 `[workspace.dependencies]` 均含 `yi-agent-lifecycle`；`[dependencies]` 只有 `sha2`，`[dev-dependencies]` 只有 `serde`／`serde_json`／`tempfile`。判据：`cargo tree -p yi-agent-lifecycle` 输出中不含 `rusqlite`、`yi-agent-core`、`tokio`、任何 provider crate。
- [x] canonical scope 解析共享给桌面壳（Task 13）— `scope.rs` 把「一个 runtime 的身份就是它的**规范**目录」留在这里：两个拼写（软链项目、macOS 的 `/var` 与 `/private/var`）必须解析成同一个 scope，否则它们各开一个 socket 却共用一个数据库。首启时 runtime 目录还不存在，故 `canonicalize_allowing_missing`（`crates/yi-agent-lifecycle/src/scope.rs:120`）规范化**最深的已存在祖先**再补回缺失尾巴。搬到本 crate 的理由是可链接性：桌面壳必须算出同一个 runtime 目录，而它刻意不链 supervisors（那里带 store ⇒ SQLite）。guardian 控制 socket 的 `GUARDIAN_SOCKET_FILE` / `control_path` 已随托管运行时删除，本 crate 现在只保留 scope 与 deadline。判据：`cargo test --all-features -p yi-agent-lifecycle --lib`（`scope::tests` 20 例，覆盖同目录两种拼写、缺失尾巴、`/var`↔`/private/var`、`runtime_directory` 的 `YI_AGENT_RUNTIME_DIR` 覆盖）；`cargo tree --manifest-path desktop/src-tauri/Cargo.toml | grep -c rusqlite` 为 0。
- [x] git linked worktree 与主仓库共享同一 runtime scope（`scope::runtime_project_root` / `linked_worktree_main_root` / `default_runtime_directory`）— 看板卡片在 `<项目>/.worktrees/kanban/<slug>` 起会话时，旧实现把该 worktree 当成一个**新项目**：`project_key` 取 worktree 路径、runtime 目录取 `<worktree>/.yi-agent/runtime`，于是冷启了第二个 daemon，而桌面壳只为主仓库 scope 登记过状态，新 daemon 的 `AttachApplicationRoot` 被拒。修复：`runtime_project_root`（`crates/yi-agent-lifecycle/src/scope.rs:44`）把 linked worktree（及其任意子目录）解析到所属主检出——纯文件读取，读 `.git` 文件首行 `gitdir:` 与 `<gitdir>/commondir`，**不起 `git` 子进程**（本 crate 被桌面壳链接，必须保持轻量）。安全边界逐条保持原样：普通仓库（`.git` 是目录）、非 git 目录、submodule（无 `commondir`）、bare 仓库全部返回原路径；`YI_AGENT_RUNTIME_DIR` 仍是最高优先级。判据：`cargo test --all-features -p yi-agent-lifecycle --lib`（`runtime_project_root` 的 linked worktree／子目录／普通仓库／submodule／bare 五臂）；原先此条另引的 `cargo test -p yi-agent --bin yi-agent --lib` 已随托管运行时删除。设计见 [spec](../superpowers/specs/2026-11-27-worktree-shared-runtime-scope-design.md)、[plan](../superpowers/plans/2026-11-27-worktree-shared-runtime-scope.md)。
- [x] socket 路径的实例级隔离与超长名回退 — `scope::socket_directory`（`scope.rs:186`）与 `daemon_socket`（`scope.rs:193`）把内嵌 daemon 的 socket 放在实例目录下，`instance_home_from_env`（`scope.rs:241`）支持 `YI_AGENT_INSTANCE_HOME` 覆盖，`MAX_SOCKET_PATH_BYTES`（`scope.rs:27`）是 `sun_path`（macOS/BSD 104 字节）下可接受的路径上限。判据：`cargo test --all-features -p yi-agent-lifecycle --test daemon_socket_contract`（3 passed）。
- [x] 单一总预算在注入时钟下可测 — `deadline.rs::Deadline`（`crates/yi-agent-lifecycle/src/deadline.rs:62`）贯穿一次操作的所有 I/O，`Clock`（`:23`）可注入，`MonotonicClock`（`:29`）为生产实现；`clamp` 只取「请求值」与「剩余量」的较小者，不允许每对象各自计时从而随对象数相乘。判据：`cargo test --all-features -p yi-agent-lifecycle --lib deadline`。

## 已放弃（托管运行时控制协议，2026-11-29）

以下每一项都曾是本 crate 的一部分，随 remove-managed-runtime Phase 3/4 整体删除（guardian 与受管通道不复存在，运行时可嵌入即自持守护）。保留作为历史记录。

- [-] 有界帧编解码（`codec.rs`：4 字节大端长度头 + JSON 体）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 恰好到顶的一帧被接受、超一字节被拒（`control_codec.rs`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 编码侧不会写出撒谎的长度头（`encode` 的 `MAX_CONTROL_FRAME` 校验）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 控制客户端在真实 Unix socket 上往返且受预算约束（`client.rs`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 凭据不进 `Debug`（`ClientGrant` / `RootAuthorization` / `ControlRequest`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 空预算在碰 socket 之前就被拒绝（`client.rs::expired`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] `Unsupported` 不被当成成功（`ControlResponse::Unsupported`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 可移植的 bundle 清单类型（`types.rs::BundledArtifactManifest`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 前端租约状态机（`leases.rs`，纯内存、时间可注入）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 前端租约的客户端侧（`client.rs::FrontendLease`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 预览／确认 DTO 与一次性确认状态机（Task 14）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 租约表提供影响快照所需的观测（Task 14）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 预览／确认／状态客户端方法与本地桌面壳入口（Task 16）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 桌面壳的只读状态与本地重启控制命令（Task 16）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 壳把「自己配套的产物身份」经本地握手交给 app-server（Task 16）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 受管进程 spawn 客户端（`managed/{client,fdpass}.rs`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] 控制协议可以向前端签发私有 spawn 通道（Task 11／12／18 的接线前提）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] `Wait` 的预算随请求传递，不再借用通道读超时 — **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] guardian 感知启动者退出，且测试不再留下孤儿 guardian — **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。
- [-] guardian 控制 socket 不再因 `sun_path` 超长而静默起不来（深路径项目）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。（同名场景改由上面的 `socket_directory` / `daemon_socket` 覆盖内嵌 daemon socket）
- [-] 租约作为独立的 attach 授权来源（`ClientLeased`）— **已放弃（2026-11-29，remove-managed-runtime Phase 3/4）**：该能力随托管运行时整体删除。

