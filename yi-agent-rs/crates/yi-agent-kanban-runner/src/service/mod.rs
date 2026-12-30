//! 看板服务：把 board.json 与全局并发槽位收敛到一把锁。
//!
//! 分工是这次改造的全部要点：**daemon 只写它亲手做过的事**——排队、启动成功、
//! 启动失败、以及「会话还活着」的观测；**判断类状态一律由模型自己声明**
//! （`set_state`，CLI 的 `state` 动词）。daemon 不再看 git、不再拿 idle 推断卡片
//! 状态、不再自动合并，也不再从任务状态推导卡片状态。
//!
//! 并发槽位与卡片状态**解耦**：一张卡被标了 `done` 但会话还在跑回合，它仍然占
//! 名额，因为它确实还在烧 token。租约只按「正在跑回合的活会话」持有（见
//! `reconcile_leases` 与 `Observation::holds_lease`）：会话仅仅还留在宿主内存
//! 热表里（`loaded` 但已 `idle`）不算在跑，名额要立刻还回去；卡片状态字本身
//! 从不参与判断。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::{Value, json};

use yi_agent_kanban_core::board::Board;
use yi_agent_kanban_core::card::{Card, CardId, CardKind, CardState};

use crate::inbox::{self, InboxOutcome};
use crate::lease::{self, Lease};
use crate::merge;
use crate::merge_journal::{MergeLock, MergePhase};
use crate::persist;
use crate::worktree::{ensure_worktree, slugify};
use yi_agent_store::resident;

#[cfg(test)]
use merge_queue::can_release_merge;
use merge_queue::cmp_merge_queue_order;

/// 一次成功认领：卡片 id、它的 worktree、以及给会话用的标题。
pub struct LaunchClaim {
    pub card_id: String,
    pub workdir: PathBuf,
    pub title: String,
}

/// 宿主报的一条会话事实。
///
/// `alive` 由宿主按「这一拍还看得见这个会话」给出，与 `idle` 是两件事：`idle`
/// 只说明「此刻没有 turn 在跑」，一张卡在等人回话时正是 idle 的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadFacts {
    pub thread_id: String,
    pub idle: bool,
    pub alive: bool,
}

/// 一次名额申请的结果。
///
/// `Granted` 是**授权**而不是「已经合并」：调用方（会话里的 agent）据 `workdir`
/// 去执行 `git merge --no-ff`，完成后必须回 `merge_finish` 让插件复核。
#[derive(Debug, PartialEq, Eq)]
pub enum MergeRequest {
    /// 已排进合并队列。`position` 是前面还有几张（0 = 队首）。
    Queued { position: usize },
    /// 卡不在可合并状态（还没 `awaiting_merge`，或卡不存在）。
    Denied(String),
}

/// 手动「恢复并继续」申请的结果。
///
/// 入队是**进程内**的：请求只活到下一次 `driver_step` 把它换成
/// `DriverAction::ResumeAppend`（或安静丢弃），因此不改 `board.json` schema。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeStaleRequest {
    /// 已登记（或本来就已登记，幂等）。
    Queued,
    Denied(String),
}

/// 用户从界面/控制面主动取消一张卡片的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelCardOutcome {
    /// 已原子落盘为 `CardState::Cancelled`，附带原卡片绑定的执行会话 id（若有）。
    Cancelled { thread_id: Option<String> },
    /// 业务规则拒绝（未知卡或已是终态），不是 I/O 故障。
    Denied(String),
}

/// 释放合并名额的结果。
///
/// 只有两种结局：**名额本来就在我手上**（`Released`）与**本来就不在**（`Cleared`）。
/// 没有任何「合并成没成」的判断——那由模型自己看 git 得出并 `state ... done`。
/// 一次在线恢复的结果。`card_state` 是恢复完成时卡片落在哪个状态
/// （恢复一张已被归档/删掉的卡时为 `None`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRecoverOutcome {
    pub card_id: String,
    pub action_id: String,
    pub card_state: Option<CardState>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MergeFinish {
    Released,
    Cleared,
    /// 有安全记录还没结算:名额要等 daemon 按 journal + 观测放,这里什么都不能做。
    ///
    /// 这不是失败,而是"你说的那一步还缺证据"。保留这个动词是为了兼容旧提示,
    /// 但它**不再**能在合并回合中途把门放走（spec §8.2）。
    Waiting,
}

/// 插件交给宿主的**通用**动作（spec D4）。宿主不认识看板：它只执行、不解释。
///
/// `card_id` 是插件内部的记账键（D5：`card_id → thread_id` 映射由插件持有），
/// **不进 JSON**——宿主只认 `action_id`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverAction {
    /// 新建会话：宿主在 `workdir` 里起会话，首轮投递 `objective`。
    ///
    /// `driver_project` / `driver_ref` 是会话的**归属**，随动作交给宿主落进 meta。
    /// 必须填：卡片会话的 cwd 是插件自建的 worktree（不是用户项目），宿主
    /// `thread/listAll` 只有拿 `driver_project` 才能把它折进项目组，而该 worktree
    /// 自己的目录组会被抑制——两头落空，会话在侧栏**彻底不可见**。宿主不认识看板，
    /// 唯一同时知道「项目根」与「卡片 id」的就是插件（spec §5.5）。
    Launch {
        action_id: String,
        card_id: String,
        workdir: PathBuf,
        title: String,
        objective: String,
        /// 会话所属项目根（宿主据此归组）。
        driver_project: String,
        /// 驱动方给的不透明句柄（这里是卡片 id；桌面据此归入「看板会话」小节）。
        driver_ref: String,
        /// 注入本会话 shell 的环境变量。宿主只透传键值，不解释任何键——
        /// 「这张卡是哪张」是插件自己的概念（`state --self` 靠它免去手写 id）。
        env: Vec<(String, String)>,
    },
    /// 恢复**原开发会话**（同一 thread id）后追加一轮。
    ///
    /// 与 `Launch` 的区别是「回到原来那个会话」：`thread_id`/`workdir` 是原会话
    /// 的精确定位（**不是**合并目标树），宿主必须用它恢复同一会话再投递。带上
    /// `card_id` 是因为插件要记账「这张卡的动作属于哪张卡」，它**不进 JSON**。
    ResumeAppend {
        action_id: String,
        card_id: String,
        thread_id: String,
        /// 原会话的精确定位目录（**不是** merge 目标树）。
        workdir: PathBuf,
        objective: String,
        /// 冷装配时注入工具进程的环境变量；热会话不重建工具，故不生效。
        env: Vec<(String, String)>,
    },
}

