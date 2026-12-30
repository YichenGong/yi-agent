# 看板常驻登记遗漏与多项目活动配额 N 倍放大修复设计

## 1. 背景与问题陈述

在多项目同时启用 Superpowers 看板的真实排障现场（`yi-agent` 与 `codex-ces` 共用同一桌面 `app-server` 宿主）中，暴露出两个紧密关联的缺陷：

### 1.1 问题 A：桌面端 `kanban/add` 添加看板后未写入 `~/.yi-agent/resident-daemons.json`

- **现象**：在桌面端为新项目点击「添加看板」后，`.yi-agent/supervisors/superpowers-kanban.json` 与 `.yi-agent/superpowers-kanban/added.json` 正常落盘，项目 daemon 正常在线，`yi-agent kanban add` 入队成功；但卡片永久卡在 `queued`，宿主 `app-server` 从未向该项目发起过 `driver/next` 轮询，项目下也没有 `session-driver.lock` 与 `observations.json`。
- **根因**：
  1. 宿主驱动循环 `poll_driver_projects_blocking`（`crates/yi-agent-app-server/src/server/driver/tick.rs:242`）以 `yi_agent_store::resident::list(resident_dir)` 作为唯一轮询源；
  2. 插件侧 `BoardService::lifecycle_create`（`crates/yi-agent-kanban-runner/src/service/mod.rs:663-668`）在受管模式（`self.managed == true`）下刻意跳过 `resident::require`，将登记责任交由宿主；
  3. 宿主侧 `kanban/add` RPC（`crates/yi-agent-app-server/src/rpc/kanban/mod.rs:44-116`）仅调用 `install_project`（写 supervisor 清单 + `added.json`）并拉起 daemon，全程漏掉了 `yi_agent_store::resident::require`；对称地，`kanban/remove`（`rpc/kanban/mod.rs:122-166`）也漏掉了 `yi_agent_store::resident::release`。
  4. 历史上已有项目能被轮询，只是因为经过了旧表迁移（`server/migration.rs`）或 TUI `/kanban start`（`tui/kanban_client.rs:693`）。

### 1.2 问题 B：同一宿主驱动 N 个常驻项目时，全机活动计数被放大 N 倍锁死配额

- **现象**：手工将 `codex-ces` 补录进 `resident-daemons.json` 后，宿主恢复轮询；但 `~/.yi-agent/superpowers-kanban/activity/` 下同时出现两个持 `flock` 的活实例文件（`codex-ces` 与 `yi-agent` 的 `kanban-<hash>-<pid>.activity`），内容均写入全机运行会话数 `5`，`observe_machine().total()` 求和得到 `10`（上限 `max_tasks = 5`），导致仅运行 3 个会话时 `3 * 2 = 6 >= 5` 即锁死全机配额。
- **根因**：**活动表的计数粒度（per-host）与发布者粒度（per-project daemon）错配**：
  1. 宿主在 `prepare_driver_poll`（`server/driver/tick.rs:180`）计算整个 `app-server` 进程的 `sessions_running = running_sessions(threads)`，并在 `poll_driver_projects_blocking` 中将这份**全机/宿主级**计数下发给每个托管项目的 `driver/next`；
  2. 每个项目看板拥有独立的 `kanban-runner` 进程和 `state_dir`，在 `service/driver_step.rs:253` 中直接把这份宿主级 `sessions_running` 传给 `self.publish_activity(...)`，以 `kanban-<sha256(state_dir)[..6]>-<pid>` 为 owner 写盘并持 `flock`；
  3. `quota::observe_machine`（`crates/yi-agent-kanban-runner/src/quota.rs:155-157`）对所有活 `.activity` 文件求和。于是 1 个宿主托管 N 个项目时，同一份 `sessions_running` 被重复计入 N 次。

---

## 2. 目标与非目标

