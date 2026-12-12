# Kanban Runner 并发原语统一与锁纪律修复设计

**日期**: 2026-12-13
**目标 Crate**: `yi-agent-rs/crates/yi-agent-kanban-runner`
**状态**: Draft (待 review)

---

## 1. 背景与问题陈述

对 `yi-agent-kanban-runner` 的并发与锁机制全量审计暴露出两类结构性 under-design：

### 1.1 底层文件锁原语重复拷贝、契约散落

当前 crate 内共有 **6 个文件、8 处裸 `unsafe { libc::flock(...) }`**：
- `persist.rs:100`（`board.lock`，阻塞 `LOCK_EX`）
- `operations.rs:351`（`operations.lock`，阻塞 `LOCK_EX`）
- `lease.rs:76`（`leases/slot-{i}.lock`，非阻塞 `LOCK_EX|LOCK_NB`）
- `merge_lock.rs:198`（`merge.lock`，非阻塞 `LOCK_EX|LOCK_NB`）
- `single_instance.rs:40`（`plugin.lock`，非阻塞 + 200ms 有界轮询）
- `quota.rs:195`（`activity/{owner}.activity`，非阻塞持锁）及 `quota.rs:292,295`（非阻塞试锁 + 立即 `LOCK_UN` 反向探活）

问题在于：
1. 相同的 `create_dir_all` + `OpenOptions::new().create(true).write(true).truncate(false)` + `flock` + Drop 释放 + 「永不 unlink 锁文件」协议在 6 处重复拷贝，缺少统一抽象。
2. `persist.rs` 和 `operations.rs` 两处阻塞 `LOCK_EX` **缺失 `EINTR` 循环重试**，收到信号中断时会直接报错。
3. `merge_lock.rs` 的 `write_holder`（tmp+rename）缺失 `sync_all()`，与 `persist.rs` / `operations.rs` / `merge_attempt.rs` 的落盘耐久性不一致。
4. 全局 `leases` 目录路径在 `lease.rs:48-57`、`quota.rs:66-68`、`service.rs:467-475` 重复拼了 3 遍，且 `QuotaDomain::leases_dir()` 与 `QuotaDomain::owners_dir()` 处于零调用死代码状态。

### 1.2 `BoardService` 锁纪律违约：在 `Inner` 与 `board.lock` 双锁内做磁盘 I/O 与 `git` 子进程

生产环境中 daemon 进程（`yi-agent kanban run`）内部有主循环线程与串行 IPC 查询线程共享同一个 `Arc<BoardService>`，同时外部一次性 CLI 进程（`done`/`archive`/`purge`/`state`/`merge-request`/`merge-cancel`）直接竞争阻塞锁 `board.lock`。

尽管当前全部 27 处 `persist::with_board` 闭包都不反调 `self.lock()`（故尚无现存 AB-BA 死锁），但 `service.rs` 存在 **6 处严重违背同文件 `:587` 所声明锁纪律**（"绝不持 `inner` 读磁盘，也不持 board 锁等 `inner`"）的调用点：
1. `next_launch`（`service.rs:1907-1983`）：持 `Inner` 读 `calendar`、执行 `reconcile_leases_locked`、获取 `lease`、持阻塞 `board.lock`，并在双锁内部执行 `git` 子进程（`merge::default_branch` / `merge::prepare` / `ensure_worktree`）。
2. `promote_merge_queue`（`service.rs:797` → `:1214-1347` → `dispatch_resume` `:1409` / `dispatch_standalone` `:1550`）：全程持 `Inner` 读 3 个状态文件、获取 `lease` 与 `merge.lock`、多次调用 `with_board`、并执行 `git` 子进程。
3. `adopt_running_leases`（`service.rs:2098-2099`）：持 `Inner` 调用 `reconcile_leases_locked` 做磁盘读与 `lease` flock。
4. `publish_activity`（`service.rs:1776-1782`）：每拍持 `Inner` 做 `activity` flock 与文件写。
5. `merge_finish`（`service.rs:2539-2558`）：持 `Inner` 做 `read_holder`/`clear_holder` 磁盘操作与 `kill(pid, 0)`。
6. `release_dispatch_resources`（`service.rs:1191-1196`）：持 `Inner` 调用 `merge_lock::clear_holder_if_matches`。