/// 宿主在 `driver/next` 请求里声明的能力（spec §5.2）。
///
/// `Default` 是**一个都不支持**——旧宿主不发这块时，插件必须保留排队并说明
/// 原因，绝不能猜「大概支持吧」然后交出一个宿主执行不了的动作，更不能退化成
/// `Launch`（那会切断上下文，正是这次要修的行为）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverCapabilities {
    pub actions: Vec<String>,
}

impl DriverCapabilities {
    /// 精确匹配：能力名是跨进程契约的一部分，不做前缀/大小写归一。
    pub fn supports(&self, action: &str) -> bool {
        self.actions.iter().any(|known| known == action)
    }
}

impl DriverAction {
    /// 跨进程契约：字段名与宿主 `session_driver::parse_action` 逐字对齐（spec §4.3）。
    /// 用 `action_id` 作键而不是直接序列化枚举——枚举的形状是实现细节，不能外泄。
    pub fn to_json(&self) -> Value {
        match self {
            DriverAction::ResumeAppend {
                action_id,
                thread_id,
                workdir,
                objective,
                env,
                // `card_id` 是插件内部记账键，**不进 JSON**：宿主不认识看板。
                ..
            } => json!({
                "action_id": action_id,
                "kind": "resume_append",
                "thread_id": thread_id,
                "workdir": workdir.to_string_lossy(),
                "objective": objective,
                "env": env.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            }),
            DriverAction::Launch {
                action_id,
                workdir,
                title,
                objective,
                driver_project,
                driver_ref,
                env,
                ..
            } => json!({
                "action_id": action_id,
                "kind": "launch",
                "workdir": workdir.to_string_lossy(),
                "title": title,
                "objective": objective,
                "driver_project": driver_project,
                "driver_ref": driver_ref,
                "env": env.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            }),
        }
    }
}

/// 宿主回传的一次动作结果（spec D12 / §4.2）。
///
/// 字段名与宿主的 `ActionResult` 逐字对齐——这是跨进程契约，改名等于断链。
/// 三个 `#[serde(default)]` 只覆盖这个结构自己的 `ok` / `thread_id` / `error`：
/// 宿主回报失败时可以只带 `action_id` + `ok:false`（甚至只带 action_id），
/// 整条回报不该因为缺字段而反序列化失败——回报丢了比回报格式怪要贵得多。
/// （会话空闲与否**不在这里**：那是 `driver/next` 请求里的 `threads[].idle`，
/// 由 `dispatch.rs` 手工解析并缺省为「不闲」。）
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct DriverResult {
    pub action_id: String,
    /// 动作是否执行成功（启动失败、会话忙等）。
    #[serde(default)]
    pub ok: bool,
    /// launch 成功时带回的会话 id（D5：插件的映射只能从这里得到）。
    #[serde(default)]
    pub thread_id: Option<String>,
    /// `ok: false` 时的失败原因。
    ///
    /// 它不是给日志看的：启动失败时经 `mark_terminal` 落到卡片的 `detail` 上，
    /// 由 `list` 暴露给人和桌面（spec §4.6「失败 → 卡 `failed`（原因取 `error`）」）。
    #[serde(default)]
    pub error: Option<String>,
    /// 宿主**显式分类**过的失败码（spec §5.2）。
    ///
    /// `None`（或旧宿主根本没这个字段）表示「宿主没归类」——插件必须按不确定
    /// 处理，不能拿 `error` 文本猜「大概是 busy 吧」然后安全退队。
    #[serde(default)]
    pub error_code: Option<String>,
}

/// 服务的内存态，由 `BoardService::inner` 这把互斥量保护。
///
/// **持锁期间只许碰内存与本进程的 OS 锁句柄交接。** 具体地说，持有 `self.lock()`
/// 返回的 guard 时禁止：
///
/// - 任何磁盘 I/O（`persist::with_board`、合并安全记录、`observation::*`、
///   读租约目录……统统不行）;
/// - 任何 `FileLock` 获取（`lease::acquire_in`、合并门
///   [`crate::merge_journal::MergeJournal::acquire_gate`]、
///   `quota::LocalActivity::publish`……）;
/// - 任何子进程;
/// - `kill(pid, 0)` 之类的存活探测（[`crate::merge_journal::MergeJournal::holder_alive`]）。
///
/// 这些都是慢操作，甚至可能在等锁/等子进程时无限期阻塞；把它们放在 `inner` 里，
/// 同进程所有拍都会陪着一起卡。需要放掉 OS 锁句柄（`Lease` / `MergeLock`）时，
/// 在锁内把它 `take` / `remove` 进局部变量，`drop(inner)` 之后再在外面 drop。
///
/// 与其它锁的关系：**没有跨锁顺序**。`Inner`、`activity`、`board.lock` 三者
/// 任意时刻只能持有一把；需要同时用两把时，必须先在短锁内复制出局部数据并释放。
///
/// 只放常量级字段：不随每拍变化、不可变的配置（如租约目录）挂在
/// `BoardService` 上，不占这里的锁。
struct Inner {
    /// 已认领卡片持有的槽位租约。`Running` 卡片也仍在这里，直到终态释放。
    ///
    /// 这是**进程态**：`flock` fd 只能活在持有它的进程里，因此绝不进
    /// board.json。看板数据本身是共享态，只在磁盘上有一份真相。
    leases: std::collections::HashMap<CardId, Lease>,
    /// 已交给宿主、还没收到回报的动作，按 `action_id` 索引。
    ///
    /// 两副担子：① 它是 `card_id → thread_id` 映射的另一半——`thread_id` 只由
    /// 回报带回（spec D5），所以「哪个动作属于哪张卡」必须记在这里；
    /// ② 它是 at-least-once 的幂等账——回报一到就摘除条目，宿主重复投递的那份
    /// 找不到条目、直接忽略，因而不会重复生效。
    pending_actions: std::collections::HashMap<String, PendingAction>,
    /// 本进程持有的合并名额。`flock` 的 fd 必须活到 `merge_finish`，所以它
    /// 存进 `Inner` 而不是随函数返回——合并跨会话数分钟，无人持有就等于没锁。
    merge_gate: Option<MergeLock>,
    /// 动作 id 序号，配合 `action_nonce` 保证跨进程不撞名：重启后序号从 1 再来，
    /// 若 id 只有序号，上一进程遗留的回报会被误认成本进程的动作。
    next_action_seq: u64,
    action_nonce: String,
    /// 第几拍。每拍 `driver_step` 单调 +1，**只活在进程内**：重启后从 0 再来，
    /// 所以它绝不能是任何持久判据的一部分。它唯一的用途是回答「这条结果之后
    /// 至少又过了一拍吗」——同一个 `driver/next` 请求里带来的 idle 观测可能发生
    /// 在结果生效之前，用它卡住那次释放。
    driver_tick_seq: u64,
    /// 记录被受理（`Accepted`）在第几拍。`None` 表示还没有一条被受理的合并记录。
    merge_accepted_on_tick: Option<u64>,
    /// 正在后台预建 worktree 的卡片（严格单通道：同一时刻最多一个）。
    worktree_prep: Option<WorktreePrep>,
    /// 已获准、尚未派发的「恢复失联实现卡」请求（进程内 FIFO）。
    ///
    /// 只在用户显式调用 `resume_stale` 时入队；`driver_step` 每拍最多弹出一张
    /// 换成 `DriverAction::ResumeAppend`。它是内存态：进程重启后请求消失，
    /// 绝不写进 `board.json`（不改 schema，也不把未发生的动作持久化）。
    pending_stale_resumes: std::collections::VecDeque<CardId>,
}

