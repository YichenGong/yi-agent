# TUI 启动当前项目看板设计

- 日期：2026-12-13
- 状态：Draft（待用户审阅）

## 1. 背景与目标

当前看板能力存在明显不对等：只有在桌面端（`app-server`）才能为一个项目装配并启动看板；TUI 里的 `/kanban` 弹窗与斜杠命令只能只读看盘、切开关与操作合并，若项目从未启动过看板或服务未运行，用户无法在 TUI 内启动它。

本设计的目标：
1. **在 TUI 中支持为当前项目（`workdir`）启动和停止看板**，覆盖 `/kanban` 弹窗和 `/kanban` 斜杠命令。
2. **纯 TUI 环境下排队卡片可直接自动拉起并执行 LLM 会话**，不依赖桌面端存在。
3. **多 TUI 窗口共享存活，全关即停**：只要当前项目至少还有一个 TUI 窗口活着，看板和运行中的卡片会话就无缝继续；所有 TUI 窗口都退出（含崩溃）后，TUI 启动的看板宿主优雅停机。
4. **与桌面端自然协作、零双驱动冲突**：
   - 桌面端已在线时，TUI 不另起宿主，直接装配并交由桌面端驱动；
   - 仅 TUI 在线时，TUI 拉起项目级轻量无头宿主；
   - 先有 TUI 起看板、后打开桌面端时，TUI 宿主执行「排空让位（Drain & Yield）」：停接新卡、等正在执行的 turn 落盘、登记到常驻表后退出，由桌面端无缝接管。
5. **架构尽可能简洁**：复用 `app-server` 现有装配契约与通用会话驱动内核（`driver_tick` + `ServeLauncher`），用 OS `flock` 协调生命周期，不引入心跳协议或重复的会话引擎。

### 非目标
- 不支持在 TUI 中通过路径参数启动其他项目的看板（只作用于当前 TUI `workdir`）。
- 不改变看板卡片队列与状态机协议（`yi-agent-kanban-runner` 契约保持不变）。
- 不在 TUI 中新增全局看板管理面板（如全机并发配额日历编辑）。

---

## 2. 总体架构

### 2.1 三把 `flock` 锁

全部进程协调收敛到 3 把内核级 `flock` 文件锁，进程崩溃或 `kill -9` 时由内核自动释放，无需心跳或僵尸清理逻辑：

| 锁路径 | 持有者 | 锁模式 | 作用 |
|---|---|---|---|
| `<instance_home>/app-server.lock` | 桌面端 `app-server`（运行期全程持有） | `LOCK_EX` | 权威标识「桌面端当前在线」；TUI 启动看板前和 `kanban-host` 每拍用 `LOCK_EX \| LOCK_NB` 非阻塞探测。 |
| `<runtime_dir>/tui-kanban.lease` | 当前项目的每个 TUI 窗口（启动时获取、退出时释放） | `LOCK_SH` | 多 TUI 存活引用。`kanban-host` 每拍用 `LOCK_EX \| LOCK_NB` 探测：拿不到说明仍有至少 1 个 TUI 存活；拿到说明全部 TUI 已退出。 |
| `<runtime_dir>/session-driver.lock` | 正在驱动该项目的宿主（桌面端或 `kanban-host`） | `LOCK_EX` | 保证同一项目任意时刻至多一个宿主调用 `driver/next`，杜绝双驱动抢卡。 |

> 另用 `<runtime_dir>/tui-kanban-host.lock`（`LOCK_EX`）保证单个项目至多存在一个 `kanban-host` 实例，多次 `/kanban start` 幂等复用。

### 2.2 核心组件关系