直接后果：
- `board.lock` 本应是毫秒级小文件临界区，却被拉长为 `git worktree add` 的执行时长。
- 任意一次外部 CLI 写操作或慢 `git` 操作都会卡住 `Inner`，阻塞 daemon 内所有其他操作。
- `Inner` 不可重入，一旦未来有人在任一 `with_board` 闭包内新增 `self.lock()` 调用，立刻从阻塞演变为硬死锁。

---

## 2. 范围与非目标

### 2.1 本次范围
1. 新增 crate 内部模块 `src/file_lock.rs`，收敛全部 8 处 `libc::flock` 调用、补齐 `EINTR` 重试、统一「永不 unlink」与打开协议；6 个领域模块迁移至 `FileLock`；收敛 `leases_dir` 单一路径源并删除零调用的 `QuotaDomain::owners_dir()`；`merge_lock::write_holder` 补齐 `sync_all()`。
2. 彻底修复 `service.rs` 的锁纪律：上提不可变字段 `leases_dir`、拆分 `activity` 为独立互斥锁、把 6 处持 `Inner` 做 I/O / 外部锁 / `git` 子进程的路径全部改造为短锁模式（含 `next_launch` 两阶段认领），并在 `service.rs` 与 `persist.rs` 显式文档化锁纪律。
3. 补齐 `file_lock.rs` 单元测试与 `service.rs` 并发/锁顺序/失败回滚回归测试。

### 2.2 明确非目标（Out of Scope）
- **不重构 Merge 状态机**：不合并 `service.rs` 中既有的 6 个 Merge enum 或 9 个结算函数，保持对外行为与状态流转不变。
- **不引入非 Unix 平台实现**：本 crate 当前为 unix-only（无条件依赖 `libc::flock` 与 `AsRawFd`），本次不引入 Windows 适配。
- **不改变现有磁盘文件格式或路径布局**：`board.json`、`board.lock`、`operations.lock`、`plugin.lock`、`merge.lock`、`merge.lock.holder`、`leases/slot-N.lock`、`activity/{owner}.activity` 的路径与格式保持 100% 兼容。

---

## 3. 设计方案

### 3.1 统一底层原语：`src/file_lock.rs`

新建 `pub(crate) mod file_lock;`，作为全 crate **唯一**允许调用 `libc::flock` 的模块。

#### 3.1.1 类型与接口

```rust
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 独占文件锁（`flock(LOCK_EX)`）。
///
/// 释放协议：Drop 关闭底层 `File` 即释放锁。
/// 硬不变量：**永不 unlink 锁文件**（删文件会导致双 inode 双持锁）。
#[derive(Debug)]
pub(crate) struct FileLock {
    _file: File,
    path: PathBuf,
}

#[derive(Debug)]
pub(crate) enum TryLockOutcome {
    Acquired(FileLock),
    Contended,
}

impl FileLock {
    /// 阻塞获取独占锁（`LOCK_EX`）。
    /// 自动创建父目录；遇到 `EINTR` 自动重试；其他 OS 错误原样返回。
    pub(crate) fn lock_blocking(path: &Path) -> io::Result<Self>;

    /// 非阻塞尝试获取独占锁（`LOCK_EX | LOCK_NB`）。
    /// 自动创建父目录；`EINTR` 自动重试；`EWOULDBLOCK` / `EAGAIN` 返回
    /// `Ok(TryLockOutcome::Contended)`；其他 I/O 错误返回 `Err`。
    pub(crate) fn try_lock(path: &Path) -> io::Result<TryLockOutcome>;

    /// 在 `budget` 时限内以 `poll_interval` 步长轮询 `try_lock`。
    /// `budget == Duration::ZERO` 时仅尝试一次。
    /// 遇到非 `Contended` 的真实 I/O 错误立即返回 `Err`。
    pub(crate) fn try_lock_within(
        path: &Path,
        budget: Duration,
        poll_interval: Duration,
    ) -> io::Result<TryLockOutcome>;

    /// 锁文件路径（供 `quota::LocalActivity` 向锁文件写入计数）。
    pub(crate) fn path(&self) -> &Path;
}

/// 非破坏性探活：不创建新文件，仅打开已存在路径执行 `LOCK_EX | LOCK_NB`。
/// - 若试锁成功，说明无进程持有：立即执行 `LOCK_UN`（EINTR 重试）并返回 `Ok(false)`。
/// - 若返回 `EWOULDBLOCK` / `EAGAIN`，说明正被占用：返回 `Ok(true)`。
/// - 其他打开或系统调用错误（含 `NotFound`）返回 `Err`，由调用方决定保守策略。
pub(crate) fn probe_contended(path: &Path) -> io::Result<bool>;
```