struct WorktreePrep {
    card_id: CardId,
}

/// 保证后台预建线程无论正常返回还是 panic 都能清空 `worktree_prep` 槽位。
struct WorktreePrepGuard {
    inner: Arc<Mutex<Inner>>,
    card_id: CardId,
}

impl Drop for WorktreePrepGuard {
    fn drop(&mut self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner
            .worktree_prep
            .as_ref()
            .is_some_and(|prep| prep.card_id == self.card_id)
        {
            inner.worktree_prep = None;
        }
    }
}

/// 派发普通 `Launch` 后等待宿主回报的最短墙钟窗口。
const DEFAULT_LAUNCH_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 派发普通 `Launch` 后至少经过多少个 driver tick 才允许判超时，避免单拍阻塞误杀。
const LAUNCH_ACK_MIN_TICKS: u64 = 3;

/// 一个已交出、等回报的动作。
struct PendingAction {
    card_id: CardId,
    kind: PendingKind,
    /// `ResumeForStale` 的派发身份。结算必须能证明「这条回报属于我刚才发的那一
    /// 次」：动作 id 由本进程的 nonce 保证不撞，加上 action id 与派发时绑定的
    /// `(thread, workdir)`，迟到的旧回报、串了线的回报都对不上。
    ///
    /// 合并动作（`PendingKind::Merge`）的身份在 [`PendingMergeAction`] 里
    /// （`mode` / `thread_id` / `expected_workdir`），这里恒为 `None`。
    resume: Option<ResumeLedger>,
    dispatched_at_tick: u64,
    dispatched_at: std::time::Instant,
}

/// 一次续跑派发的账：动作 id、期望绑定的 thread/workdir、原入队时刻。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResumeLedger {
    action_id: String,
    thread_id: String,
    expected_workdir: PathBuf,
    merge_queued_at: Option<DateTime<Local>>,
}

/// 一次合并派发的**模式**：两条合并路径真正的差异只有这一处。
///
/// - [`MergeMode::Standalone`]：独立合并卡（`CardKind::Merge`，没有实现计划）
///   沿用 `Launch` 新开一个只做合并的会话；安全记录写盘时还没有 `thread_id`。
/// - [`MergeMode::Resume`]：实现卡回到**原开发会话**追加一轮（`ResumeAppend`）；
///   派发身份（thread / workdir / 原入队时刻）在派发前就已定死。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MergeMode {
    Standalone,
    Resume(ResumeLedger),
}

/// 一次合并派发（`PendingKind::Merge`）的完整身份。
///
/// 取代旧的双变体 `LaunchForMerge` / `ResumeForMerge`：提交、结算、放门共用
/// 同一套骨架，只有 `mode` 与下面这些字段决定各自的行为差异。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingMergeAction {
    /// 本次派发的动作 id（与 `pending_actions` 的键一致）。
    pub action_id: String,
    /// 卡片 id（安全记录的归属键）。
    pub card_id: String,
    /// 派发前卡片的入队时刻（写进安全记录；`busy` 退队时用它保留顺位）。
    pub merge_queued_at: Option<DateTime<Local>>,
    /// 派发时写进安全记录的 workdir 快照（`Resume` 是原开发树，
    /// `Standalone` 是目标树）。
    pub expected_workdir: PathBuf,
    /// 派发时绑定的会话 id：`Resume` 必有；`Standalone` 是卡片出队时的原绑定
    /// （通常为 `None`，新会话的 id 要等成功回报带回）。
    pub thread_id: Option<String>,
    pub mode: MergeMode,
}

/// 动作种类。回报的处置因种类而异：`launch` 靠 `thread_id` 让卡进入 `running`；
/// `merge` 是两种合并派发（独立合并卡开新会话 / 实现卡回到原会话续跑），
/// 统一由 [`BoardService::settle_merge_dispatch`] 按 [`MergeMode`] 结算。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingKind {
    Launch,
    /// 一次合并派发，身份见 [`PendingMergeAction`]。
    Merge(PendingMergeAction),
    /// 用户手动请求「恢复并继续」一张失联的实现卡。
    ///
    /// 与 `Merge` 的 `Resume` 模式共用 `ResumeAppend` 形状，但**不是**一次合并：
    /// 它不改 `merge.attempt.json`、不占合并门、也没有「结算一次合并」的含义。
    /// 成功只证明指令进了原会话，卡片状态仍归模型；失败按错误码分流（`busy`
    /// 不改状态，其余交人工）。
    ResumeForStale,
}