### 目标
1. 宿主侧 `kanban/add` 与 `kanban/remove` 准确维护 `resident-daemons.json`（与 TUI 侧使用同一路径规范化规则与 requester 名称）。
2. 宿主启动期自动为历史「已有 `added.json` 但漏登 `resident-daemons.json`」的已知项目补齐登记，用户升级后无需手工改 JSON。
3. 整机活动表（`<quota-domain>/activity/*.activity`）的发布权回归**宿主进程**（每个宿主进程持一把 `flock`、发一行本宿主的 `sessions_running`）；`kanban-runner` 停止以 per-project 身份发布宿主级 `sessions_running`，只做只读观测。
4. 保持跨宿主并发限流语义（例如桌面 `app-server` 与独立无头 `kanban-host` 并存时，两宿主各自发布 1 行，求和等于整机真实运行数）以及对旧宿主的向后兼容（`observed.total().max(reported)`）。

### 非目标
- 不改变 `resident-daemons.json` 的磁盘 schema。
- 不改变 `<quota-domain>/activity/<owner>.activity` 的磁盘路径与 `flock` 探活协议。
- 不修改 `kanban/add`、`kanban/remove` 或 `driver/next` 的外部 JSON-RPC 线协议字段。
- 不新增任何外部 crate 依赖（不触碰 `Cargo.toml` 依赖树与 MSRV）。

---

## 3. 详细设计

### 3.1 问题 A 修复：宿主统一维护 `resident-daemons.json`

#### 3.1.1 规范化项目键辅助函数
在 `crates/yi-agent-app-server/src/rpc/kanban/mod.rs` 新增私有辅助函数（与 `crates/yi-agent/src/tui/kanban_client.rs:772` 同口径）：

```rust
pub(crate) fn resident_key(project: &Path) -> PathBuf {
    project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf())
}
```

请求者名统一复用 `crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER`（`"superpowers-kanban"`）。

#### 3.1.2 `kanban/add` 登记常驻
- 保持 `install_project(project: &Path, kanban_bin: &Path)` 签名不变（它是纯项目目录操作，被 TUI 无头模式复用；无头模式由 `kanban-host` 管理而非写桌面常驻表）。
- 在 `kanban/add` RPC 臂中（`rpc/kanban/mod.rs`），`install_project` 成功之后、触发 `wake_project_daemon` 之前，调用：
  ```rust
  let key = resident_key(Path::new(project));
  if let Err(error) = yi_agent_store::resident::require(
      state.resident_dir,
      &key,
      crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
  ) {
      tracing::warn!(
          project,
          error = %error,
          "failed to register resident project after kanban/add"
      );
      state
          .err(
              id,
              crate::protocol::RpcError::internal(format!(
                  "看板已装配但常驻登记失败：{error}"
              )),
          )
          .await?;
      return Ok(Flow::Continue);
  }
  ```
- **错误策略**：`resident::require` 失败时不得静默返回 `ok: true`（否则用户看到成功但卡片永久 `queued`）。清单与 `added.json` 已落盘且 `install_project` 幂等，返回明确错误便于排查和重试。

#### 3.1.3 `kanban/remove` 释放常驻
- 在 `kanban/remove` RPC 臂中，`uninstall_project` 成功之后，调用 `resident::release`：
  - 先对 `resident_key(Path::new(project))` 执行 `release`；
  - 若原始 `Path::new(project)` 与 `key` 不同（例如历史通过非规范路径或 symlink 写入），再对原始路径补一次 `release`。
- **错误策略**：释放失败只打 `tracing::warn!`，不翻转已完成的移除结果（清单与 `added.json` 已删除，与 TUI `stop_project_kanban_in` 一致）。

#### 3.1.4 启动期存量自愈
- 在 `crates/yi-agent-app-server/src/server/transport/mod.rs` 启动流程中，紧随 `sweep_orphan_manifests` 和 `upgrade_added_manifests` 之后，新增辅助函数 `reconcile_added_resident_registrations(projects: &[PathBuf], resident_dir: &Path) -> usize`：
  - 遍历 `projects`（即 `orphan_projects`：所有已登记 workspace + 宿主 workdir）；
  - 对每个 `crate::kanban_install::is_added(project)` 为 `true` 的项目，检查 `resident_key(project)` 是否已在 `resident_dir` 登记（或直接幂等调用 `resident::require`）；
  - 为避免每次启动无谓写盘，先读取当前 `yi_agent_store::resident::entries(resident_dir)`，仅对缺失 `SUPERPOWERS_KANBAN_REQUESTER` 的已添加项目调用 `resident::require`。
  - 单项目失败记 `tracing::warn!`，不阻断启动。