```
┌──────────────────┐   LOCK_SH (tui-kanban.lease)
│  TUI 窗口 1..N    ├───────────────────────────────┐
│  (/kanban start) │                               ▼
└────────┬─────────┘          ┌──────────────────────────────────────────┐
         │ 1. 装配清单+added   │  yi-agent kanban-host --project <dir>    │
         │ 2. 探测桌面端       │  (setsid 脱离单个 TUI 进程组)             │
         │                    │                                          │
         ├─ 桌面端在线 ───────┼─► 不起 kanban-host                       │
         │                    │   登记 resident + 唤醒项目 daemon        │
         │                    │   桌面端 app-server <=3s 内自动接管       │
         │                    │                                          │
         └─ 桌面端不在线 ─────┼─► 拉起 kanban-host                       │
                              │   ├─ 单实例锁 tui-kanban-host.lock       │
                              │   ├─ 内嵌项目 daemon + Supervisor        │
                              │   │   └─ 拉起并守护 `yi-agent kanban run` │
                              │   ├─ 复用 app-server 单项目驱动循环       │
                              │   │   └─ 持 session-driver.lock 跑 driver_tick │
                              │   └─ 每 1s 检查：                        │
                              │       (a) tui-kanban.lease 是否全释放    │
                              │       (b) app-server.lock 是否已被占用   │
                              └──────────────────────────────────────────┘
```

---

## 3. 详细设计

### 3.1 看板装配与卸载（共享桌面端契约）

将 `yi-agent-app-server::rpc::kanban` 中已有且经过测试的装配/卸载函数公开（从 `pub(crate)` 提升为 `pub`），供 TUI 与桌面端共用同一份实现：
- `install_project(project: &Path, kanban_bin: &Path) -> Result<(), String>`
  - 先写 `<project>/.yi-agent/supervisors/superpowers-kanban.json`（`always_on: true`, `session_driver: true`），再写 `<project>/.yi-agent/superpowers-kanban/added.json`。
  - **顺序不可反转**：桌面端启动时会执行 `sweep_orphan_manifests` 清理无 `added.json` 的孤儿清单；同时落盘两份文件可确保与桌面端 100% 互通。
- `plan_removal(project: &Path, timeout: Duration) -> RemovalPlan`
- `uninstall_project(project: &Path, board: Option<&serde_json::Value>) -> Result<(), String>`
  - 检查是否有非 `stale` 的 `running` 卡片（有或查询超时 `Busy` 均拒绝并点名卡片 ID）；通过后仅删除清单与 `added.json`，**不碰** `board.json` 与 `inbox/`。

### 3.2 项目级无头宿主：`yi-agent kanban-host`

新增隐藏内部子命令（`#[command(hide = true)]`）：
```
yi-agent kanban-host --project <PATH>
```

启动流程：
1. 解析 `project` 规范路径及 `<runtime_dir>`。
2. 尝试获取 `<runtime_dir>/tui-kanban-host.lock`（`LOCK_EX | LOCK_NB`）；若已被占用，说明该项目的宿主已在运行，直接以 `exit 0` 退出（幂等）。
3. 拉起并保持当前项目的独立 daemon（调用 `yi_agent_supervisors::daemon::ensure_running(&project)`，由项目 daemon 内的 Supervisor 拉起并守护 `yi-agent kanban run`）。
4. 进入 `yi-agent-app-server` 抽出的单项目无头驱动循环 `serve_single_project_driver`：
   - 复用现有 `driver_tick`、`ServeLauncher`、`TurnEvent` 处理与空闲回收；
   - 不起 stdio / ws / relay 传输层；
   - 只针对当前这一个 `project` 驱动，不扫描全机 `resident-daemons.json`。
   - 每 1 秒执行一次生命周期检查，按以下顺序判定：
     1. 看板已卸载（`!kanban_install::is_added(&project)`）：停止驱动，若无桌面端则停掉项目 daemon 后退出；
     2. 桌面端已上线（`app-server.lock` 已被占用）：进入排空让位流程（§3.3 场景 3）；
     3. 全部 TUI 已退出（`tui-kanban.lease` 拿到 `LOCK_EX`）：优雅停机并停掉项目 daemon 后退出（§3.3 场景 2）。

进程脱离方式：
- TUI 通过 `setsid()`（Unix）将 `kanban-host` 拉起在独立会话与进程组中，避免发起启动的 TUI-1 退出或收到终端信号时连带杀死 `kanban-host`。

### 3.3 三种时序的完整状态流转