/// 看板服务：把 board.json 与全局并发槽位收敛到一把锁。
///
/// **锁纪律**（违反任意一条都会把慢操作塞进热路径，或造成 AB/BA 死锁）：
///
/// - `inner`（`self.lock()`）只保护内存态：持锁期间禁止磁盘 I/O、`FileLock`
///   获取、子进程、存活探测。需要放掉 `Lease` / `MergeLock` 时，在锁内把它们
///   移进局部变量，`drop(inner)` 之后再在外面 drop。
/// - `activity`（`self.lock_activity()`）是**叶子锁**：在里面绝不碰 `Inner`、
///   `board.lock` 或任何其它服务锁。`LocalActivity::publish` 会写磁盘，那正是
///   它必须独立成锁的原因。
/// - 三者 `{Inner, activity, board.lock}` **没有**跨锁顺序：任意时刻只持一把。
///
/// 不可变的派生数据（`leases_dir`）直接挂在 `Self` 上，因此读它不需要任何锁。
pub struct BoardService {
    state_dir: PathBuf,
    project_root: PathBuf,
    /// 实例根（`YI_AGENT_HOME` 解析出的 `<…>/.yi-agent`）。
    ///
    /// 只用来**读**宿主的事务日志（`plugins/lifecycle/<plugin>.json`）：排空
    /// 期间要放行收尾、挡住新任务，而排空的权威在宿主。`None` 表示解析不出实例
    /// 根——那时按"没在排空"处理，因为拿 `$HOME` 猜一个实例根会在多实例机器上
    /// 读到另一个实例的日志。
    instance_home: Option<PathBuf>,
    /// 通用常驻登记目录（`$HOME/.yi-agent`）。`home` 注入时为 `<home>/.yi-agent`，
    /// 于是测试不必碰真实 `$HOME`（与 `leases_dir` 同一手法）。
    resident_dir: Option<PathBuf>,
    /// 是否跑在宿主的受管上下文里。
    ///
    /// 只影响一件事：**常驻登记的归属**。设计 §7.1 把"常驻项目登记与后台服务
    /// 引用"划给宿主——插件通过能力接口请求，不直接改宿主登记文件。受管时我们
    /// 没有那条能力接口（宿主尚未提供），所以诚实的做法是**不写**那个文件并把
    /// 事实说出来，而不是继续用共享文件契约冒充"请求已经送达"。
    ///
    /// standalone（用户手敲命令、无 binding）时沿用旧行为：写共享登记文件，
    /// 因为那时没有宿主可以代劳。
    managed: bool,
    /// 全局配置所在的 home：`<home>/.yi-agent/plugins/superpowers-kanban/`。
    ///
    /// 注入后**不读**真实 `$HOME`——否则测试会读到跑测试那台机器上的真实配额，
    /// 结果随环境而变。`None` 时才回退到真实 `HOME`。
    home: Option<PathBuf>,
    /// 全机共享的租约目录。`None` 表示拿不到全局租约目录：`next_launch` 必须
    /// 报错而不是私自造一个目录，否则会和别的进程用两个互不相干的池子、悄悄
    /// 超配额。
    ///
    /// **构造后不再变**，所以直接在 `Self` 上无锁读：它曾是 `Inner` 的字段，
    /// 每次 `next_launch` / `driver_step` 都要抢 `inner` 只为克隆一个路径。
    leases_dir: Option<PathBuf>,
    /// 本实例在整机活动表里的登记（`<quota-domain>/activity/<owner>.activity`）。
    ///
    /// 惰性建立：只有真的推进过一拍才写。`None` 表示配额域不可解析（`HOME`
    /// 缺失）或还没发布过——两者都不该让本实例"看起来在跑"。
    ///
    /// 独立的叶子锁：`publish` 会写磁盘，把它留在 `inner` 里等于每拍都持着
    /// 服务主锁做一次文件 I/O。**锁内绝不碰 `Inner` 或 `board.lock`。**
    activity: Mutex<Option<crate::quota::LocalActivity>>,
    launch_ack_timeout: std::time::Duration,
    /// 是否把队首实现卡的 worktree 预建放进后台线程（见 `ensure_head_worktree_ready_async`）。
    ///
    /// 默认 `false`：保持既有同步路径（以及既有测试）的行为不变；生产入口显式打开。
    async_worktree: bool,
    inner: Arc<Mutex<Inner>>,
}

impl BoardService {
    /// 看板此刻是否被允许派活。
    ///
    /// 与 `main.rs` 循环里那个判断**同源**（项目层 → 全局偏好层），
    /// 但这里能拿到注入过的 `home`，所以测试不必读开发机的真实 `$HOME`。
    ///
    /// **注入了 `home` 就只认 `home`，绝不回退到真实环境。** 这一条是硬要求：
    /// 曾经写成"home 下没有这个文件就回退真实路径"，结果整组测试的通过与否
    /// 取决于开发机上恰好开着开关——那种假通过比失败更危险，换台机器就红，
    /// 或者更糟：开关恰好关着时永远测不到派发路径。
    ///
    /// 看板已转正为默认功能：两层偏好都没写时**默认开启**，也不再读宿主
    /// `flags.json`（它已不是实验开关）。项目层或全局层显式写 `false`
    /// 仍然能暂停派发——这是用户用 `yi-agent kanban off` 得到的可见效果。
    fn switch_is_enabled(&self) -> bool {
        use yi_agent_kanban_core::layout::{global_preferences_path, project_preferences_path};
        use yi_agent_kanban_core::switch::{read_layer, resolve};
        let global_path = match self.home.as_ref() {
            Some(home) => Some(home.join(".yi-agent").join("preferences.json")),
            None => global_preferences_path(),
        };
        let global = global_path.as_deref().and_then(read_layer);
        let project = read_layer(&project_preferences_path(&self.state_dir));
        resolve(global, project).is_enabled()
    }