---

### 3.2 问题 B 修复：活动表共享化与宿主进程级发布

#### 3.2.1 将活动表协议下沉至 `yi-agent-store::activity`
- `yi-agent-store` 已被 `yi-agent-app-server` 与 `yi-agent-kanban-runner` 共同依赖，且已包含 `yi-agent-paths` 与 `sha2 = "0.10"`，零新增依赖。
- 新增 `crates/yi-agent-store/src/activity.rs`（并在 `crates/yi-agent-store/src/lib.rs` 导出 `pub mod activity;`），迁入原 `crates/yi-agent-kanban-runner/src/quota.rs` 的全部核心类型与函数：
  - `QuotaDomain`：
    - `QuotaDomain::resolve(home: &Path) -> Option<QuotaDomain>`（`home.join(".yi-agent").join("superpowers-kanban")`）
    - 新增 `QuotaDomain::from_instance_home(instance_home: &Path) -> QuotaDomain`（`instance_home.join("superpowers-kanban")`），供已持有 `resident_dir` / `instance_home` 的宿主使用，确保测试环境严格隔离在 `Harness::resident_dir` 内、绝不污染真实 `$HOME`；默认生产环境下 `instance_home == $HOME/.yi-agent`，与 `resolve(&os_home)` 指向完全一致的目录。
    - `leases_dir(&self) -> PathBuf`、`activity_dir(&self) -> PathBuf`
  - `ActivityClaim`、`LocalActivity`、`MachineActivity`、`observe_machine`
- `crates/yi-agent-kanban-runner/src/quota.rs` 改为薄重导出：`pub use yi_agent_store::activity::*;`，保持 `yi-agent-kanban-runner` 内部所有既有引用（`lease.rs`、`service/quota.rs`、`service/mod.rs`、`dispatch.rs` 等）无缝兼容。

#### 3.2.2 宿主进程在驱动循环中按宿主粒度发布 `LocalActivity`
- **Owner 命名**：每个宿主进程（桌面 `app-server` 或单项目 `kanban-host`）各自持有一个 `Option<yi_agent_store::activity::LocalActivity>`，其 owner 为：
  ```rust
  // 同一进程内即使测试并发跑多个宿主实例，也用单调递增序号避免同 PID 撞名导致 flock Contended
  let seq = HOST_ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed);
  let owner = format!("host-{}-{seq}", std::process::id());
  ```
  说明：带进程 PID 便于运维排障定位活进程；带进程内单调序号避免同一测试二进制内并行启动多个 `app-server` `Harness` 时因同 PID 撞名被 `LocalActivity::publish` 拒绝。
- **零阻塞搬运（复刻 `driver_locks` 的 move-in / move-out 模式）**：
  - 在 `crates/yi-agent-app-server/src/server/driver/tick.rs` 中：
    - `DriverPollInput` 新增字段 `host_activity: Option<yi_agent_store::activity::LocalActivity>`；
    - `DriverPollOutcome` 新增字段 `host_activity: Option<yi_agent_store::activity::LocalActivity>`；
    - `prepare_driver_poll` 接收 `host_activity: &mut Option<LocalActivity>`，通过 `host_activity.take()` 搬入 `DriverPollInput`；
    - 在 `poll_driver_projects_blocking` 入口处、**轮询任何项目之前**：
      - 当存在至少一个待轮询项目（`!projects.is_empty()`）或已持有 `host_activity` 时，按 `QuotaDomain::from_instance_home(resident_dir)` 惰性初始化 `host_activity` 并调用 `publish(sessions_running)`（失败只记 `tracing::warn!`，绝不中断轮询）；
      - 当 `projects.is_empty()` 且未持有活动行时，不凭空创建文件；若之前持有过但所有常驻项目已被移除，调用 `publish(0)` 或直接 `host_activity = None`（释放 `flock`）。释放 `flock` 更干净：不再驱动任何看板项目时，不再占活动表条目。
    - `poll_driver_projects` 返回 `DriverPollOutcome` 时将 `host_activity` 原样带回；主循环收到 outcome 后放回局部变量 `*host_activity = outcome.host_activity;`。
    - 宿主进程退出时，局部变量被 `Drop`，内核自动释放 `flock`。