#### 3.1.2 统一不变量
1. **打开协议**：`lock_blocking` 与 `try_lock` 统一先对 `path.parent()` 执行 `create_dir_all`，再用 `OpenOptions::new().create(true).write(true).truncate(false).open(path)` 打开（`truncate(false)` 保证不破坏 `quota` 活动文件既有内容）。
2. **`EINTR` 重试**：所有 `libc::flock` 调用（`LOCK_EX`、`LOCK_EX | LOCK_NB`、`LOCK_UN`）均在 `loop` 中检测 `err.kind() == io::ErrorKind::Interrupted` 并重试。
3. **永不 unlink**：`FileLock` 不提供删除方法，Drop 仅依赖 `File` 关闭 fd。
4. **跨进程探活不创文件**：`probe_contended` 使用 `OpenOptions::new().read(true).write(false)`（或 `File::open`），绝不因探测行为创建空锁文件。

#### 3.1.3 6 个领域模块的迁移与路径收敛

| 模块 | 迁移方式 | 保留的领域职责 |
|---|---|---|
| `persist.rs` | `BoardLock(FileLock)`；`acquire_board_lock` 调 `FileLock::lock_blocking` | `load_board_strict` + 闭包 RMW + tmp/`sync_all`/rename |
| `operations.rs` | `OperationLedger::lock` 返回 `Result<FileLock, LedgerError>`，调 `FileLock::lock_blocking` | `operations.lock` 派生路径、`upsert` 3 阶段账本 |
| `single_instance.rs` | `InstanceLock(FileLock)`；`acquire` 调 `try_lock`，`acquire_within` 调 `try_lock_within(..., Duration::from_millis(200))` | `plugin.lock` 命名、`Option<InstanceLock>` 公共签名、`Liveness` |
| `lease.rs` | `Lease(FileLock)`；`acquire_in` 调 `FileLock::try_lock`，`Contended` 继续下一槽、`Err` 中止循环返回 `None` | `limit == 0` 快路径、`0..limit` 顺序槽扫描 |
| `merge_lock.rs` | `MergeLock(FileLock)`；`acquire` 调 `FileLock::try_lock`；`write_holder` 补上 `sync_all()` | `Holder` sidecar、`pid_alive`（`kill(pid,0)`）、3 态 `MergeAttempt`、CAS 删除 |
| `quota.rs` | `ActivityClaim(FileLock)`；`publish` 调 `FileLock::try_lock` 后用 `std::fs::write(claim.path(), ...)`；`observe_machine` 调 `file_lock::probe_contended`（`Ok(false)` 为 dead，`Ok(true)` 或 `Err` 保守计为 alive） | 活动计数读写、修订号 CAS 配置写 |

**路径单一真相源收敛**：
- `QuotaDomain::leases_dir(&self)` 保留并成为 `leases` 目录的唯一拼装处。
- `lease::global_leases_dir()` 改为委托 `home_dir().and_then(|h| QuotaDomain::resolve(&h)).map(|d| d.leases_dir())`。
- `service.rs` 构造 `leases_dir` 时同样通过 `QuotaDomain::resolve(home).map(|d| d.leases_dir())`（`home` 为 `None` 时回退 `lease::global_leases_dir()`）。
- 删除全仓库零调用的死方法 `QuotaDomain::owners_dir()`。

---

### 3.2 `BoardService` 结构体与显式锁纪律

#### 3.2.1 结构体字段整理

```rust
pub struct BoardService {
    state_dir: PathBuf,
    project_root: PathBuf,
    instance_home: Option<PathBuf>,
    resident_dir: Option<PathBuf>,
    managed: bool,
    home: Option<PathBuf>,
    /// 全局租约池目录，构造后不可变；从 `Inner` 上提，读取无需加锁。
    leases_dir: Option<PathBuf>,
    /// 整机活动表本地句柄（含磁盘 flock 与写入），独立于 `Inner` 避免每拍阻塞内存锁。
    activity: Mutex<Option<quota::LocalActivity>>,
    /// 仅保护纯内存状态与 OS 锁句柄交接。
    inner: Mutex<Inner>,
}
```

`struct Inner` 移除 `leases_dir` 和 `activity`，只保留：
- `leases: HashMap<CardId, Lease>`
- `pending_actions: HashMap<String, PendingAction>`
- `merge_gate: Option<MergeLock>`
- `next_action_seq: u64`
- `action_nonce: String`
- `driver_tick_seq: u64`
- `merge_accepted_on_tick: Option<u64>`