    pub fn new(state_dir: PathBuf, project_root: PathBuf, home: Option<PathBuf>) -> Self {
        // 先按借用算 resident_dir，再让 leases_dir 的 `map` 借用 `home`。
        let resident_dir = home
            .as_ref()
            .map(|home| home.join(".yi-agent"))
            .or_else(resident::default_dir);
        // 实例根与 `home` 注入无关：`home` 是测试用的全局层替身，实例根是宿主
        // 真正记账的地方。注入 `home` 的测试若也把实例根指到那里，排空测试就
        // 写不了宿主日志的真实落点；所以这里只认 `YI_AGENT_HOME` / 真实 `HOME`，
        // 测试通过 `with_instance_home` 显式替换。
        let instance_home = yi_agent_paths::instance_home();
        // 与 `lease::global_leases_dir` 同一条解析链，只是注入 `home` 时以它
        // 为准（测试据此不碰真实的 `$HOME`）。
        let leases_dir = home
            .as_deref()
            .and_then(crate::quota::QuotaDomain::resolve)
            .map(|domain| domain.leases_dir())
            .or_else(lease::global_leases_dir);
        Self {
            state_dir,
            project_root,
            instance_home,
            resident_dir,
            // `new` 被 dispatch 的进程内单例与测试大量调用，所以这里**不**重新
            // 解析环境（那会让每条单测都依赖开发机的环境变量）。默认 standalone，
            // 受管入口显式打开。
            managed: false,
            home,
            leases_dir,
            activity: Mutex::new(None),
            launch_ack_timeout: DEFAULT_LAUNCH_ACK_TIMEOUT,
            async_worktree: false,
            inner: Arc::new(Mutex::new(Inner {
                leases: Default::default(),
                pending_actions: Default::default(),
                merge_gate: None,
                next_action_seq: 0,
                driver_tick_seq: 0,
                merge_accepted_on_tick: None,
                worktree_prep: None,
                action_nonce: format!(
                    "{}-{}",
                    std::process::id(),
                    chrono::Local::now().timestamp_millis()
                ),
                pending_stale_resumes: std::collections::VecDeque::new(),
            })),
        }
    }

    /// 覆盖实例根。测试用：让排空判定读一个 TempDir 里的宿主日志，而不是
    /// 跑测试那台机器的真实实例。
    ///
    /// 生产路径不调它——`new` 已经从环境解析好了。
    pub fn with_instance_home(mut self, instance_home: Option<PathBuf>) -> Self {
        self.instance_home = instance_home;
        self
    }