- **双宿主路径全覆盖**：
  - 桌面主循环 `crates/yi-agent-app-server/src/server/transport/mod.rs`：持有 `let mut host_activity = None;`，传给 `prepare_driver_poll` 并在收到 `driver_poll_rx` 时放回。
  - 单项目无头宿主 `crates/yi-agent-app-server/src/server/driver/single_project.rs`：持有 `let mut host_activity = None;`，传给 `driver_tick_for_projects`；进入 `DrainForDesktop` / 退出时释放 `host_activity`（桌面端接管后由桌面宿主单独发布，避免交接期双计）。

#### 3.2.3 插件侧停止以 per-project 身份发布宿主级 `sessions_running`
- `crates/yi-agent-kanban-runner/src/service/driver_step.rs`：
  - 删除第 253 行 `self.publish_activity(sessions_running.unwrap_or(0));`。
- `crates/yi-agent-kanban-runner/src/service/quota.rs`：
  - 删除 `publish_activity` 与 `instance_owner_prefix`；
  - 保留 `launch_budget`、`machine_usage` 与 `quota_domain`。
  - `machine_usage` 逻辑保持 `observed.total().max(reported.unwrap_or(0))`：
    - 新宿主下：`observed.total()` = 所有活宿主发布之和（1 个宿主托管 N 个项目时只有 1 行 = `k`，2 个宿主分别跑 `k1`、`k2` 时求和 = `k1 + k2`），`reported` = 本宿主 `k`，取 `max` 精确且防漏；
    - 旧宿主下（未发布 `host-*.activity`）：`observed.total()` = 0，取 `max(0, reported)` 退回 `reported`，保持向后兼容。
- `crates/yi-agent-kanban-runner/src/service/mod.rs`：
  - 删除 `BoardService.activity` 字段和 `lock_activity` 方法，并同步更新顶部锁顺序文档注释。

---

## 4. 升级与兼容性说明

- 若用户在升级 `yi-agent` 二进制后尚未重启已在运行的旧版 `yi-agent kanban run` daemon，旧 daemon 仍会继续写 `kanban-<hash>-<pid>.activity`，与新版 `app-server` 写的 `host-<pid>-<seq>.activity` 短暂叠加。按标准升级要求重启旧 `kanban run` daemon（`pkill -f "yi-agent kanban run"`，监督器会自动以新二进制拉起）后，旧 `flock` 立即释放并变为 `dead_claims`，活动表立刻收敛为每宿主 1 行。

---

## 5. 验收判据

1. **问题 A（RPC + 自愈）**：
   - 调用 `kanban/add` 后，`resident-daemons.json` 包含该项目的规范路径且 `required_by` 含 `"superpowers-kanban"`；
   - 调用 `kanban/remove` 后，该项目从 `resident-daemons.json` 移除（同时清理规范路径与原始路径）；
   - 启动 `app-server` 时，已有 `added.json` 但缺失登记的已知 workspace 自动补入 `resident-daemons.json`，且重复启动幂等不重复写盘。
2. **问题 B（整机活动表）**：
   - 单个 `app-server` 驱动 2 个常驻项目且全机运行 3 个会话（上限 5）时，`<quota-domain>/activity/` 下只有 1 个活 `.activity` 文件且内容为 `3`，`observe_machine().total() == 3`，两块看板各自计算得到的 `launch_budget == 2`（不再被放大为 6 锁死）；
   - 两个独立宿主分别报告 2 和 1 个运行会话时，`observe_machine().total() == 3`；
   - 任一宿主退出/Drop 后，`observe_machine().total()` 有界收敛扣除该宿主计数。
3. **CI 门禁**：
   - `yi-agent-rs/` 下 `cargo fmt --all` 与 `just ci-fast` / `just ci` 全绿。