#### 3.2.2 锁纪律契约（写入 `service.rs` 与 `persist.rs` 注释）

1. **`Inner` 短锁铁律**：持有 `self.lock()` 期间**严禁**：
   - 任何磁盘读写（`std::fs::*`、`persist::*`、`observation::*`、`merge_attempt::*`、`merge_lock::*`）
   - 获取任何 `FileLock`（`board.lock`、`merge.lock`、`lease`、`activity`）
   - 启动任何子进程（`git`）
   - 执行探活系统调用（`kill(pid, 0)`）
   - 若需释放 `Lease` 或 `MergeLock`，先在锁内 `take`/`remove` 到局部变量，显式 `drop(inner)` 后再在锁外 drop OS 句柄或操作磁盘 sidecar。
2. **`board.lock` 闭包铁律**：传给 `persist::with_board` 的闭包内**严禁**：
   - 调用任何 `BoardService` 方法（特别是 `self.lock()`）
   - 嵌套调用 `persist::with_board`（同进程新 fd 重入 `flock` 会自死锁）
   - 执行子进程（`git`）
3. **`activity` 叶锁铁律**：`self.activity` 锁内不获取 `Inner`、`board.lock` 或其他任何服务锁。
4. **无交叉锁序**：改造后任意线程在任意时刻**不会同时持有** `{Inner, activity, board.lock}` 中的两把锁；跨进程 OS 锁只在锁外按既有业务顺序获取（例如 `lease` → `merge.lock` → `board.lock`），且与 `Inner` 完全解耦。

---

### 3.3 `service.rs` 6 处持锁路径的拆锁改造

#### 3.3.1 `publish_activity`
- 改为锁 `self.activity`（处理 poison 与 `self.lock()` 一致），不再触碰 `self.inner`。

#### 3.3.2 `release_dispatch_resources` 与 `merge_finish`
- **`release_dispatch_resources`**：
  1. 锁外 `merge_attempt::clear_if_matches`（保持不变）。
  2. 短锁 `Inner`：`let gate = inner.merge_gate.take(); inner.merge_accepted_on_tick = None; let lease = inner.leases.remove(&CardId::new(card_id)); drop(inner);`
  3. 锁外：先 `merge_lock::clear_holder_if_matches(&self.state_dir, card_id, std::process::id())`，再 `drop(gate)` 与 `drop(lease)`。
- **`merge_finish`**：
  1. 锁外 `merge_attempt::read`（保持不变）。
  2. 短锁 `Inner`：`let gate = inner.merge_gate.take(); drop(inner);`
  3. 锁外按 `gate` 分支：
     - `None`：锁外 `read_holder` + `holder_alive` + `clear_holder`，返回 `Ok(MergeFinish::Cleared)`。
     - `Some(gate)`：锁外 `read_holder` 匹配后 `clear_holder`，再 `drop(gate)`，返回 `Ok(MergeFinish::Released)`。

#### 3.3.3 `reconcile_leases` 与 `adopt_running_leases`
将 `reconcile_leases_locked(&self, inner: &mut Inner, limit: u16)` 重构为无外锁入参的 `fn reconcile_leases(&self, limit: u16)`：
1. 若 `self.leases_dir` 为 `None`，直接返回。
2. 锁外读盘：`observation::load`、`persist::read_board`、`merge_attempt::read`（坏 journal 打印 stderr 并直接返回，保持既有保守行为）。
3. 短锁 `Inner`：
   - 从 `inner.pending_actions` 提取 `awaiting_thread: HashSet<CardId>`；
   - 计算 `live: HashSet<CardId>`（逻辑与原 `:2038-2069` 完全一致）；
   - 将 `inner.leases` 中不在 `live ∪ protected` 的条目 `extract`/移出到局部变量 `stale: Vec<Lease>`；
   - 收集 `live` 中尚不在 `inner.leases` 的卡片 ID 列表 `missing: Vec<CardId>`；
   - `drop(inner)`。
4. 锁外 `drop(stale)` 释放过期槽位（先释放再补领，确保释放出的槽位可立即被本轮补领复用）。
5. 锁外遍历 `missing`，逐个调 `lease::acquire_in(dir, limit as usize)`，收集 `acquired: Vec<(CardId, Lease)>`（失败照旧打 stderr）。
6. 若 `acquired` 非空，短锁 `Inner` 插入 `inner.leases`（若并发期间同卡已被插入，把多余的 `Lease` 收集到 `excess: Vec<Lease>`，在 `drop(inner)` 后释放）。