    pub fn with_launch_ack_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.launch_ack_timeout = timeout;
        self
    }

    pub fn with_async_worktree(mut self, enabled: bool) -> Self {
        self.async_worktree = enabled;
        self
    }

    /// 声明本实例跑在宿主的受管上下文里：常驻登记改由宿主负责，插件不写
    /// 宿主登记文件（设计 §7.1）。
    pub fn with_managed(mut self, managed: bool) -> Self {
        self.managed = managed;
        self
    }

    /// 当前是否在宿主的排空屏障内（只读宿主事务日志）。
    ///
    /// 解析不出实例根时报 [`Drain::Idle`]：没有实例根就没有可读的日志，"没在
    /// 排空"是唯一不猜的答案。拿 `$HOME` 兜底会读到另一个实例的事务。
    pub fn drain(&self) -> crate::drain::Drain {
        match self.instance_home.as_deref() {
            Some(home) => crate::drain::read(home),
            None => crate::drain::Drain::Idle,
        }
    }

    /// 上游依赖的就绪诊断（缺 skill / 同名冲突）。
    ///
    /// `instance_root` 是**实例根的父目录**（`skill_rpc::roots` 会再拼
    /// `.yi-agent/skills`）；解析不出时退化为"只看项目层"——只报项目里缺什么，
    /// 不凭空断言用户层也没有。
    pub fn readiness(&self) -> crate::readiness::Readiness {
        let declared =
            crate::readiness::declared_workflows(include_str!("../../../../kanban/plugin.json"))
                .unwrap_or_default();
        let home = self
            .instance_home
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| self.project_root.clone());
        crate::readiness::check(&declared, &self.project_root, &home)
    }

    /// 为什么现在不能起新的自动任务（`None` 表示可以）。
    ///
    /// **只挡新会话**：只读、状态收尾、归档都不经过这里。两个来源：
    /// 上游依赖不就绪（设计 §7.2），或宿主正在排空（设计 §7）。
    pub fn launch_blocked_reason(&self) -> Option<String> {
        let drain = self.drain();
        if !drain.allows_new_work() {
            return drain.reason();
        }
        let readiness = self.readiness();
        readiness.view_only_reason()
    }

    /// 中毒的锁照样用：状态是一份纯数据，`panic` 不会留下半写状态，
    /// 因此毒化不值得让整个推进循环停摆。
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// 活动登记的叶子锁。中毒同样照样用：那份状态只是要写出去的计数，
    /// `panic` 不会让它半写，因此毒化不值得让整拍停摆。
    fn lock_activity(&self) -> MutexGuard<'_, Option<crate::quota::LocalActivity>> {
        self.activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 这台宿主的管路里，请求常驻 daemon 的名字。写进登记文件的 `required_by`。
    ///
    /// 是一个**磁盘契约字符串**：宿主侧用同一个名字读写（`yi-agent-store` 的
    /// `resident::import_legacy_projects(…, requester)` 参数就是这个值），改它要
    /// 两边同改。
    const REQUESTER: &'static str = "superpowers-kanban";

    /// 本插件的状态目录落点：`<project>/.yi-agent/superpowers-kanban`。
    ///
    /// 与 `main.rs` 的 `default_state_dir` 和清单的 `--state-dir` 同一个落点。
    /// 只写一处，create 与 remove 就不可能各算各的。
    fn state_dir_for(project: &Path) -> PathBuf {
        project.join(".yi-agent").join(Self::REQUESTER)
    }

    /// 建盘（生命周期归插件，Spec 4 §4.2）：建自己的状态目录 + 登记常驻。
    ///
    /// **不写清单**。清单（`<项目>/.yi-agent/supervisors/<name>.json`）由**宿主**
    /// 安装——「把某个插件装进某个项目」是宿主通用能力，插件在清单就位前根本
    /// 起不来，写不了它（spec §4.4 的鸡生蛋）。因此本方法只做插件自己那份：
    /// 建状态目录、登记「这个项目要常驻」。
    ///
    /// 幂等：重复调用两次不产生重复的 `required_by`（`resident::require` 的
    /// 并集语义），状态目录的创建也是幂等的。
    pub fn lifecycle_create(&self, project: &Path) -> Result<(), String> {
        let resident_dir = self
            .resident_dir
            .clone()
            .ok_or_else(|| "cannot locate the resident registry: HOME is unset".to_string())?;
        // 状态目录落点与 `main.rs` 的 `default_state_dir`/清单的 `--state-dir` 一致：
        // `<项目>/.yi-agent/superpowers-kanban`。
        let state_dir = Self::state_dir_for(project);
        std::fs::create_dir_all(&state_dir).map_err(|error| {
            format!(
                "could not create the board state dir {}: {error}",
                state_dir.display()
            )
        })?;
        if self.managed {
            // 受管：登记属于宿主（设计 §7.1）。这里只建自己的状态目录。悄悄写
            // 共享文件会让"谁在管理常驻"变成两个写者，宿主下一次整表重写就把
            // 插件刚写的条目抹掉，而插件还以为登记成功了。
            return Ok(());
        }
        resident::require(&resident_dir, project, Self::REQUESTER)
            .map_err(|error| format!("could not register the project as resident: {error}"))
    }

    /// 删盘：撤销常驻登记 + 删自己的状态目录。
    ///
    /// **分工**：插件**不**去停宿主的 per-project daemon——那是宿主/监督者的事
    /// （谁成功启动 daemon，谁负责监督）。插件只说「我不再需要它了」，宿主观察到
    /// 登记消失后停进程。所以这里的验收是「release 已发生 + 状态目录已删」，
    /// 而不是「进程已停」。
    ///
    /// 可重复调用：登记本已不在、目录本已不在，都当成功。
    pub fn lifecycle_remove(&self, project: &Path) -> Result<(), String> {
        let resident_dir = self
            .resident_dir
            .clone()
            .ok_or_else(|| "cannot locate the resident registry: HOME is unset".to_string())?;
        if !self.managed {
            // 受管时不碰宿主登记（同 `lifecycle_create`）；只删自己的状态目录。
            resident::release(&resident_dir, project, Self::REQUESTER)
                .map_err(|error| format!("could not release the project: {error}"))?;
        }
        let state_dir = Self::state_dir_for(project);
        match std::fs::remove_dir_all(&state_dir) {
            Ok(()) => Ok(()),
            // 本就不在 = 目标已达成。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "could not remove the board state dir {}: {error}",
                state_dir.display()
            )),
        }
    }

    /// 启动迁移：把「写着 running 但没有会话」的历史卡片收成 `needs_you`。
    ///
    /// 这类卡片来自旧版本的记录（那时 `thread_id` 可能为空），实际上没有会话在
    /// 跑。收成 `needs_you` 而不是自动重开：重开可能造出第二个会话重复跑同一张
    /// 卡，把事实摆到人面前才是诚实的收场。
    ///
    /// 名额不在这里处理：租约按观测收放（`reconcile_leases`），没有会话
    /// 的卡本来就不该占着名额。
    pub fn migrate_legacy_running(&self) {
        let orphaned: Vec<CardId> = persist::with_board(&self.state_dir, |board| {
            let ids: Vec<CardId> = board
                .cards()
                .iter()
                .filter(|card| {
                    card.state == CardState::Running
                        && card.thread_id.as_deref().unwrap_or("").is_empty()
                })
                .map(|card| card.id.clone())
                .collect();
            let mut moved = Vec::new();
            for id in ids {
                if board.transition(&id, CardState::NeedsYou).is_ok() {
                    let _ = board.set_detail(
                        &id,
                        Some(
                            "started in an older version and has no session; needs a fresh look"
                                .to_string(),
                        ),
                    );
                    moved.push(id);
                }
            }
            Ok(moved)
        })
        .unwrap_or_default();
        let _ = orphaned;
    }

    /// 消费 inbox 把投递排进**内存里的同一份看板**并落盘，返回每张投递的结果。
    ///
    /// 推进循环与查询服务共享同一实例，所以这里必须改内存板而不是另 load 一份
    /// `board.json` 再写回——否则会覆盖掉持有 lease 的卡片状态（`Launching`）。
    pub fn consume_inbox(&self, now: DateTime<Local>) -> Vec<InboxOutcome> {
        let state_dir = self.state_dir.clone();
        persist::with_board(&state_dir, |board| {
            Ok(inbox::consume(&state_dir, board, now))
        })
        .unwrap_or_default()
    }

    /// 模型声明这张卡现在处于什么状态。这是除启动之外**唯一**写状态的入口。
    ///
    /// 不做迁移校验（只有一条：终态不可复活，由 `CardState::can_transition_to`
    /// 兜住）。模型有上下文，整张迁移表只会在正当场景上挡住它。
    pub fn set_state(
        &self,
        card_id: &str,
        state: CardState,
        detail: Option<&str>,
    ) -> Result<(), String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id) else {
                return Err(format!("unknown card: {card_id}"));
            };
            if card.state.is_terminal() && card.state != state {
                return Err(format!(
                    "card {card_id} is {:?}; a terminal state cannot be revived",
                    card.state
                ));
            }
            board
                .transition(&id, state)
                .map_err(|error| error.to_string())?;
            // 终态不该挂着一句为「还没做完」写的判词；其余状态用调用方给的判词
            // （`None` 表示无判词）。
            let detail = if state.is_terminal() {
                None
            } else {
                detail.map(str::to_string)
            };
            board
                .set_detail(&id, detail)
                .map_err(|error| error.to_string())?;
            if state == CardState::Running
                && let Some(card) = board.get_mut(&id)
            {
                card.auto_merge_opt_out = false;
            }
            Ok(())
        })
    }

    /// 用户主动取消一张卡片：任意非终态原子迁移到 `CardState::Cancelled`。
    ///
    /// - 未知卡或已处于终态时返回 `Ok(CancelCardOutcome::Denied(_))`，不修改卡片状态。
    /// - 清理 `detail`、`merge_queued_at`、`auto_merge_opt_out` 与进程内
    ///   `pending_stale_resumes`，但不删除 worktree/分支，也不强拆合并安全门
    ///   （由既有的 `is_merge_settled_state(Cancelled)` + 会话空闲/git 检查结算）。
    pub fn cancel_card(&self, card_id: &str) -> Result<CancelCardOutcome, String> {
        let id = CardId::new(card_id);
        let outcome = persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id) else {
                return Ok(CancelCardOutcome::Denied(format!(
                    "unknown card: {card_id}"
                )));
            };
            if card.state.is_terminal() {
                return Ok(CancelCardOutcome::Denied(format!(
                    "card {card_id} is already {:?} and cannot be cancelled",
                    card.state
                )));
            }
            let thread_id = card
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|tid| !tid.is_empty())
                .map(str::to_string);
            board
                .transition(&id, CardState::Cancelled)
                .map_err(|error| error.to_string())?;
            board
                .set_detail(&id, None)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.clear_merge_queued();
                card.auto_merge_opt_out = false;
            }
            Ok(CancelCardOutcome::Cancelled { thread_id })
        })?;
        if matches!(outcome, CancelCardOutcome::Cancelled { .. }) {
            let mut inner = self.lock();
            inner.pending_stale_resumes.retain(|queued| queued != &id);
        }
        Ok(outcome)
    }

    /// 整表替换一张卡的依赖，返回落盘后的列表（已去重、保持调用方给的顺序）。
    ///
    /// 走 `persist::with_board`：文件锁 + 严格读 + 原子写。这一层不再重复校验
    /// 环与合法性——`set_depends_on` 是唯一判据，多一份判断就多一处会漂移的地方。
    ///
    /// 锁内二次检查状态是刻意的：桌面端点击保存的瞬间，调度器可能刚把这张卡认领
    /// 成 `Running`。只在门外检查会写进一张已经开跑的卡（spec §5 风险 2）。
    pub fn set_deps(&self, card_id: &str, depends_on: Vec<String>) -> Result<Vec<String>, String> {
        let id = CardId::new(card_id);
        let deps: Vec<CardId> = depends_on.into_iter().map(CardId::new).collect();
        persist::with_board(&self.state_dir, |board| {
            board
                .set_depends_on(&id, deps)
                .map(|saved| saved.into_iter().map(|dep| dep.0).collect())
                .map_err(|error| error.to_string())
        })
    }

    /// 看板快照。控制面读的就是这个形状。
    pub fn list(&self) -> Value {
        let board = persist::read_board(&self.state_dir);
        let observations = crate::observation::load(&self.state_dir);
        // 一次读出，别在逐卡闭包里反复开文件。只读展示都经 `MergeJournal`。
        let journal = self.merge_journal();
        let holder = journal.read_holder();
        // 安全记录是**顶层**字段:它必须看得见,哪怕卡已经被归档/清掉。
        // 卡片的 detail 承载不了这件事,因为那时已经没有那张卡了。
        // 解析出的记录要留一份用于逐卡判定 `merging`：`Uncertain` 那条记录虽然
        // 还占着安全门，却**不是**一轮正在跑的合并，界面上不该挂「合并中」。
        // 坏读保留错误文本：它是「记录损坏，请人工检查」的唯一来源。
        let read_attempt = journal.read_attempt();
        let attempt_record = read_attempt.as_ref().ok().cloned().flatten();
        let (merge_attempt, merge_blocked_reason) = match &attempt_record {
            Some(record) => (
                json!({
                    "action_id": record.action_id,
                    "card_id": record.card_id,
                    "thread_id": record.thread_id,
                    "phase": record.phase,
                    "reason": record.reason,
                    "expected_workdir": record.expected_workdir,
                }),
                None,
            ),
            None => match &read_attempt {
                Ok(_) => (Value::Null, None),
                Err(error) => (Value::Null, Some(error.clone())),
            },
        };
        let drain = self.drain();
        let readiness = self.readiness();
        // 合并队列名次：1-based，判据与 `promote_merge_queue` 挑队首的那份
        // 完全一致。只数 `merge_queued`——已经在合并的那张卡是 `running`，
        // 它已经出队，不该继续占着「第 1 位」，否则后面真在等的卡要从 2 开始。
        let mut queued_for_merge: Vec<&Card> = board
            .visible()
            .filter(|card| card.state == CardState::MergeQueued)
            .collect();
        // 元素是 `&&Card`，比较器收 `&Card`：这里的一次解引用是类型转换，不是
        // 冗余闭包（直接写函数名会因 `&&Card` 与 `&Card` 不匹配而编译失败）。
        queued_for_merge.sort_by(|a, b| cmp_merge_queue_order(a, b));
        let merge_positions: std::collections::HashMap<&str, usize> = queued_for_merge
            .into_iter()
            .enumerate()
            .map(|(index, card)| (card.id.0.as_str(), index + 1))
            .collect();
        // 等待手动「恢复并继续」派发的卡片集合：只在这一段短锁里抄出来，
        // 不持锁做任何后续 I/O（读盘早已在上面完成）。
        let resume_pending_ids: std::collections::HashSet<CardId> = {
            let inner = self.lock();
            inner
                .pending_stale_resumes
                .iter()
                .cloned()
                .chain(
                    inner
                        .pending_actions
                        .values()
                        .filter(|pending| pending.kind == PendingKind::ResumeForStale)
                        .map(|pending| pending.card_id.clone()),
                )
                .collect()
        };
        json!({
            "merge_attempt": merge_attempt,
            "merge_blocked_reason": merge_blocked_reason,
            // 为什么现在不起新卡。`null` 表示没有阻塞。页面拿它显示一条横幅，
            // 而不是让用户面对一个"什么都没发生"的队列。
            "launch_blocked": self.launch_blocked_reason(),
            "drain": match &drain {
                crate::drain::Drain::Idle => json!({"state": "idle"}),
                crate::drain::Drain::OtherPlugin => json!({"state": "other_plugin"}),
                crate::drain::Drain::Draining { phase } => json!({"state": "draining", "phase": phase}),
                crate::drain::Drain::Unknown { detail } => json!({"state": "unknown", "detail": detail}),
            },
            "dependencies": readiness.dependencies,
            "conflicts": readiness.conflicts,
            // 过去一年（53 周 = 371 天）每日实现卡提交计数，包含已归档历史卡，
            // 供桌面端「年度提交活跃度」热力图渲染（稀疏 map，体积通常 < 2 KB）。
            "activity": {
                "days": board.submission_activity(chrono::Local::now().date_naive(), 371),
            },
            "cards": board.visible().map(|card| json!({
                "id": card.id.0,
                "state": card.state,
                "spec_path": card.spec_path,
                "plan_path": card.plan_path,
                // 依赖：`depends_on` 是持久化事实，后三个是**实时派生**的投影。
                // 已归档的前置卡不在 `cards[]` 里，所以必须在这里解析好标题与
                // 「是否满足」，前端抽屉无权也无从自己拼（spec §3.3）。
                "depends_on": card.depends_on.iter().map(|id| id.0.clone()).collect::<Vec<_>>(),
                "dependency_items": board.dependency_items(card),
                "blocked_by": board.blocked_by(card),
                "dependents": board.dependents(&card.id),
                "workdir": card.workdir,
                "thread_id": card.thread_id,
                "origin_thread_id": card.origin_thread_id,
                "kind": card.kind,
                "source": card.source_ref,
                "base": card.base_ref,
                "origin_card": card.origin_card.as_ref().map(|id| id.0.clone()),
                "detail": card.detail,
                "title": card.title,
                // 观测是**派生**的：卡写着 running 但会话没了就标 stale。
                // 它永远不写回卡片状态，只是个给人和桌面的角标。
                // 排队时刻（FIFO 依据）。不在队列里就是 null。
                "merge_queued_at": card.merge_queued_at.map(|at| at.to_rfc3339()),
                // 入队时刻与进入终态的时刻：桌面端靠它们把「已完成」列按最新完成
                // 在前排序。`enqueued_at` 始终存在；`terminal_at` 只有终态卡才有。
                "enqueued_at": card.enqueued_at.to_rfc3339(),
                "terminal_at": card.terminal_at.map(|at| at.to_rfc3339()),
                // 在合并队列里排第几（1-based）。不在队列里（含已在合并的那张）
                // 就是 null：名次是每拍重算的派生值，不落盘。
                "merge_queue_position": merge_positions.get(card.id.0.as_str()).copied(),
                // 谁在合并由 holder 说话，不靠状态：合并是一次会话回合，
                // 回合期间卡就是 running。
                // 「合并中」= 这条合并**仍在进行**。`Pending` / `Accepted` 才是；
                // `Uncertain` 表示我们不知道它跑完没有，那时卡多半已收尾，再挂
                // 「合并中」只会让人以为还有人在干活（spec §3.4 A）。
                //
                // 没有记录但 holder 指向它的极老数据仍按 holder 算：那是旧版
                // 留下的唯一凭据，清掉之前它就是「占着门的那个人」。
                "merging": match &attempt_record {
                    Some(record) => {
                        matches!(
                            record.phase,
                            MergePhase::Pending | MergePhase::Accepted
                        ) && record.card_id == card.id.0
                    }
                    None => holder
                        .as_ref()
                        .is_some_and(|holder| holder.card_id == card.id.0),
                },
                "stale": crate::observation::stale(card, &observations).is_some(),
                // 这张卡的手动「恢复并继续」请求是否还在等待派发（进程内队列，
                // 或在飞 `ResumeForStale`）。前端据此显示「恢复中…」并防重复点击。
                "resume_pending": resume_pending_ids.contains(&card.id),
                // 加载态投影：**唯一**的解读入口在 `observation`，这里不许
                // 自己再拿 `alive` 猜一遍。非 running / 无绑定 ID 就是 unknown
                // ——「没会话」和「没观测到」都不该冒充「已经没了」。
                "session_observation": card
                    .thread_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                    .map(|_| crate::observation::for_card(card, &observations).as_str()),
                // 这条观测是什么时候采的。unknown 不报时间：旧格式文件里的
                // `last_alive_at` 不是「这一拍看见了」的证据。
                "observed_at": card
                    .thread_id
                    .as_deref()
                    .and_then(|thread| observations.threads.get(thread))
                    .filter(|observation| {
                        observation.presentation()
                            != crate::observation::SessionObservation::Unknown
                    })
                    .and_then(crate::observation::Observation::presentation_at)
                    .map(|at| at.to_rfc3339()),
                "last_alive_at": card
                    .thread_id
                    .as_deref()
                    .and_then(|thread| observations.threads.get(thread))
                    .and_then(|observation| observation.last_seen_alive_at)
                    .map(|at| at.to_rfc3339()),
            })).collect::<Vec<_>>(),
        })
    }

    /// 仅测试用：把某张卡片的 `thread_id` 清成 `None`，模拟旧数据。
    ///
    /// 只搬字段、不碰产品逻辑；走一遍序列化契约而不是给 `Board` 开新的
    /// `&mut Card` 通道（那会为了测试扩大产品 API）。
    #[cfg(test)]
    pub(crate) fn clear_thread_id_for_test(&self, card_id: &str) {
        let state_dir = self.state_dir.clone();
        let _ = persist::with_board(&state_dir, |board| {
            let Ok(text) = std::fs::read_to_string(state_dir.join("board.json")) else {
                return Ok(());
            };
            let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
                return Ok(());
            };
            if let Some(cards) = value.get_mut("cards").and_then(Value::as_array_mut) {
                for card in cards {
                    if card.get("id").and_then(Value::as_str) == Some(card_id) {
                        card["thread_id"] = Value::Null;
                    }
                }
            }
            if let Ok(reloaded) = serde_json::from_value::<Board>(value) {
                *board = reloaded;
            }
            Ok(())
        });
    }

    /// 仅测试用：再排一张排队卡进 board 并落盘，供队列/名额用例搭台。
    #[cfg(test)]
    pub(crate) fn enqueue_card_for_test(&self, id: &str) {
        let _ = persist::with_board(&self.state_dir, |board| {
            board.enqueue(
                CardId::new(id),
                PathBuf::from(format!("{id}.spec.md")),
                PathBuf::from(format!("{id}.plan.md")),
                chrono::Local::now(),
            );
            Ok(())
        });
    }
}

mod driver_step;
mod launch;
mod leases;
mod merge_queue;
mod quota;

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod tests;