#### 场景 1：桌面端已在线，TUI 执行启动看板
1. TUI 调用 `install_project(&workdir, &current_exe)`。
2. TUI 探测 `<instance_home>/app-server.lock`：已被占用（桌面端在线）。
3. TUI **不拉起** `kanban-host`，而是：
   - 调用 `yi_agent_store::resident::require(resident_dir, &workdir, "superpowers-kanban")`；
   - 调用 `yi_agent_supervisors::daemon::ensure_running(&workdir)` 唤醒项目 daemon。
4. 等待看板 query socket 就绪（上限 10s），刷新弹窗/返回成功提示。
5. 桌面端 `app-server` 在下一拍（<=3s）扫描到该项目，拿到 `session-driver.lock` 并驱动看板卡片。

#### 场景 2：仅 TUI 在线（无桌面端），TUI 执行启动看板
1. TUI 调用 `install_project(&workdir, &current_exe)`。
2. TUI 探测 `<instance_home>/app-server.lock`：未被占用（无桌面端）。
3. TUI **不写** `resident-daemons.json`（避免 TUI 退出后被未来的独立 watchman 误认为常驻）。
4. TUI 以 `setsid` 方式拉起 `yi-agent kanban-host --project <workdir>`，并等待 query socket 就绪（上限 10s）。
5. `kanban-host` 持有 `<runtime_dir>/session-driver.lock` 并开始每 3 秒执行 `driver_tick`，排队卡片自动创建/推进 LLM 会话。
6. 多 TUI 共存与退出：
   - TUI-1 和 TUI-2 启动时均持有 `<runtime_dir>/tui-kanban.lease` 的 `LOCK_SH`。
   - TUI-1 退出后，TUI-2 仍持有 `LOCK_SH`，`kanban-host` 探测 `LOCK_EX | LOCK_NB` 失败，继续无缝运行（卡片会话不断流）。
   - TUI-2 也退出（或崩溃）后，内核释放最后一把 `LOCK_SH`；`kanban-host` 在 1 秒内的下一次检查拿到 `LOCK_EX`，触发优雅停机：停止 `driver_tick`、通知活跃会话取消并落盘、停止受管的 `superpowers-kanban` 进程，然后退出。

#### 场景 3：先有 TUI 起看板，后打开桌面端（排空让位 Drain & Yield）
1. 桌面端启动并持有 `<instance_home>/app-server.lock`。
2. `kanban-host` 在每 1 秒生命周期检查中发现 `app-server.lock` 已被占用，立即切入 `Draining` 状态：
   - **停止接新卡**：跳过 `driver_tick`（不再调用 `driver/next`）。
   - **登记接管**：调用 `yi_agent_store::resident::require(resident_dir, &project, "superpowers-kanban")`，让桌面端知道该项目需要驱动。
   - **检查活跃 turn**：
     - 若 `running_sessions(&threads) == 0`：立即释放 `session-driver.lock` 并退出（**不杀** `superpowers-kanban`，若 daemon 为本进程内嵌则先通过 `daemon::ensure_running` 或保留独立 daemon 确保看板服务平滑过渡；为保证平滑过渡，见 §3.4）。
     - 若有活跃 turn：继续泵 `TurnEvent` 直到正在执行的这一轮完成并落盘，随后释放 `session-driver.lock` 并退出。
3. 桌面端 `driver_tick` 拿到 `session-driver.lock` 后无缝接管该项目，后续所有卡片会话直接在桌面端实时可见。

### 3.4 Daemon 所有权与平滑让位细节