`adopt_running_leases(&self, limit: u16)` 直接调用 `self.reconcile_leases(limit)`。

#### 3.3.4 `next_launch` — 两阶段拆锁
原实现在 `Inner` + `board.lock` 双锁内做 `claim_next_launch` + `git worktree add`/`merge::prepare` + 写回 `workdir` 或 `Failed`。改造为严格两阶段：

1. **前置准备（双锁皆无）**：
   - `self.launch_blocked_reason()` → `Some` 返回 `Ok(None)`；
   - 检查 `let Some(dir) = &self.leases_dir else { return Err("no lease directory".into()) };`
   - `let limit = self.calendar().limit_at(now) as usize;`
   - `self.reconcile_leases(limit as u16);`
   - `let Some(lease) = lease::acquire_in(dir, limit) else { return Ok(None); };`
2. **阶段 1：短 `with_board` 认领（无 `Inner`、无 `git`）**：
   - 在 `persist::with_board(&self.state_dir, |board| ...)` 中仅执行：
     - `let Some(card_id) = board.claim_next_launch() else { return Ok(None); };`（状态已原子写为 `Running`）
     - 提取 `ClaimedCard { card_id, is_merge, base_ref, title }` 并返回。
   - 若返回 `None`（队空），函数返回 `Ok(None)`，`lease` 自动在锁外 drop。
3. **阶段 2：锁外执行 `git` 子进程（无 `Inner`、无 `board.lock`）**：
   - `is_merge`：`let base = claimed.base_ref.unwrap_or_else(|| merge::default_branch(&self.project_root)); merge::prepare(&self.project_root, &base).map(|w| w.path)`
   - 实现卡：`ensure_worktree(&self.project_root, &claimed.card_id, &format!("kanban/{}", slugify(&claimed.card_id)))`
4. **阶段 3：短 `with_board` 落账 + 短 `Inner` 入库**：
   - **成功路径**：
     - 短 `with_board` 调用 `board.set_workdir(&claimed.card_id, workdir.clone())`（若卡在阶段 2 期间被外部删除/报错，drop `lease` 并透传 `Err`）；
     - 短锁 `Inner` 插入 `inner.leases.insert(claimed.card_id.clone(), lease)`（若并发覆盖旧值，把被替换的旧 `Lease` 移到锁外 drop）；
     - 返回 `Ok(Some(LaunchClaim { card_id: claimed.card_id.0, workdir, title: claimed.title, is_merge: claimed.is_merge }))`。
   - **失败路径**：
     - 构造 `reason = format!("worktree for {} failed: {error}", claimed.card_id)`；
     - 短 `with_board`：若卡仍在看板中，执行 `board.transition(&claimed.card_id, CardState::Failed)` 与 `board.set_detail(&claimed.card_id, Some(reason.clone()))`；
     - 显式 `drop(lease)` 立即归还槽位；
     - 返回 `Err(reason)`。

**并发与崩溃语义校验**：
- 阶段 1 落盘 `Running` 后，并发 `next_launch` / `consume_inbox` 不会重复 `claim_next_launch` 到同一张卡。
- 若进程在阶段 2 崩溃，卡停在 `Running` 且无 `thread_id`、无 `pending_actions`；重启后 `reconcile_leases` 不会为无 `thread_id` 且不在 `awaiting_thread` 的卡占槽，与既有崩溃语义完全一致。

#### 3.3.5 `promote_merge_queue`、`dispatch_resume`、`dispatch_standalone`
- `driver_step_with_loaded` `:797` 移除 `let mut inner = self.lock();`，直接调用 `self.promote_merge_queue(limit, capabilities, threads)`。
- `promote_merge_queue`、`dispatch_resume`、`dispatch_standalone` 全部移除 `inner: &mut Inner` 参数。
- **`promote_merge_queue`**：
  - 锁外读 `board.json`、`read_holder_strict`、`merge_attempt::read`；
  - 读取不可变 `self.leases_dir`（无锁）；
  - `MergeBinding::NeedsBinding` 的 `mark_terminal` + `with_board(clear_merge_queued)` 在无 `Inner` 下执行；
  - 检查 `already_leased`：瞬时短锁 `self.lock().leases.contains_key(&card.id)`；
  - 锁外获取 `lease::acquire_in` 与 `merge_lock::acquire_with_holder`；
  - 调 `self.mint_action_id()`（内部短锁）分配 `action_id`；移除不再需要的 `next_action_id(&mut Inner)` 辅助函数。
- **`dispatch_resume`**：
  - 锁外算 `base`（仅算一次，复用于 `merge::prepare` 和 `queued_merge_objective`，消除原 `:1531` 第二次重复执行 `git rev-parse`）；
  - 锁外执行 `merge::prepare`；失败则锁外 `clear_holder_if_matches` + `drop(gate)` + `drop(lease)`；
  - 单次短 `with_board`：CAS 校验（`MergeQueued`、`thread_id`、`workdir`、`merge_queued_at`）→ `board.transition(Running)` → `live.clear_merge_queued()` → `merge_attempt::save`（把原 `:1450` 与 `:1504` 两次连续 `with_board` 合并为一次，消除中间窗口）；
  - 短锁 `Inner` 提交：`merge_gate`、`lease`、`pending_actions`。防御性检查：若 `inner.merge_gate.is_some()`（正常串行 IPC 不会出现），不覆盖现有 gate，记录错误并在锁外回滚释放新拿的 `gate`/`lease` 及 CAS 清理 holder/attempt 后返回 `None`。
- **`dispatch_standalone`**：
  - 锁外算 `base` + `merge::prepare`；
  - 短 `with_board` 执行 `transition(Running)` + `clear_merge_queued()` + `set_workdir` + `merge_attempt::save`；
  - 短锁 `Inner` 提交 `merge_gate`、`lease`、`pending_actions`（同样带 `merge_gate.is_some()` 防御性回滚）。

---

## 4. 测试与验收标准

### 4.1 单元测试（`src/file_lock.rs`）
1. `lock_blocking` 跨线程互斥：线程 A 持锁，线程 B 阻塞直到 A drop 后成功获取。
2. `try_lock` 语义：持锁时返回 `Ok(TryLockOutcome::Contended)`，释放后返回 `Ok(TryLockOutcome::Acquired(_))`。
3. `try_lock_within`：
   - 锁在 budget 内释放时返回 `Acquired`；
   - 锁超出 budget 仍被占用时返回 `Contended`；
   - `budget == 0` 仅试一次。
4. `probe_contended`：
   - 持锁路径返回 `Ok(true)`；
   - 存在但未持锁路径返回 `Ok(false)` 且探测后文件仍未持锁；
   - 不存在路径返回 `Err(NotFound)` 且**不创建文件**。
5. 不变量验证：自动创建不存在的父目录；Drop 后锁文件依然存在（永不 unlink）。

### 4.2 并发与锁纪律回归测试（`src/service.rs`）
1. **`next_launch` 等 `board.lock` 时不阻塞 `Inner`**：测试线程通过 `FileLock::lock_blocking` 预先占住 `<state_dir>/board.lock`，后台线程调用 `service.next_launch(...)`（会阻塞在 `board.lock`），主线程同时调用 `related_thread_ids`、`mint_action_id`、`publish_activity`，必须在短超时内（如 500ms 内）全部返回；释放 `board.lock` 后 `next_launch` 正常完成。
2. **`publish_activity` 与 `Inner` 并发无互阻**：多线程并发执行 `publish_activity` 与 `mint_action_id` / `remember_pending` / `take_pending`，无死锁、无 panic。
3. **`next_launch` 两阶段 `git` 失败回滚**：构造 `ensure_worktree` 失败场景，验证卡片被落盘为 `CardState::Failed` 且 `detail` 含错误原因、全局 `lease` 槽位已归还（可立即再次 `acquire_in`）、`Inner.leases` 无残留。
4. **`merge_finish` / `release_dispatch_resources` 锁外释放**：验证 `merge_gate` 取出后 `Inner` 立即释放，holder 清理与 OS flock 释放按正确顺序完成。

### 4.3 静态与门禁验收
1. 全 crate 搜索 `libc::flock` **仅命中 `src/file_lock.rs`**。
2. `QuotaDomain::owners_dir` 已删除，`leases` 路径拼装收敛至 `QuotaDomain::leases_dir`。
3. `cargo fmt --all` 无 diff。
4. `just test-crate yi-agent-kanban-runner` 全绿。
5. 合并前完整 `just ci`（24 道门禁）全绿。