为了让场景 3（排空让位）和场景 2（TUI 全关即停）同样简洁、不互相打架：
- `kanban-host` 统一使用 `yi_agent_supervisors::daemon::ensure_running(&project)`（独立项目 daemon，即 `yi-agent daemon serve`）来运行 `superpowers-kanban`，而不是把 daemon 内嵌在 `kanban-host` 自己进程里。
- 这样：
  - **场景 3（排空让位）**：`kanban-host` 只需登记 `resident`、释放 `session-driver.lock` 并退出；项目 daemon 和 `superpowers-kanban` 进程 **零重启、零中断**，直接交给桌面端接管。
  - **场景 2（全部 TUI 退出）**：`kanban-host` 拿到 `tui-kanban.lease` 的 `LOCK_EX` 且确认桌面端不在线（`app-server.lock` 未被占用）时，先通知并等待活跃会话收尾，再调用 `yi_agent_supervisors::daemon::stop(&project)` 停掉项目 daemon 及其托管的 `superpowers-kanban`，随后退出。
  - **场景 2 变体（TUI-1 启动时已有独立 daemon，无桌面端）**：若 `kanban-host` 启动时发现桌面端不在，它负责在全 TUI 退出时收尾停掉项目 daemon；若中途桌面端上线，走场景 3 让位，不碰 daemon。

> 这把「daemon 独立进程 + `kanban-host` 管驱动与生命周期策略」拆开后，场景 3 不需要任何进程迁移或重拉，实现最干净。

### 3.5 `app-server` 侧的最小改动

1. **启动持锁**：`app-server` 主入口（`serve`）在 `<instance_home>/app-server.lock` 上获取 `LOCK_EX` 并持有至进程退出（若测试 harness 传入隔离目录则锁在对应隔离目录下，不污染真实环境）。
2. **`driver_tick` 项目锁**：在 `driver_tick` 遍历每个项目前，对 `<runtime_dir>/session-driver.lock` 尝试 `LOCK_EX | LOCK_NB`：
   - 拿到锁：执行本拍 `driver_step`（可将已持有的锁句柄按项目缓存在 `drivers` 或独立 `HashMap<PathBuf, File>` 中，避免每拍重复开关，移除项目或空闲回收时释放）。
   - 拿不到锁（例如 `kanban-host` 正在排空最后一个 turn）：本拍跳过该项目并记 debug 日志，下一拍自动重试，直到 `kanban-host` 退出释放锁后立即接管。
3. **抽出单项目无头入口**：将 `server/transport/mod.rs` 中的 `driver_tick` + `TurnEvent` 泵循环抽成 `pub async fn serve_single_project_driver(...)`，`kanban-host` 直接调用，零逻辑复制。

### 3.6 TUI 交互入口

#### 斜杠命令（`crates/yi-agent/src/tui/slash.rs`）
扩展 `KanbanSlashAction`：
- `/kanban start` → `KanbanSlashAction::StartProject`
  - 执行装配 + 启动（按 §3.3 场景 1/2 自动分流），等 query socket 就绪后向历史区输出一行清晰结果（例如 `当前项目看板已启动（由桌面端驱动）` 或 `当前项目看板已启动`）。
  - 若看板已在线运行，幂等提示 `当前项目看板已在运行`。
- `/kanban stop` → `KanbanSlashAction::StopProject`
  - 调用 `plan_removal` 检查运行中卡片；有 running 卡或查询超时时拒绝并输出原因。
  - 通过后调用 `uninstall_project`（删除清单与 `added.json`），并按当前状态收尾：
    - 若项目在 `resident-daemons.json` 中，同时调用 `resident::release`；
    - 若桌面端不在线，项目内若运行着 `kanban-host`，它会在 1 秒内检测到 `added.json` 消失后自动停掉项目 daemon 并退出（同时 TUI 也可直接等待 `superpowers-kanban` 下线确认完成）；
    - 若桌面端在线，项目 daemon 的 Supervisor 会在 500ms 内检测到清单删除并停止 `superpowers-kanban`。
  - 向历史区输出 `当前项目看板已停止（历史看板数据已保留）`。

更新 `/kanban` 帮助与补全用法字符串：
`[start|stop|list [--all]|on|off|merge <id>|merge-cancel <id>|merge-recover <id> <action-id> [done|needs_you]]`

#### 看板弹窗（`crates/yi-agent/src/tui/kanban_popup.rs`）
- 新增 `KanbanAction::StartProject` 与 `KanbanAction::StopProject`。
- 新增 `PendingConfirm::StopProject`。
- **启动入口**：当 `BoardMode::EmptyNoBoard` 或 `BoardMode::OfflineReadOnly` 时：
  - 空态提示与底部快捷键栏展示 `s 启动看板`；
  - 按 `s` 发送 `KanbanAction::StartProject`，弹窗状态栏显示 `正在启动当前项目看板...`，异步完成后自动触发快照刷新切入 `Online`。
- **停止入口**：当 `BoardMode::Online` 时：
  - 底部快捷键栏展示 `X 停止看板`；
  - 按 `X` 进入二次确认 `确认停止当前项目看板？[y/N]`，确认后发送 `KanbanAction::StopProject`。

---

## 4. 错误处理与边界情况

| 场景 | 行为 |
|---|---|
| 当前 `workdir` 不是 git 仓库 | `start` 前校验（与桌面端或 worktree 要求一致），或装配前检测失败直接返回中文错误，不留半成品目录。 |
| `current_exe()` 不可用 | `install_project` 直接报错，不写 `added.json`。 |
| 看板启动 10s 内 query socket 未就绪 | 返回明确超时提示（含日志路径提示），不阻塞 TUI 事件循环（所有 I/O 在 `spawn_blocking` / 后台 task 中执行）。 |
| `stop` 时有运行中卡片或查询超时 | `plan_removal` 拒绝，弹窗状态栏 / 历史区点名运行中的卡片 ID，不删除任何文件，不杀进程。 |
| TUI-1 启动看板，TUI-2 同时打开 `/kanban` | TUI-2 直接连上同一 query socket，显示 `Online`，不会重复起第二个 `kanban-host`。 |
| 多个 TUI 异常崩溃（`kill -9`） | 内核自动释放全部 `LOCK_SH`，`kanban-host` 1 秒内检测到 `LOCK_EX` 并优雅清理项目 daemon 与 `superpowers-kanban`，不留僵尸进程。 |
| 隔离实例（`YI_AGENT_HOME` / `YI_AGENT_RUNTIME_DIR`） | 三把锁分别位于 `<instance_home>` 与 `<runtime_dir>`，不同实例之间完全隔离，测试也可 100% 隔离到 `tempdir`。 |

---

## 5. 验证策略

1. **锁与租约单元测试**（纯 tempdir，秒级）：
   - 多 `LOCK_SH` 持有者逐个释放：只要剩余 >=1 个，`try_lock_exclusive` 失败；最后一个释放后成功。
   - 桌面端在线探测（`app-server.lock`）与驱动互斥（`session-driver.lock`）边界测试。
2. **TUI 解析与弹窗状态机单元测试**：
   - `parse_kanban_args` 覆盖 `start` / `stop` 及错误用法提示。
   - `KanbanPopup` 在 `EmptyNoBoard` / `OfflineReadOnly` 下按 `s` 产出 `KanbanAction::StartProject`；在 `Online` 下按 `X` → `y` 产出 `KanbanAction::StopProject`、`n` 取消。
3. **排空让位（Drain & Yield）测试**：
   - 模拟 `kanban-host` 正在运行单项目驱动时，另一侧获取 `app-server.lock`：
     - 无活跃会话时立即登记 `resident`、释放 `session-driver.lock` 并退出；
     - 有活跃 turn 时停派新卡、等该 turn 完成后再登记并退出。
4. **端到端集成测试**（临时 git 仓库 + 隔离 `YI_AGENT_HOME`/`YI_AGENT_RUNTIME_DIR`）：
   - 模拟仅 TUI 在线：持有 `LOCK_SH` → 走 TUI 启动路径 → 验证 `superpowers-kanban.json` 与 `added.json` 落盘、`board/list` 在线可达、入队卡片触发 `driver/next`。
   - 模拟双 TUI：释放第一把 `LOCK_SH` 后验证 `kanban-host` 与看板仍在线；释放第二把 `LOCK_SH` 后验证 `kanban-host` 与看板进程在数秒内干净退出。
   - 模拟桌面端已在线：预先持有 `app-server.lock` → 走 TUI 启动路径 → 验证不起 `kanban-host`，且项目已写入 `resident-daemons.json`。
