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
use crate::persist;
use crate::quota;
use crate::resident;
use crate::worktree::{ensure_worktree, slugify};

/// 一次成功认领：卡片 id、它的 worktree、以及给会话用的标题。
pub struct LaunchClaim {
    pub card_id: String,
    pub workdir: PathBuf,
    pub title: String,
    /// 合并卡（`add-merge` 投递的那种）：没有实现计划，会话要做的是把
    /// `source` 合进 `base`。objective 因此是另一段文案。
    pub is_merge: bool,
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

/// 一条被受理的合并记录，此刻能不能安全地放掉（spec §8.2）。
///
/// 抽成纯函数是为了让释放与"故障矩阵"用同一个判据：这五条里少任何一条都会
/// 变成"模型写个 done 就把门放走了"，而那正是旧行为的 bug。
fn can_release_merge(
    phase: &crate::merge_attempt::MergePhase,
    pending: bool,
    accepted_on_tick: Option<u64>,
    tick_seq: u64,
    card_matches_and_finished: bool,
    thread: Option<&ThreadFacts>,
) -> bool {
    *phase == crate::merge_attempt::MergePhase::Accepted
        // 还有在飞的续跑动作:结果都没回来,谈不上结束。
        && !pending
        // 必须**晚于**受理那一拍。同一个 `driver/next` 请求里带的 idle 快照
        // 可能发生在结果生效之前,拿它当"已经停了"就是另一个早放。
        && accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)
        && card_matches_and_finished
        && thread.is_some_and(|fact| fact.alive && fact.idle)
}

/// 一张卡合并时的**来源分支**。
///
/// 独立合并卡把 source 落在 `source_ref` 上；实现卡没有这个字段——它的分支是
/// `next_launch` 建 worktree 时按 `kanban/<slug>` 起的。于是「空」不等于「没有
/// 来源」,只等于「按规则推导」:把空串拼进 objective 会让模型去合一个不存在的
/// 分支,而这正是合并回合唯一一次的输入。
fn merge_source(card: &yi_agent_kanban_core::card::Card) -> String {
    card.source_ref
        .as_deref()
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("kanban/{}", slugify(&card.id)))
}

/// 本拍宿主上报的会话事实里有没有这一个。
fn thread_fact<'a>(threads: &'a [ThreadFacts], thread_id: &str) -> Option<&'a ThreadFacts> {
    threads.iter().find(|fact| fact.thread_id == thread_id)
}

/// 合并队列的先后判据：FIFO 只看入队时刻；同一时刻（旧数据没有时间戳）按
/// `order` 再按 `id` 兜底，保证每次挑中的都是同一张。
///
/// 这份比较**必须只有一处**：`promote_merge_queue` 用它挑队首，`list` 用它算
/// 页面上的名次，`merge_request` 用它算回报的 `position`。各写一份，页面上写着
/// 「第 1 位」的卡和真正被推进的卡就会分家。
fn cmp_merge_queue_order(a: &Card, b: &Card) -> std::cmp::Ordering {
    (a.merge_queued_at, a.order, &a.id).cmp(&(b.merge_queued_at, b.order, &b.id))
}

/// `target` 前面还排着多少张 `MergeQueued` 卡（严格按 `cmp_merge_queue_order`）。
///
/// 注意两种呈现：`MergeRequest::Queued { position }` 是 **0-based 的前置数量**
/// （0 = 现在就是队首），而 `list()` 里的 `merge_queue_position` 是 **1-based 的
/// 展示序号**。它们同源（都数「排在我前面的」），但不要拿一个当另一个的入参。
fn merge_queue_ahead(board: &Board, target: &Card) -> usize {
    board
        .cards()
        .iter()
        .filter(|other| other.state == CardState::MergeQueued)
        .filter(|other| cmp_merge_queue_order(other, target) == std::cmp::Ordering::Less)
        .count()
}

/// 一张排队合并卡这一拍该怎么处置（`promote_merge_queue` 的分派结果）。
#[derive(Debug, Clone)]
enum MergeBinding {
    /// 回到原开发会话追加一轮。动作 id 由调用方填。
    Resume(ResumeLedger),
    /// 独立合并卡（没有实现计划）:沿用 `Launch`。
    Standalone,
    /// 这一拍先不派,但保留排队与顺位（例如宿主还不支持所需动作）。
    Defer { reason: String },
    /// 这一拍明显不可用（会话正忙）,连候选地位都让出去。
    Skip,
    /// 绑定本身有问题,只能交给人工。
    NeedsBinding { reason: String },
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
/// - 任何磁盘 I/O（`persist::with_board`、`merge_attempt::*`、`observation::*`、
///   读租约目录……统统不行）;
/// - 任何 `FileLock` 获取（`lease::acquire_in`、`merge_lock::acquire_with_holder`、
///   `quota::LocalActivity::publish`……）;
/// - 任何子进程;
/// - `kill(pid, 0)` 之类的存活探测（`merge_lock::holder_alive`）。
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
    merge_gate: Option<crate::merge_lock::MergeLock>,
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
    /// `ResumeForMerge` 的派发身份。结算必须能证明「这条回报属于我刚才发的那一
    /// 次」：动作 id 由本进程的 nonce 保证不撞，加上 action id 与派发时绑定的
    /// `(thread, workdir)`，迟到的旧回报、串了线的回报都对不上。
    resume: Option<ResumeLedger>,
    dispatched_at_tick: u64,
    dispatched_at: std::time::Instant,
}

/// 一次续跑派发的账：动作 id、期望绑定的 thread/workdir、原入队时刻。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResumeLedger {
    action_id: String,
    thread_id: String,
    expected_workdir: PathBuf,
    merge_queued_at: Option<DateTime<Local>>,
}

/// 动作种类。回报的处置因种类而异：`launch` 靠 `thread_id` 让卡进入 `running`；
/// `launch-for-merge` 是「为一张**没有会话的独立合并卡**开合并会话」，回报只落
/// `card_id → thread_id` 映射——那张卡的状态由模型自己维护，插件不替它翻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Launch,
    LaunchForMerge,
    /// 给**实现卡的原会话**追加一轮合并指令（本需求的核心动作）。
    ///
    /// 与 `LaunchForMerge` 的两点不同必须记住：① 它不占新会话，成功回报只落到
    /// 已有的 `card_id → thread_id` 上，而那张卡的绑定在派发时就已经定死；② 它的
    /// 失败分两类——busy 证明**没投递**（可以安全退队重排），其余会把这张卡交给
    /// 人工，但无论哪类都不能留下一个假的安全门。
    ResumeForMerge,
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
    fn lock_activity(&self) -> MutexGuard<'_, Option<quota::LocalActivity>> {
        self.activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 本拍**允许写进观测旁路**的会话 ID 集合。
    ///
    /// 只收「看板里真的有约束关系」的 ID，绝不把宿主整张热表抄进来：那样
    /// `observations.json` 会变成一份会话世界地图，谁在别的项目里聊过什么都要落
    /// 到本项目的 state-dir 里。
    ///
    /// 来源（全部要求非空 ID）：
    ///
    /// - 看板全体卡片的执行 `thread_id`（**含已归档**：归档卡的状态还要经
    ///   `list` 展示，剪掉就等于把它们的时间线抹了）；
    /// - 仍有效 merge attempt 记录里绑定的会话；
    /// - 本进程 `ResumeForMerge` 待办里的派发身份；
    /// - 命中本进程待办、且成功回报带来的 `Launch`/`LaunchForMerge` 会话。
    ///
    /// 明确排除：`origin_thread_id`（它是「用户在哪里点的」来源会话，不是执行
    /// 绑定）、陌生 `action_id` 带回来的 ID、purge 掉的孤儿记录、空/纯空白 ID。
    ///
    /// 锁顺序：先在短锁内复制待办标识，立刻释放，再去读 board/attempt。**绝不**
    /// 持 `inner` 读磁盘，也不持 board 锁等 `inner`。
    fn related_thread_ids(
        &self,
        results: &[DriverResult],
    ) -> Result<std::collections::BTreeSet<String>, String> {
        // 1) 短锁：只复制「动作 id → 种类/卡片/续跑身份」，马上放锁。
        let pending: Vec<(String, PendingKind, CardId, Option<String>)> = {
            let inner = self.lock();
            inner
                .pending_actions
                .iter()
                .map(|(action_id, action)| {
                    (
                        action_id.clone(),
                        action.kind,
                        action.card_id.clone(),
                        action
                            .resume
                            .as_ref()
                            .map(|ledger| ledger.thread_id.clone()),
                    )
                })
                .collect()
        };

        let mut relevant = std::collections::BTreeSet::new();
        let mut insert = |id: &str| {
            if !id.trim().is_empty() {
                relevant.insert(id.to_string());
            }
        };

        // 2) 看板：首次运行（文件不存在）= 空看板；坏读 = Err（回报还没消费，
        //    下一拍可以重试）。
        let board = persist::load_board_strict(&self.state_dir.join("board.json"))?;
        for card in board.cards() {
            if let Some(thread_id) = card.thread_id.as_deref() {
                insert(thread_id);
            }
        }

        // 3) 合并安全记录：它绑定的会话仍是本项目的一张卡在执行。
        if let Some(record) = crate::merge_attempt::read(&self.state_dir)?
            && let Some(thread_id) = record.thread_id.as_deref()
        {
            insert(thread_id);
        }

        // 4) 待办的续跑身份：那是「这条指令要投给谁」的既有绑定。
        for (_, kind, _, resume_thread) in &pending {
            if *kind == PendingKind::ResumeForMerge
                && let Some(thread_id) = resume_thread.as_deref()
            {
                insert(thread_id);
            }
        }

        // 5) 本拍成功回报带来的新绑定：只认命中本进程待办的动作。
        for result in results.iter().filter(|result| result.ok) {
            let Some((_, kind, _, resume_thread)) = pending
                .iter()
                .find(|(action_id, ..)| action_id == &result.action_id)
            else {
                continue;
            };
            match kind {
                // 新会话：回报带来的 ID 本身就是绑定。
                PendingKind::Launch | PendingKind::LaunchForMerge => {
                    if let Some(thread_id) = result.thread_id.as_deref() {
                        insert(thread_id);
                    }
                }
                // 续跑：只认**等于**派发身份的 ID。回别的 id 属于串线，
                // 结算层会把它标成 uncertain，观测层更不能替它建立新绑定。
                PendingKind::ResumeForMerge => {
                    if let (Some(reported), Some(expected)) =
                        (result.thread_id.as_deref(), resume_thread.as_deref())
                        && reported == expected
                    {
                        insert(reported);
                    }
                }
            }
        }

        Ok(relevant)
    }

    /// 本插件**唯一**的推进入口（spec D1 / §4.6）。
    ///
    /// 宿主每 tick 调一次。这里只做三件事：
    ///
    /// 1. **回报落账**（`card_id → thread_id` 只有这一个来源）；
    /// 2. **写观测旁路**（哪张卡还会话还活着——只写 `observations.json`）；
    /// 3. **启动下一张排队卡**（名额由全局租约按活会话计）。
    ///
    /// 它**不**判断任何卡片的意图：会话空闲不等于跑完了，git 有新提交也不等于
    /// 该验收，宿主重启更不等于卡死了。这些判断只有模型做得了，所以它们全部走
    /// `set_state`（CLI 的 `state` 动词）。
    /// 兼容入口：旧的 typed `threads` 调用面保留，内部委托给新入口。
    ///
    /// 显式 typed `ThreadFacts.alive` 是宿主**已提供**的证据（缺字段的保守默认
    /// 在 `dispatch` 解析时就已经分开了），所以这里把每个条目都算作
    /// `reported_alive`，`loaded` 为 `None`（没有完整快照能力）。
    ///
    /// 这不是「另一套流程」：归一化、保存、回报消费、gate、出租约全在
    /// [`Self::driver_step_with_loaded`] 里，只有一处顺序。
    pub fn driver_step(
        &self,
        threads: &[ThreadFacts],
        results: &[DriverResult],
        sessions_running: Option<u32>,
        // 宿主声明的能力。缺省（旧宿主）=> 一个都不支持：保留排队并说明原因，
        // 绝不猜、也绝不退化成本地能执行的动作。
        capabilities: &DriverCapabilities,
    ) -> Result<Option<DriverAction>, String> {
        let input = crate::driver_observation::ObservationInput {
            legacy: threads.to_vec(),
            reported_alive: threads
                .iter()
                .map(|thread| (thread.thread_id.clone(), thread.alive))
                .collect(),
            loaded: None,
        };
        self.driver_step_with_loaded(&input, results, sessions_running, capabilities)
    }

    /// 本插件**唯一**的推进入口（新签名）。
    ///
    /// 顺序是安全性质的一部分，不要重排：
    ///
    /// 1. 前置检查（租约目录）与相关 ID 读取；
    /// 2. 归一化本拍观测；
    /// 3. **原子保存**旁路——失败就整拍返回错误，绝不消费回报；
    /// 4. 推进 tick 序号、消费回报、gate 结算、补账、调度。
    ///
    /// 为什么保存必须早于消费：消费之后的租约对账读的是**已落盘**的旁路；
    /// 若先消费再落盘而落盘失败，回报已经没了、名额却还按旧文件算，那张卡
    /// 的账就永久丢了。失败时把错误交回宿主，下一拍会重发同一批 results。
    pub fn driver_step_with_loaded(
        &self,
        input: &crate::driver_observation::ObservationInput,
        results: &[DriverResult],
        sessions_running: Option<u32>,
        capabilities: &DriverCapabilities,
    ) -> Result<Option<DriverAction>, String> {
        // 前置检查必须**早于**消费回报：拿不到全局租约目录时 `next_launch` 只会
        // 整拍报错，而错误会让宿主把这批回报当作「没送到」重发；可回报已经消费
        // 掉了，重发的那份会被当成陌生动作丢弃，那次账就永久丢了。
        if self.leases_dir.is_none() {
            return Err("no lease directory".into());
        }

        // 开关关闭时**只观察、不派发**。
        //
        // 放在这里而不是只放在 `main.rs` 的循环里，是因为开关是**运行期**可改的：
        // 宿主把 tick 推进和开关分开（`driver/next` 只问"下一步做什么"），若这条
        // 路径不看开关，用户拨关之后已经跑起来的 daemon 仍会派活——那正是"关了
        // 还在跑"的现场。
        //
        // 但**绝不**在这里跳过观测与回报的落账：那会让 `results` 永远消费不掉、
        // 宿主每拍重发同一批动作。所以只是不走到"调度"那一步，前面全部照常。
        let enabled = self.switch_is_enabled();

        // 2) 相关 ID：只持久化看板真正绑定的执行会话，别把宿主全表抄进来。
        //    坏 board / 坏 attempt 在这里就报错——回报还没消费，下一拍可重试。
        let relevant = self.related_thread_ids(results)?;
        let previous = crate::observation::load(&self.state_dir);
        let normalized =
            crate::driver_observation::normalize(input, &relevant, &previous, chrono::Local::now());
        // 3) 旁路先落盘。失败 => 不推进序号、不消费回报、不释放任何资源。
        crate::observation::save(&self.state_dir, &normalized.file)
            .map_err(|error| format!("could not save session observations: {error}"))?;
        let threads = &normalized.facts;

        // 本拍序号先进。回报、观测、释放、派发都用同一个数字,所以"这一拍"
        // 在下面所有判断里含义一致。
        let tick_seq = {
            let mut inner = self.lock();
            inner.driver_tick_seq += 1;
            inner.driver_tick_seq
        };
        // 4) 回报：宿主上一拍执行的结果在这里落账。
        //
        // 这一拍要是结算了一次续跑合并，就**不再派新的合并**：退队的卡马上又
        // 满足条件，同一个 tick 里再派一次等于把"一拍一个动作"变成自旋重试，
        // 而这一拍还没有任何新观测能证明它这次不会又忙。
        let settled_merge = self.consume_results(results);
        // 合并回合一结束就还名额：这一步只能由持有 flock 的本进程做。
        self.release_gate_when_the_merge_is_over(threads, tick_seq);
        // 本拍的**全机余量**：峰值 − 全机运行会话数。合并队列与启动共用这一份——
        // 两者都是真实的模型回合，吃的是同一份额度。
        //
        // 扣减基准是宿主下发的全机计数，不是本看板自己的卡片状态：看板内那几张卡
        // 也在全机计数里，再减一次就是双重扣减；反过来，一张标了 `done` 但会话
        // 仍在跑回合的卡在租约里照样占着一个名额——状态只描述进展，不描述流量。
        let limit = self.calendar().limit_at(chrono::Local::now());
        // 先把本进程此刻的会话数**发布**到整机活动表，再算余量。顺序不能反：
        // 反了的话本拍读到的是上一拍的自己，刚起的会话会少算一个名额。
        self.publish_activity(sessions_running.unwrap_or(0));
        // 恰好在本拍到达的合法回报已在上面被消费；这里只回收既长期没有回报、
        // 又已超过最短拍数与墙钟窗口的普通 Launch。
        self.reap_expired_launches(tick_seq, std::time::Instant::now());
        // 先把租约池与本拍观测对齐：已空闲/已退出的旧会话立即还槽（即便开关关闭或
        // 余量为 0 也不把槽位留给僵尸记录；重启后正在跑的会话也能在 budget=0 时
        // 补领）。必须早于 `promote_merge_queue` 与 `next_launch`——否则旧卡占着
        // 名额时，合并队列连 `acquire_in` 都拿不到刚该被释放的槽位。
        self.reconcile_leases(limit);
        let budget = self.launch_budget(sessions_running);
        // 开关关闭：观测与回报已经落完账（上面几步），到此为止——不派发、不合并。
        // 这不是"失败"，宿主会拿到 `{"action": null}`，正是契约里"正常空闲"的形状。
        if !enabled {
            return Ok(None);
        }
        // 3) 合并队列：用户确认过的卡在这里排到队。放在启动之前——合并优先，
        //    且它一拍最多开一个、开完即返回，本拍不会再起新会话。
        //    余量为 0 时不动队：合并回合一样要跑一次真实的模型回合。
        if budget > 0
            && !settled_merge
            && let Some(action) = self.promote_merge_queue(limit, capabilities, threads)
        {
            return Ok(Some(action));
        }
        // 4) 启动：队首、有名额、日历放行 → 交出 `launch`。
        let cards = self.locked_cards();
        match self.next_launch(budget, chrono::Local::now()) {
            Ok(Some(claim)) => {
                let card = cards.iter().find(|card| card.id.0 == claim.card_id);
                let objective = if claim.is_merge {
                    let (source, base) = card
                        .map(|card| {
                            (
                                card.source_ref.clone().unwrap_or_default(),
                                card.base_ref.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default();
                    crate::tick::merge_objective(&source, &base, &claim.workdir)
                } else {
                    card.map(|card| crate::tick::engagement_objective_in(card, &self.state_dir))
                        .unwrap_or_else(|| {
                            crate::tick::engagement_objective_for_paths_in(
                                "",
                                "",
                                &claim.card_id,
                                &self.state_dir,
                            )
                        })
                };
                let action_id = self.mint_action_id();
                let card_id = CardId::new(claim.card_id.clone());
                let kind = if claim.is_merge {
                    PendingKind::LaunchForMerge
                } else {
                    PendingKind::Launch
                };
                self.remember_pending(&action_id, &card_id, kind);
                Ok(Some(DriverAction::Launch {
                    action_id,
                    driver_project: self.project_root.to_string_lossy().into_owned(),
                    driver_ref: claim.card_id.clone(),
                    card_id: claim.card_id.clone(),
                    workdir: claim.workdir,
                    title: claim.title,
                    objective,
                    // `state --self` 认卡号 + 定位主仓库看板。键名是插件的，
                    // 宿主只把它塞进 bash 的环境。
                    env: self.session_env(&claim.card_id),
                }))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                // worktree 建不出来时 `next_launch` 已经把卡记为 `failed`，所以
                // 这只是「本拍没有动作」，**不是**查询失败——回报的账已经记完，
                // 返回 Err 会诱使宿主重发那批回报。
                eprintln!("yi-agent kanban: launch failed: {error}");
                Ok(None)
            }
        }
    }

    /// 消费宿主回报的动作结果（spec D12）。
    ///
    /// 一律按 `action_id` 取出**待办条目**：取不到（重复投递、跨进程遗留、不认识
    /// 的 id）就整条忽略。这就是 at-least-once 的幂等实现——宿主重复投递同一
    /// `action_id` 不会二次生效，也不会重复记账名额。
    ///
    /// 摘除条目本身就是判重：第二条同 id 的回报从此查无此条。
    fn consume_results(&self, results: &[DriverResult]) -> bool {
        let mut settled_merge = false;
        for result in results {
            let Some(pending) = self.take_pending(&result.action_id) else {
                continue;
            };
            // 两种合并动作都会「结算一次合并」：实现卡的续跑，以及独立合并卡的
            // 首次 Launch。后者过去漏在这里，于是它放门之后就允许同一拍再派一张。
            if matches!(
                pending.kind,
                PendingKind::ResumeForMerge | PendingKind::LaunchForMerge
            ) {
                settled_merge = true;
            }
            // 迁移失败不再把条目放回：能失败的都是**不会再成功**的那种
            // （卡不存在、当前状态不接受该迁移），重试只是原地打转；真正还要
            // 推进的卡，下一拍的对账会重新看到它。
            if let Err(error) = self.apply_result(&pending, result) {
                eprintln!(
                    "yi-agent kanban: could not apply result for {}: {error}",
                    pending.card_id
                );
            }
        }
        settled_merge
    }

    /// 把一条已认领的回报落到看板上。
    fn apply_result(&self, pending: &PendingAction, result: &DriverResult) -> Result<(), String> {
        match (pending.kind, result.ok) {
            (PendingKind::Launch, true) => match result.thread_id.as_deref() {
                // 映射落地：`running` + 记下 thread id。
                Some(thread_id) => self.mark_running(&pending.card_id.0, thread_id),
                // `ok` 却没有 thread id：无从记账，只能不落状态（会话确实起了，
                // 但它不在宿主的 `threads` 里，谁也对不上）。
                None => {
                    eprintln!(
                        "yi-agent kanban: launch of {} reported ok without a thread_id",
                        pending.card_id
                    );
                    Ok(())
                }
            },
            // 启动失败：卡 `failed` 并让出名额——失败的启动是可恢复的，
            // 不是死胡同（旧宿主在 `release` 里做的是同一件事）。原因经
            // `mark_terminal` 落到卡片上，`list` 读得到（spec §4.6）。
            (PendingKind::Launch, false) => {
                let reason = result
                    .error
                    .clone()
                    .unwrap_or_else(|| "launch failed".to_string());
                self.mark_terminal(&pending.card_id.0, "failed", Some(&reason))
            }
            // 独立合并卡的会话回报：成功要升格安全记录（否则它永远停在
            // `Pending`，放门判据永远不会满足），失败要真的把资源还回去。
            (PendingKind::LaunchForMerge, ok) => self.settle_standalone_merge(pending, result, ok),
            // 续跑原会话的结果。**所有分支都必须先证明这条结果属于我刚才发的那
            // 一次**:动作 id 之外再核对绑定,迟到的旧结果、串线的结果才伤不到
            // 当前的 attempt（spec §6.10）。
            (PendingKind::ResumeForMerge, ok) => self.settle_resume_merge(pending, result, ok),
        }
    }

    /// 结算一次独立合并卡（`LaunchForMerge`）的回报。
    ///
    /// 独立合并卡与实现卡的关键差别：`dispatch_standalone` 写安全记录时还**没有**
    /// `thread_id`（新会话要等宿主回报），所以记录是 `Pending`。这条回报就是那个
    /// 缺口：
    ///
    /// - **成功**：落 `card_id → thread_id` 映射，把记录升到 `Accepted` 并回填
    ///   `thread_id`，再把 `merge_accepted_on_tick` 记成本拍。少了任何一步，记录都
    ///   会停在 `Pending`，而 `can_release_merge` 只对 `Accepted` 放门——这个项目的
    ///   合并门就再也开不了局。
    /// - **失败**：会话从没起来，记录与名额都不该留着。这里**不能**用
    ///   `merge_finish`：记录还在时它只回 `Waiting`，名额会永久卡在本进程。
    ///
    /// 两条分支都先证明这条回报属于**盘上那一条**记录（`card` + `action` 都对得上），
    /// 迟到的旧回报对不上时什么都不做。
    fn settle_standalone_merge(
        &self,
        pending: &PendingAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        let current = crate::merge_attempt::read(&self.state_dir)?;
        let matching = current
            .as_ref()
            .filter(|rec| rec.action_id == result.action_id && rec.card_id == pending.card_id.0);
        if ok {
            let thread_id = result
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let Some(thread_id) = thread_id else {
                // 会话确实起了，但它不在宿主的 `threads` 里，谁也对不上。留一条
                // `Pending` 会让放门判据永远等不到，只能交人工。
                eprintln!(
                    "yi-agent kanban: merge launch of {} reported ok without a thread_id",
                    pending.card_id
                );
                if let Some(current) = matching {
                    return self.mark_merge_uncertain(
                        current,
                        "standalone merge launch reported ok without a thread_id",
                    );
                }
                return Ok(());
            };
            // 盘上那条记录对不上（迟到的旧回报、或人工恢复过）：整条忽略。
            // 卡片映射也不写——写它等于把一张卡的 thread 记到另一次动作上。
            let Some(current) = matching else {
                return Ok(());
            };
            persist::with_board(&self.state_dir, |board| {
                board
                    .set_thread_id(&pending.card_id, thread_id.to_string())
                    .map_err(|error| error.to_string())
            })?;
            let accepted = crate::merge_attempt::MergeAttemptRecord {
                thread_id: Some(thread_id.to_string()),
                phase: crate::merge_attempt::MergePhase::Accepted,
                ..current.clone()
            };
            crate::merge_attempt::save(&self.state_dir, &accepted)?;
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
            return Ok(());
        }
        // 失败：会话没起来。记录还在时按 (card, action) 精确回收本次那条。
        if let Some(current) = matching {
            self.release_dispatch_resources(&current.card_id, &current.action_id);
            return Ok(());
        }
        // 记录已经不在了（迟到的旧回报、或人工恢复过）。卡片状态不动——模型什么
        // 都没做，看板不该替它编一个。但名额可能仍在本进程手里（记录被外部清掉
        // 的情况），所以这里必须让 `merge_finish` 兜一次底：记录不存在时它会真的
        // 放门，否则本项目的合并门就永久卡死了。
        let _ = self.merge_finish(&pending.card_id.0);
        Ok(())
    }

    /// 结算一次 `ResumeAppend` 的回报。
    ///
    /// 成功**不**写卡片状态:那张卡的状态是模型自己声明的（`state --self`）,
    /// 插件替它翻成 `done` 就等于篡改事实。成功只意味着"指令进到 prompt 了",
    /// 于是把安全记录从 `Pending` 升到 `Accepted`,并记下**第几拍**受理——清理
    /// 还要等一拍之后的 idle 观测（spec §8.2）。
    fn settle_resume_merge(
        &self,
        pending: &PendingAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        let Some(ledger) = pending.resume.as_ref() else {
            return Err("a resume result arrived with no dispatch record".to_string());
        };
        // 安全记录必须仍是**我这一条**。别人的记录说明世界已经变了,
        // 这时唯一正确的动作是什么都不做(既不结算也不清门)。
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(());
        };
        if current.action_id != ledger.action_id
            || current.card_id != pending.card_id.0
            || current.thread_id.as_deref() != Some(ledger.thread_id.as_str())
        {
            eprintln!(
                "yi-agent kanban: ignoring a result for {} that does not match the \
                 merge attempt on record",
                ledger.action_id
            );
            return Ok(());
        }
        if ok {
            // 成功后必须回**原** thread id。回别的 id 等于把绑定写坏,按不安全处理。
            if result.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                return self.mark_merge_uncertain(
                    &current,
                    "the resume reported a different thread id than the card's own session",
                );
            }
            let accepted = crate::merge_attempt::MergeAttemptRecord {
                phase: crate::merge_attempt::MergePhase::Accepted,
                ..current
            };
            crate::merge_attempt::save(&self.state_dir, &accepted)?;
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
            return Ok(());
        }
        match result.error_code.as_deref() {
            // busy 证明指令**没进** prompt 通道:可以安全地把卡退回队列,
            // 保留原入队时刻(与顺位),并清掉本次的门与安全记录。
            Some("busy") => self.requeue_after_busy_merge(pending, ledger, &current),
            // 绑定不可用:再试也不会成功,交给人工。
            Some("thread_not_found") | Some("workdir_missing") | Some("restore_failed") => self
                .hand_merge_to_human(
                    pending,
                    &current,
                    &format!(
                        "the card's own session could not be resumed ({})",
                        result.error_code.as_deref().unwrap_or_default()
                    ),
                ),
            // 明确没投递,但原因不是绑定:同样确定可以重试,交人工是为了一次
            // 只说清一次,而不是让队列反复抖。
            Some("delivery_failed") => self.hand_merge_to_human(
                pending,
                &current,
                "the merge instruction never reached the card's session",
            ),
            // 未知码 / 没有码:不知道有没有投递,只能保守阻塞。
            other => self.mark_merge_uncertain(
                &current,
                &format!(
                    "the resume failed without a recognised error code ({})",
                    other.unwrap_or("none reported")
                ),
            ),
        }
    }

    /// busy:退回 `MergeQueued`,**保留**原入队时刻与顺位。
    ///
    /// 只在卡确实还是本次派发推进去的 `Running` 且绑定没变时退。模型或用户
    /// 这一拍已经写了别的状态,就不覆盖他们的判断。
    fn requeue_after_busy_merge(
        &self,
        pending: &PendingAction,
        ledger: &ResumeLedger,
        current: &crate::merge_attempt::MergeAttemptRecord,
    ) -> Result<(), String> {
        let id = pending.card_id.clone();
        let restored = persist::with_board(&self.state_dir, |board| {
            let Some(live) = board.get(&id).cloned() else {
                return Ok(false);
            };
            if live.state != CardState::Running
                || live.thread_id.as_deref() != Some(ledger.thread_id.as_str())
                || live.workdir.as_ref() != Some(&ledger.expected_workdir)
            {
                // 卡已经不在我留下的那个状态上了:不覆盖。
                return Ok(false);
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&id) {
                // 原时刻:重排的卡不该因为等过一次就掉到队尾。
                match ledger.merge_queued_at {
                    Some(at) => live.mark_merge_queued(at),
                    None => live.clear_merge_queued(),
                }
            }
            Ok(true)
        })?;
        // 卡已不归本次处置:记录也必须留着,因为它可能已经投递给别的 attempt。
        if !restored {
            return self.mark_merge_uncertain(
                current,
                "a busy result arrived after the card left the dispatching state",
            );
        }
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// 确定不重试:交给人工，并清掉本次的资源与安全记录。
    fn hand_merge_to_human(
        &self,
        pending: &PendingAction,
        current: &crate::merge_attempt::MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let _ = persist::with_board(&self.state_dir, |board| {
            if board
                .get(&pending.card_id)
                .is_some_and(|live| live.state == CardState::Running)
            {
                board
                    .transition(&pending.card_id, CardState::NeedsYou)
                    .map_err(|error| error.to_string())?;
            }
            board
                .set_detail(&pending.card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        });
        let _ = self.mark_terminal(&pending.card_id.0, "needs_you", Some(reason));
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// 标成不确定:**保留**安全门，只把原因说出来。
    fn mark_merge_uncertain(
        &self,
        current: &crate::merge_attempt::MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let uncertain = crate::merge_attempt::MergeAttemptRecord {
            phase: crate::merge_attempt::MergePhase::Uncertain,
            reason: Some(reason.to_string()),
            ..current.clone()
        };
        crate::merge_attempt::save(&self.state_dir, &uncertain)?;
        eprintln!(
            "yi-agent kanban: merge attempt {} is uncertain: {reason}",
            current.action_id
        );
        Ok(())
    }

    /// 收回本次派发占的进程内资源（gate、租约）与磁盘上的安全记录。
    ///
    /// **只清属于本次的东西**:安全记录走 CAS（card + action 都对上才删）,
    /// holder 走 CAS（card + 本进程 pid）。别人的记录一概不碰。
    fn release_dispatch_resources(&self, card_id: &str, action_id: &str) {
        let cleared = crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id);
        if let Err(error) = cleared {
            // 清不掉:安全门仍在,这是**正确**的保守结局,但必须让人看见。
            eprintln!("yi-agent kanban: {error}");
        }
        let (gate, lease) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            (
                inner.merge_gate.take(),
                inner.leases.remove(&CardId::new(card_id)),
            )
        };
        // 锁外清 holder 再放 OS 锁：清 holder 时仍持有 gate（若本进程拥有），
        // 防止其他进程提前抢锁后再被我们误删。
        crate::merge_lock::clear_holder_if_matches(&self.state_dir, card_id, std::process::id());
        drop(gate);
        drop(lease);
    }

    /// 看板快照（克隆）：一次决策取一份，避免边决策边读到漂移的状态。
    ///
    /// 直接读盘（`persist::read_board`）而不是读内存：board.json 是唯一真相
    /// （单源点），别的进程（CLI、另一个 daemon）可能刚刚改过它。
    /// 队列推进：把队首那张可用的合并卡交出去。
    ///
    /// 这里有两类卡,处置**必须不同**（spec §6.8）:
    ///
    /// - **实现卡**:回到它自己的开发会话(`ResumeAppend`)。合并是那张卡的最后一步,
    ///   上下文全在原会话里;另起一个会话去合并,等于让一个没有上下文的陌生人替
    ///   它收尾——这正是本需求要修的 bug。
    /// - **独立合并卡**(`kind == Merge`,没有实现计划):沿用 `Launch`。它的会话
    ///   只做合并,本来就没有"原会话"可回。
    ///
    /// **顺序**是"先会话名额、后 merge.lock"（spec §6.4）。反过来会占着合并锁
    /// 等额度,期间本项目所有合并都被堵住,而它们本可以排在后面等着。
    fn promote_merge_queue(
        &self,
        limit: u16,
        capabilities: &DriverCapabilities,
        threads: &[ThreadFacts],
    ) -> Option<DriverAction> {
        // 严格读:一份读不懂的看板不能让本拍凭"看起来是空的"就什么都不做,
        // 更不能让后续写入覆盖它。直接报出来。
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        };
        // 已经有人在合并:holder 指向任何卡,本拍就不动。锁本身是判定依据,
        // 不另设 `Merging` 状态（spec §8）。
        match crate::merge_lock::read_holder_strict(&self.state_dir) {
            Ok(Some(_)) => return None,
            Ok(None) => {}
            Err(error) => {
                // 记录写坏了:门的归属不可知,不能当成"没人合并"。
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        }
        // 在飞的安全记录(含上一条还没结算的):本拍不派任何合并动作。
        // 它独立于卡片,所以卡被归档/清掉了也照样拦（spec §8.1）。
        match crate::merge_attempt::read(&self.state_dir) {
            Ok(None) => {}
            Ok(Some(_)) => return None,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        }
        let mut candidates: Vec<Card> = board
            .cards()
            .iter()
            .filter(|card| card.state == CardState::MergeQueued)
            .cloned()
            .collect();
        if candidates.is_empty() {
            return None;
        }
        // FIFO 只看入队时刻;同一时刻（旧数据没有时间戳）按 order 再按 id 兜底,
        // 保证每拍挑中的是同一张。判据与 `list` 报出的名次共用一份。
        candidates.sort_by(cmp_merge_queue_order);
        let leases_dir = self.leases_dir.clone()?;
        for card in candidates {
            // 实现卡要先确认能回到原会话,否则连名额都不该拿:一张缺绑定的卡
            // 交给人工,而不是占着额度反复重试。
            let resume = match self.merge_binding(&card, capabilities, threads) {
                MergeBinding::Resume(ledger) => Some(ledger),
                MergeBinding::Standalone => None,
                MergeBinding::Defer { reason } => {
                    let _ = self.defer_merge(&card.id, &reason);
                    continue;
                }
                MergeBinding::Skip => {
                    // 这一拍明显不可用（会话正忙）:不占锁、不改时间,继续看后面的。
                    continue;
                }
                MergeBinding::NeedsBinding { reason } => {
                    let _ = self.mark_terminal(&card.id.0, "needs_you", Some(&reason));
                    // 退队时刻一并清掉,免得它下次又被当成"排了很久"的候选。
                    let _ = persist::with_board(&self.state_dir, |board| {
                        if let Some(live) = board.get_mut(&card.id) {
                            live.clear_merge_queued();
                        }
                        Ok(())
                    });
                    continue;
                }
            };
            // a) 会话名额。拿不到就整拍不推进——名额是全机共享的,换一张卡也
            //    一样拿不到,继续试只是白烧 CPU。
            //
            // 已经在跑的卡（绑定变了、或模型早写了一轮）不该再领第二份:
            //    `reconcile_leases` 已经按活会话给它记过一份。
            let already_leased = {
                let inner = self.lock();
                inner.leases.contains_key(&card.id)
            };
            // 名额拿不到就整拍不推进（换一张卡也一样拿不到）。
            let lease = if already_leased {
                None
            } else {
                Some(lease::acquire_in(&leases_dir, limit as usize)?)
            };
            // b) 合并锁。拿不到说明别的进程刚抢到:把本次新领的名额放回,换下一张。
            let gate = match crate::merge_lock::acquire_with_holder(&self.state_dir, &card.id.0) {
                Ok(crate::merge_lock::MergeAttempt::Granted(lock))
                | Ok(crate::merge_lock::MergeAttempt::Reclaimed(lock)) => lock,
                Ok(crate::merge_lock::MergeAttempt::Busy { .. }) => {
                    if let Some(lease) = lease {
                        drop(lease);
                    }
                    continue;
                }
                Err(error) => {
                    // 记录读不懂 / 写不下:门的归属不可知,这一拍不能派合并。
                    // 只还本次名额,不动别人的记录。
                    eprintln!("yi-agent kanban: {error}");
                    drop(lease);
                    return None;
                }
            };
            // c) 目标树与 objective。
            let action_id = self.mint_action_id();
            match resume {
                Some(mut ledger) => {
                    ledger.action_id = action_id.clone();
                    if let Some(action) = self.dispatch_resume(&card, &ledger, gate, lease) {
                        return Some(action);
                    }
                    // 落盘失败:安全门与名额都留着,本拍不再派别的。下一拍重来。
                    return None;
                }
                None => {
                    if let Some(action) = self.dispatch_standalone(&card, &action_id, gate, lease) {
                        return Some(action);
                    }
                    return None;
                }
            }
        }
        None
    }

    /// 这张合并卡该走哪条路。
    ///
    /// 返回值刻意把"跳过"与"交给人工"分开:前者是这一拍的临时状态（会话正忙）,
    /// 后者是已确定不可自动处理的绑定问题。把两者混在一起会让一张忙卡被错误地
    /// 标成 `needs_you`。
    fn merge_binding(
        &self,
        card: &Card,
        capabilities: &DriverCapabilities,
        threads: &[ThreadFacts],
    ) -> MergeBinding {
        if card.kind == CardKind::Merge {
            return MergeBinding::Standalone;
        }
        // 能力先于预算:旧宿主不声明 `resume_append` 时,这一拍就算有余量也不能
        // 交出它执行不了的动作,更不能退化成 `Launch`（那会切断上下文）。
        if !capabilities.supports("resume_append") {
            return MergeBinding::Defer {
                reason: "the host does not declare the `resume_append` action; \
                         upgrade the host (and restart the old daemon) so an authorized \
                         merge can continue in this card's own session"
                    .to_string(),
            };
        }
        let thread_id = card
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let workdir = card.workdir.clone();
        let (thread_id, workdir) = match (thread_id, workdir) {
            (Some(thread_id), Some(workdir)) => (thread_id.to_string(), workdir),
            _ => {
                // 不猜、不去别的目录找一个"看着像"的会话。缺绑定就只能人工处理。
                return MergeBinding::NeedsBinding {
                    reason: "this card has no bound development session (thread id or \
                             workdir is missing), so its authorized merge cannot continue \
                             in the original conversation; resume it by hand"
                        .to_string(),
                };
            }
        };
        // 观测说它活着且不空闲:很可能还在跑,这一拍不打断它。缺观测是允许的——
        // 最终由宿主的 busy 判断兜底（spec §6.2）。
        if let Some(fact) = thread_fact(threads, &thread_id)
            && fact.alive
            && !fact.idle
        {
            return MergeBinding::Skip;
        }
        MergeBinding::Resume(ResumeLedger {
            action_id: String::new(),
            thread_id,
            expected_workdir: workdir,
            merge_queued_at: card.merge_queued_at,
        })
    }

    /// 派发前的最后一次重验与落盘。**全部在 board 锁内**:先写安全记录、
    /// 再写 `Running`,两步都成功才把动作交出去。
    fn dispatch_resume(
        &self,
        card: &Card,
        ledger: &ResumeLedger,
        gate: crate::merge_lock::MergeLock,
        lease: Option<Lease>,
    ) -> Option<DriverAction> {
        // 目标树要在写记录**之前**准备好:准备失败就不该留下任何安全记录。
        // 合并在这棵树里做,而开发树只用来定位原会话。
        //
        // `base` 只算一次:派发失败时要 CAS 清掉安全记录,而 objective 也要用它。
        let base = card
            .base_ref
            .clone()
            .unwrap_or_else(|| crate::merge::default_branch(&self.project_root));
        let target = match merge::prepare(&self.project_root, &base) {
            Ok(tree) => tree.path,
            Err(error) => {
                eprintln!(
                    "yi-agent kanban: cannot prepare a tree for {}: {error}",
                    card.id.0
                );
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        let record = crate::merge_attempt::MergeAttemptRecord {
            version: crate::merge_attempt::ATTEMPT_VERSION,
            action_id: ledger.action_id.clone(),
            card_id: card.id.0.clone(),
            thread_id: Some(ledger.thread_id.clone()),
            expected_workdir: ledger.expected_workdir.clone(),
            phase: crate::merge_attempt::MergePhase::Pending,
            merge_queued_at: ledger.merge_queued_at,
            reason: None,
        };
        let staged = persist::with_board(&self.state_dir, |board| {
            // CAS:重验这一张仍是 MergeQueued、绑定与原入队时间都没被换过。
            let live = board
                .get(&card.id)
                .cloned()
                .ok_or_else(|| "the card disappeared while dispatching".to_string())?;
            if live.state != CardState::MergeQueued {
                return Err(format!("the card is {:?}, not merge_queued", live.state));
            }
            if live.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                return Err("the card's session binding changed while dispatching".to_string());
            }
            if live.workdir.as_ref() != Some(&ledger.expected_workdir) {
                return Err("the card's workdir changed while dispatching".to_string());
            }
            if live.merge_queued_at != ledger.merge_queued_at {
                return Err("the card's queue position changed while dispatching".to_string());
            }
            // 先只在内存里迁移;`with_board` 只在闭包返回 `Ok` 时才把看板落盘。
            // 于是「安全记录落盘 → 看板落盘(Running)」是同一次提交,而**记录在
            // 前**:中途崩溃留下的是「有记录 + 卡仍 MergeQueued」,重启会阻塞而不是
            // 重派（spec §8.1）。反过来（先写 Running）会留下一个没有记录、却已
            // 经在跑的合并。
            board
                .transition(&card.id, CardState::Running)
                .map_err(|error| error.to_string())?;
            // 退队标记与 `Running` 在**同一次提交**里落地:两次 `with_board` 会留下
            // 一个「已 Running、还带着 merge_queued_at」的中间窗口,那一拍里这张
            // 卡既不该再排队、又看起来像刚排进来的。
            if let Some(live) = board.get_mut(&card.id) {
                live.clear_merge_queued();
            }
            crate::merge_attempt::save(&self.state_dir, &record)
                .map_err(|error| format!("could not record the merge attempt: {error}"))
        });
        if let Err(error) = staged {
            // 看板没提交 = `Running` 没落盘;动作也没交出去,名额与 holder 都不留。
            //
            // 记录可能已经写进去了（失败发生在写记录之后）。这里**能确认**动作没
            // 交出去,所以按 spec §8.1 的允许做一次 CAS 清理;留一条没人能自动结算的
            // 记录会把这个项目的合并永久堵死。
            let _ = crate::merge_attempt::clear_if_matches(
                &self.state_dir,
                &card.id.0,
                &ledger.action_id,
            );
            eprintln!(
                "yi-agent kanban: could not start the merge for {}: {error}",
                card.id
            );
            let _ = crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                &card.id.0,
                std::process::id(),
            );
            drop(gate);
            drop(lease);
            return None;
        }
        // 记录与 `Running` 都已落盘,现在才把动作交出去。
        //
        // 防御:提交内存态前重验合并门仍空着。`promote_merge_queue` 全程不持锁,
        // 同一进程的另一拍理论上可能已经拿到门;此时**不能**覆盖它。按 CAS 清掉
        // 本次刚写的记录与 holder,把门和名额丢在锁外,返回 `None`。
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                // 被替换的旧租约留到锁外 drop：`Lease` 的 drop 会走 `flock`
                // 释放，持 `Inner` 做这件事正是本分支要消灭的违约。
                let replaced = lease.and_then(|lease| inner.leases.insert(card.id.clone(), lease));
                let dispatched_at_tick = inner.driver_tick_seq;
                inner.pending_actions.insert(
                    ledger.action_id.clone(),
                    PendingAction {
                        card_id: card.id.clone(),
                        kind: PendingKind::ResumeForMerge,
                        resume: Some(ledger.clone()),
                        dispatched_at_tick,
                        dispatched_at: std::time::Instant::now(),
                    },
                );
                Ok(replaced)
            }
        };
        let replaced = match committed {
            Ok(replaced) => replaced,
            Err((gate, lease)) => {
                eprintln!(
                    "yi-agent kanban: merge gate already occupied while committing {}",
                    card.id
                );
                let _ = crate::merge_attempt::clear_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    &ledger.action_id,
                );
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        drop(replaced);
        let source = merge_source(card);
        Some(DriverAction::ResumeAppend {
            action_id: ledger.action_id.clone(),
            card_id: card.id.0.clone(),
            thread_id: ledger.thread_id.clone(),
            workdir: ledger.expected_workdir.clone(),
            objective: crate::tick::queued_merge_objective(
                &card.id.0,
                &source,
                &base,
                &ledger.expected_workdir,
                &target,
                &self.state_dir,
            ),
            env: self.session_env(&card.id.0),
        })
    }

    /// 独立合并卡:沿用既有 `Launch` 路径（spec §6.8）。
    fn dispatch_standalone(
        &self,
        card: &Card,
        action_id: &str,
        gate: crate::merge_lock::MergeLock,
        lease: Option<Lease>,
    ) -> Option<DriverAction> {
        let base = card
            .base_ref
            .clone()
            .unwrap_or_else(|| crate::merge::default_branch(&self.project_root));
        let workdir = match merge::prepare(&self.project_root, &base) {
            Ok(tree) => tree.path,
            Err(error) => {
                eprintln!(
                    "yi-agent kanban: cannot prepare a tree for {}: {error}",
                    card.id.0
                );
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        let record = crate::merge_attempt::MergeAttemptRecord {
            version: crate::merge_attempt::ATTEMPT_VERSION,
            action_id: action_id.to_string(),
            card_id: card.id.0.clone(),
            thread_id: card.thread_id.clone(),
            expected_workdir: workdir.clone(),
            phase: crate::merge_attempt::MergePhase::Pending,
            merge_queued_at: card.merge_queued_at,
            reason: None,
        };
        // 与 `dispatch_resume` 同一顺序:先在内存里迁移,再写安全记录,最后才是
        // 看板提交。记录在前意味着崩溃留下「有记录、卡未 Running」——阻塞而非重派。
        let staged = persist::with_board(&self.state_dir, |board| {
            board
                .transition(&card.id, CardState::Running)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&card.id) {
                live.clear_merge_queued();
            }
            board
                .set_workdir(&card.id, workdir.clone())
                .map_err(|error| error.to_string())?;
            crate::merge_attempt::save(&self.state_dir, &record)
                .map_err(|error| format!("could not record the merge attempt: {error}"))
        });
        if let Err(error) = staged {
            // 同 `dispatch_resume`:动作没交出去,记录若已写就 CAS 清掉。
            let _ = crate::merge_attempt::clear_if_matches(&self.state_dir, &card.id.0, action_id);
            eprintln!(
                "yi-agent kanban: could not start the merge for {}: {error}",
                card.id
            );
            let _ = crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                &card.id.0,
                std::process::id(),
            );
            drop(gate);
            drop(lease);
            return None;
        }
        // 与 `dispatch_resume` 同一防御:提交内存态前重验合并门仍空着。已有门
        // 说明另一拍抢先,不能覆盖;按 CAS 清掉本次记录与 holder,锁外释放。
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                // 同 `dispatch_resume`：被替换的旧租约留到锁外 drop。
                let replaced = lease.and_then(|lease| inner.leases.insert(card.id.clone(), lease));
                let dispatched_at_tick = inner.driver_tick_seq;
                inner.pending_actions.insert(
                    action_id.to_string(),
                    PendingAction {
                        card_id: card.id.clone(),
                        kind: PendingKind::LaunchForMerge,
                        resume: None,
                        dispatched_at_tick,
                        dispatched_at: std::time::Instant::now(),
                    },
                );
                Ok(replaced)
            }
        };
        let replaced = match committed {
            Ok(replaced) => replaced,
            Err((gate, lease)) => {
                eprintln!(
                    "yi-agent kanban: merge gate already occupied while committing {}",
                    card.id
                );
                let _ =
                    crate::merge_attempt::clear_if_matches(&self.state_dir, &card.id.0, action_id);
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        drop(replaced);
        Some(DriverAction::Launch {
            action_id: action_id.to_string(),
            driver_project: self.project_root.to_string_lossy().into_owned(),
            driver_ref: card.id.0.clone(),
            card_id: card.id.0.clone(),
            objective: crate::tick::queued_merge_objective(
                &card.id.0,
                card.source_ref.as_deref().unwrap_or_default(),
                &base,
                &card.workdir.clone().unwrap_or_default(),
                &workdir,
                &self.state_dir,
            ),
            workdir,
            title: String::new(),
            env: self.session_env(&card.id.0),
        })
    }

    /// 记下"这张卡这一拍先不动"的原因,但不反复刷盘/刷日志（spec §5.2）。
    fn defer_merge(&self, card_id: &CardId, reason: &str) -> Result<(), String> {
        persist::with_board(&self.state_dir, |board| {
            let current = board
                .get(card_id)
                .and_then(|card| card.detail.clone())
                .unwrap_or_default();
            if current == reason {
                return Ok(());
            }
            board
                .set_detail(card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        })
    }

    /// 合并视图配置：并发字段来自注入的 home（`None` 时回退真实 `$HOME`）。
    ///
    /// 峰值**只认全局层**（限的是全机总流量，每项目各配一个峰值必然超发），
    /// 项目层只贡献节拍、归档宽限这些与配额无关的字段。
    fn calendar(&self) -> yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        use yi_agent_kanban_core::calendar::ConcurrencyCalendar;
        match self.home.as_deref() {
            Some(home) => ConcurrencyCalendar::load_merged_in(&self.state_dir, home),
            None => ConcurrencyCalendar::load_merged(&self.state_dir),
        }
    }

    /// 本看板此刻处于 `Running` 的卡片数。
    ///
    /// 只给「没有宿主快照」的手工通路用（`board.next_launch`）。自动化调度用
    /// 宿主下发的**全机**运行数——本看板的数只是它的子集，拿它再减一次就是
    /// 双重扣减。
    ///
    /// 口径就是「卡在这一刻是不是 `Running`」，不看槽位绑定：`MergeQueued`
    /// 尚未开跑、`AwaitingMerge`/`NeedsYou`/终态都已停，都不算。
    pub fn board_running_count(&self) -> usize {
        self.locked_cards()
            .iter()
            .filter(|card| card.state == CardState::Running)
            .count()
    }

    /// 本拍还能起几个会话：全机峰值 − **整机**已用。
    ///
    /// # 为什么不能直接用 `sessions_running`
    ///
    /// 宿主下发的 `sessions.running` 是**它自己那个进程**看到的全机数字。两个
    /// 实例各自拿它去比同一个总上限，两边都会看到"还有余量"，合计就超了
    /// （G3 §6.3）。这台机器上同时可能跑着桌面壳、CLI、以及另一个实例的插件。
    ///
    /// 所以已用量取两处证据的**较大者**，不相加：
    ///
    /// 1. 整机活动表：每个活实例在 `<quota-domain>/activity/` 下持有 flock 并
    ///    写着自己的会话数。存活由锁判定（进程退出释放、`SIGSTOP` 不释放），
    ///    不按时间猜。
    /// 2. 宿主上报值：旧宿主、或活动目录写不进去时，这是唯一来源。
    ///
    /// 不是相加的理由：本进程的会话既在自己的活动行里、又在宿主上报值里，相加
    /// 会把它算两遍，于是"还有一个名额"变成"一个都没有"。
    ///
    /// 活动表读不出来（配额域不可解析、目录损坏）时**退回宿主上报值**，而不是
    /// 当成 0：当成 0 会让每个读失败的实例都以为整机空闲，那正是超发的形态。
    fn launch_budget(&self, sessions_running: Option<u32>) -> usize {
        let limit = self.calendar().limit_at(chrono::Local::now()) as usize;
        let Some(used) = self.machine_usage(sessions_running) else {
            // 配额都不存在就不该自动起任务（G3 §6.2）。没有配置时 `limit`
            // 来自内置默认值，此时保持原有「按日历限额」行为，但活动表读不到
            // 就别再假装知道整机状态。
            return match sessions_running {
                Some(running) => limit.saturating_sub(running as usize),
                None => limit,
            };
        };
        limit.saturating_sub(used as usize)
    }

    /// 整机已用会话数：活动表与宿主上报取**较大者**，不相加。`None` 表示
    /// 两处都没有可信证据。
    fn machine_usage(&self, sessions_running: Option<u32>) -> Option<u32> {
        let observed = self
            .quota_domain()
            .and_then(|domain| crate::quota::observe_machine(&domain).ok());
        match (observed, sessions_running) {
            (Some(observed), reported) => {
                let total = observed.total();
                // 本进程的会话已在活动行里；上报值可能更新（例如刚起了一个
                // 还没来的及发布的会话），取较大者既不会双扣也不会漏。
                Some(total.max(reported.unwrap_or(0)))
            }
            (None, Some(reported)) => Some(reported),
            (None, None) => None,
        }
    }

    /// 本实例的配额域。`None` 表示无法定位共享域——调用方必须**阻止**新的
    /// 自动任务，而不是自造一个池（G3 §6.2）。
    pub fn quota_domain(&self) -> Option<crate::quota::QuotaDomain> {
        let home = match self.home.clone() {
            Some(home) => home,
            None => yi_agent_paths::os_home()?,
        };
        crate::quota::QuotaDomain::resolve(&home)
    }

    /// 把本实例此刻的会话数发布到整机活动表。
    ///
    /// 每拍调用一次。失败只打日志：活动登记是**观测**，它坏了应当让
    /// `launch_budget` 退回宿主上报值，而不是让整拍失败——整拍失败会让宿主
    /// 把已消费的回报当成没送到而重发。
    fn publish_activity(&self, sessions: u32) {
        let Some(domain) = self.quota_domain() else {
            eprintln!(
                "yi-agent kanban: no shared quota domain (HOME unset); \
                 cross-instance activity cannot be published"
            );
            return;
        };
        let owner = format!("{}-{}", self.instance_owner_prefix(), std::process::id());
        // 活动登记是**叶子锁**：`publish` 会写磁盘，绝不能把它塞进 `inner`。
        let mut guard = self.lock_activity();
        let activity = guard.get_or_insert_with(|| crate::quota::LocalActivity::new(domain, owner));
        if let Err(error) = activity.publish(sessions) {
            eprintln!("yi-agent kanban: could not publish activity: {error}");
        }
    }

    /// 本实例在整机活动表里的唯一名字。
    ///
    /// 只取项目目录末段 + pid **不够**：同一个宿主进程可以托管多个项目的看板
    /// （`dispatch_with_service` 里的两个 `BoardService` 就是），它们的 pid 相同、
    /// 项目名可能相同，于是两行活动会落到同一个文件——一个覆盖另一个，整机
    /// 用量少算一半，两个实例于是各自再拿一份额度。
    ///
    /// 所以名字里带**状态目录的全路径摘要**：路径本身已经是每个看板唯一的。
    /// 尾部仍留 pid，让人一眼看出是哪个进程写的。
    fn instance_owner_prefix(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.state_dir.to_string_lossy().as_bytes());
        let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
        format!("kanban-{hex}")
    }

    fn locked_cards(&self) -> Vec<Card> {
        persist::read_board(&self.state_dir).cards().to_vec()
    }

    /// 卡片会话由插件注入的环境变量：卡号 + 主仓库看板状态目录。
    ///
    /// 两个都要。`SUPERPOWERS_KANBAN_CARD` 让 `state --self` 认出是哪张卡；
    /// `SUPERPOWERS_KANBAN_STATE_DIR` 让 CLI 在 worktree 的 cwd 下仍能找到主仓库
    /// 看板——没有它，`default_state_dir()` 会退回 cwd，落到一块不存在的空看板，
    /// `state --self awaiting_merge` 报 `unknown card`。键名是插件的，宿主只透传。
    fn session_env(&self, card_id: &str) -> Vec<(String, String)> {
        vec![
            ("SUPERPOWERS_KANBAN_CARD".to_string(), card_id.to_string()),
            (
                "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                self.state_dir.to_string_lossy().into_owned(),
            ),
        ]
    }

    /// 新动作 id。带 `action_nonce`（pid + 时间戳）才不会与上一进程遗留的
    /// 动作撞击：若 id 只是本进程内的序号，重启后旧回报会被误认成新动作。
    fn mint_action_id(&self) -> String {
        let mut inner = self.lock();
        inner.next_action_seq += 1;
        format!("act-{}-{}", inner.action_nonce, inner.next_action_seq)
    }

    fn remember_pending(&self, action_id: &str, card_id: &CardId, kind: PendingKind) {
        let mut inner = self.lock();
        let dispatched_at_tick = inner.driver_tick_seq;
        inner.pending_actions.insert(
            action_id.to_string(),
            PendingAction {
                card_id: card_id.clone(),
                kind,
                resume: None,
                dispatched_at_tick,
                dispatched_at: std::time::Instant::now(),
            },
        );
    }

    /// 测试用：登记一条带派发身份的待办（生产侧只有 `dispatch_resume` 会建这种）。
    #[cfg(test)]
    fn remember_pending_with_resume(
        &self,
        action_id: &str,
        card_id: &CardId,
        kind: PendingKind,
        thread_id: &str,
    ) {
        let mut inner = self.lock();
        let dispatched_at_tick = inner.driver_tick_seq;
        inner.pending_actions.insert(
            action_id.to_string(),
            PendingAction {
                card_id: card_id.clone(),
                kind,
                resume: Some(ResumeLedger {
                    action_id: action_id.to_string(),
                    thread_id: thread_id.to_string(),
                    expected_workdir: self.project_root.clone(),
                    merge_queued_at: None,
                }),
                dispatched_at_tick,
                dispatched_at: std::time::Instant::now(),
            },
        );
    }

    /// 取出并摘除待办条目：摘除即「这条回报已生效」，重复投递自然落空。
    fn take_pending(&self, action_id: &str) -> Option<PendingAction> {
        self.lock().pending_actions.remove(action_id)
    }

    /// 自动归档「已到终态且超过宽限期」的卡；返回被归档的 id。
    ///
    /// 宽限期取自项目自己的日历（`archive_grace_hours`，默认 24）。每次 tick 读一次，
    /// 不缓存进 `Inner`——`Inner` 只放看板与租约，多一个字段要多一处同步。
    /// **永不**归档 `awaiting_merge`/`needs_you`/`running`/`queued`（`is_terminal` 已排除）。
    pub fn archive_due(&self, now: DateTime<Local>) -> Vec<CardId> {
        let hours = yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_preferring_new(
            &self.state_dir,
        )
        .archive_grace_hours;
        let grace = chrono::Duration::hours(hours.min(24 * 30) as i64);
        persist::with_board(&self.state_dir, |board| Ok(board.archive_due(now, grace)))
            .unwrap_or_default()
    }

    /// 检查队首实现卡的 worktree 是否已就绪；若未就绪则触发单通道后台预建并返回 `Ok(false)`。
    ///
    /// 返回 `Ok(true)` 表示可以进入同步认领（队空、独立合并卡或目标 worktree 已存在）。
    /// 整个过程**不修改卡片状态、不占租约**，避免把耗时的 `git worktree add` 放在
    /// `driver/next` 的 3 秒超时路径里。
    fn ensure_head_worktree_ready_async(&self) -> Result<bool, String> {
        // 后台预建仍在途时，本拍必须等：`git worktree add` 会先建出
        // `<target>/.git` 再检出工作树，若只看 `.git` 是否存在就会把半成品
        // worktree 当成就绪。槽位只在 `WorktreePrepGuard::drop`（即
        // `ensure_worktree` 返回）后清空，所以 `worktree_prep.is_none()` 时
        // 看到的 `.git` 一定来自已完成预建或既有 worktree。
        if self.lock().worktree_prep.is_some() {
            return Ok(false);
        }

        let candidate: Option<CardId> = persist::with_board(&self.state_dir, |board| {
            let Some(card_id) = board.next_startable() else {
                return Ok(None);
            };
            let is_merge = board
                .get(&card_id)
                .is_some_and(|card| card.kind == CardKind::Merge);
            if is_merge {
                return Ok(None);
            }
            Ok(Some(card_id))
        })?;
        let Some(card_id) = candidate else {
            return Ok(true);
        };

        let target = crate::worktree::worktree_path(&self.project_root, &card_id);
        if target.join(".git").exists() {
            // `.git` 存在不够：可能在第一步检查之后有预建刚启动，其 git 已建出
            // `.git` 而仍在检出。再短锁复核一次槽位。
            if self.lock().worktree_prep.is_some() {
                return Ok(false);
            }
            return Ok(true);
        }

        // 严格单通道串行：已有任意后台建树在跑，本拍直接等下一拍，避免多条
        // `git worktree add` 并发抢 `.git/index.lock`。
        {
            let mut inner = self.lock();
            if inner.worktree_prep.is_some() {
                return Ok(false);
            }
            inner.worktree_prep = Some(WorktreePrep {
                card_id: card_id.clone(),
            });
        }

        let inner = Arc::clone(&self.inner);
        let project_root = self.project_root.clone();
        let state_dir = self.state_dir.clone();
        let branch = format!("kanban/{}", slugify(&card_id));
        let worker_card_id = card_id.clone();
        let spawn_result = std::thread::Builder::new()
            .name(format!("kanban-wt-{}", slugify(&card_id)))
            .spawn(move || {
                let _guard = WorktreePrepGuard {
                    inner,
                    card_id: worker_card_id.clone(),
                };
                if let Err(error) = ensure_worktree(&project_root, &worker_card_id, &branch) {
                    let reason = format!("worktree for {} failed: {error}", worker_card_id);
                    let _ = persist::with_board(&state_dir, |board| {
                        // 仅当卡片仍处于 Queued 时标 Failed，避免覆盖期间人工操作。
                        if board
                            .get(&worker_card_id)
                            .is_some_and(|card| card.state == CardState::Queued)
                        {
                            let _ = board.transition(&worker_card_id, CardState::Failed);
                            let _ = board.set_detail(&worker_card_id, Some(reason.clone()));
                        }
                        Ok(())
                    });
                    eprintln!("yi-agent kanban: background {reason}");
                }
            });

        if let Err(error) = spawn_result {
            let mut inner = self.lock();
            if inner
                .worktree_prep
                .as_ref()
                .is_some_and(|prep| prep.card_id == card_id)
            {
                inner.worktree_prep = None;
            }
            return Err(format!(
                "could not spawn background worktree builder for {}: {error}",
                card_id.0
            ));
        }

        Ok(false)
    }

    /// 认领下一张排队卡：先补账本进程已占的槽位，再领新租约、建 worktree。
    ///
    /// 名额的判据只有一条：**全局租约池还有空位**。卡片状态不参与——一张标了
    /// `done` 但会话仍在跑回合的卡仍然占着它的租约；反过来，仅加载但已空闲的
    /// 会话不占槽（见 `reconcile_leases` 与 `Observation::holds_lease`）。
    pub fn next_launch(
        &self,
        budget: usize,
        now: DateTime<Local>,
    ) -> Result<Option<LaunchClaim>, String> {
        // 全机余量为 0：这一拍不起会话。合并队列与启动共用这份余量，所以闸门
        // 必须在拿租约**之前**——否则会先占一个槽才发现起不了。
        if budget == 0 {
            return Ok(None);
        }
        // 自动任务闸门：排空中或上游依赖缺失时不认领新卡。
        //
        // 放在拿租约**之前**是硬要求：先占槽再发现起不了，槽会白占一拍，
        // 而排空期间那一拍正是屏障在等的。返回 `Ok(None)` 而不是 `Err`：
        // "本拍没有动作"是正常结论，报错会诱使宿主把已经消费的回报判成没送到。
        if let Some(reason) = self.launch_blocked_reason() {
            eprintln!("yi-agent kanban: not launching: {reason}");
            return Ok(None);
        }
        let Some(dir) = self.leases_dir.as_deref() else {
            return Err("no lease directory".into());
        };
        // 租约池按**峰值**开，不用 `budget`：`acquire_in` 按 `0..limit` 编号复用
        // 槽位，拿会变小的 `budget` 去开池会让两批会话撞到同一个槽。
        let limit = self.calendar().limit_at(now) as usize;
        // 先补账，再占槽（全程不持 Inner）：内存里的租约可能已经对应到死掉的
        // 会话（或反过来说，磁盘上还有活会话但本进程是刚重启的，手里一个租约
        // 都没有）。这一步把「谁该占槽」与「实际占槽」对齐，否则重启后名额会被
        // 别的项目抢走。
        self.reconcile_leases(limit as u16);
        if self.async_worktree && !self.ensure_head_worktree_ready_async()? {
            return Ok(None);
        }
        // 再占槽：拿不到就说明名额已满（含本进程自己已持有的）。
        let Some(lease) = lease::acquire_in(dir, limit) else {
            return Ok(None);
        };

        struct ClaimedCard {
            card_id: CardId,
            is_merge: bool,
            base_ref: Option<String>,
            title: String,
        }

        // 阶段 1：短 `board.lock` 认领并落盘 `Running`（无 Inner、无 git 子进程）。
        //
        // 认领即占槽：卡片一旦进了 `Running`，它就必须有租约兜着，所以租约在
        // 认领**之前**就拿到了；队空时把它原地丢掉（drop 即释放）。
        let claimed = persist::with_board(&self.state_dir, |board| {
            let Some(card_id) = board.claim_next_launch() else {
                return Ok(None);
            };
            let (is_merge, base_ref) = board
                .get(&card_id)
                .map(|card| (card.kind == CardKind::Merge, card.base_ref.clone()))
                .unwrap_or((false, None));
            let title = title_for(board, &card_id);
            Ok(Some(ClaimedCard {
                card_id,
                is_merge,
                base_ref,
                title,
            }))
        })?;
        let Some(claimed) = claimed else {
            drop(lease);
            return Ok(None);
        };

        // 阶段 2：双锁皆无，在锁外执行 git 子进程准备 worktree。
        //
        // 这是本函数唯一做重活的地方，也正是必须两阶段的原因：`merge::prepare`
        // 与 `ensure_worktree` 会 fork git、可能跑几秒。若还把 `inner` 或
        // `board.lock` 攥在手里，整个 daemon 这一拍都被一次 git 调用拖住。
        let workdir_result = if claimed.is_merge {
            let base = claimed
                .base_ref
                .unwrap_or_else(|| merge::default_branch(&self.project_root));
            merge::prepare(&self.project_root, &base).map(|worktree| worktree.path)
        } else {
            let branch = format!("kanban/{}", slugify(&claimed.card_id));
            ensure_worktree(&self.project_root, &claimed.card_id, &branch)
                .map_err(|error| error.to_string())
        };

        // 阶段 3：短 `board.lock` 落账（写 workdir 或标 Failed），再短锁 Inner
        // 入库租约。
        let workdir = match workdir_result {
            Ok(path) => path,
            Err(error) => {
                // 认领即占槽：建 worktree 失败必须把卡片标为 Failed **并落盘**，
                // 否则它会卡在 Running 永远不再被认领。
                //
                // 判词一并落盘：这是全自动路径上最常见的启动失败，只写 stderr
                // 的话重启后无处可查。**先落盘，再返回 `Err`**——`with_board`
                // 在闭包返回 `Err` 时不会保存，所以闭包必须成功返回，错误留到
                // 这里再抛。
                let reason = format!("worktree for {} failed: {error}", claimed.card_id);
                let _ = persist::with_board(&self.state_dir, |board| {
                    if board.get(&claimed.card_id).is_some() {
                        let _ = board.transition(&claimed.card_id, CardState::Failed);
                        let _ = board.set_detail(&claimed.card_id, Some(reason.clone()));
                    }
                    Ok(())
                });
                // 卡片没启动成功，名额必须还回池子，否则这一槽白占一拍。
                drop(lease);
                return Err(reason);
            }
        };

        if let Err(error) = persist::with_board(&self.state_dir, |board| {
            board
                .set_workdir(&claimed.card_id, workdir.clone())
                .map_err(|err| err.to_string())
        }) {
            drop(lease);
            return Err(error);
        }

        // 短锁入库：同一张卡若已有一份租约（并发补账），旧的那份在锁外 drop。
        let replaced = {
            let mut inner = self.lock();
            inner.leases.insert(claimed.card_id.clone(), lease)
        };
        drop(replaced);

        Ok(Some(LaunchClaim {
            card_id: claimed.card_id.0,
            workdir,
            title: claimed.title,
            is_merge: claimed.is_merge,
        }))
    }

    /// 把本进程持有的租约与「正在跑回合的活会话」对齐。
    ///
    /// 判据只有一条：**这张卡的会话此刻是否还在跑回合**（`Observation::holds_lease`
    /// == `alive && idle != Some(true)`）。卡片的 `state` 完全不参与——一张被模型
    /// 标成 `done` 但回合还在跑的卡仍然烧 token，名额就该继续占着；反过来，会话
    /// 虽然还留在宿主内存热表里（`loaded`）却已经空闲，就不该再占全局并发位。
    /// 把这两件事混为一谈，正是「7 张 `done` 卡的僵尸会话永久锁死名额池」那次
    /// 线上事故的根因。这正是用户裁决的「并发只看是否在运行」。
    ///
    /// 两个方向都要补：
    ///
    /// - **放**：租约对应的会话已经不在观测里、已不活，或已明确空闲——名额还回去；
    /// - **领**：board.json 里有 `running` 卡、观测说它的会话还在跑，而本进程手里
    ///   没有它的租约——daemon 重启后的常态，不补领的话别的项目会把名额抢走。
    ///
    /// 三类卡**永远**保留租约：
    ///
    /// 1. 会话观测为正在跑回合或旧格式缺省（`alive && idle != Some(true)`）；
    /// 2. 会话还没被观测过（daemon 刚起、宿主还没上报）——缺证据不是死亡的证据，
    ///    凭它放名额会直接超限；
    /// 3. 刚认领、`thread_id` 还没回来的卡（它有一个在飞的 `launch` 动作）——
    ///    这是最容易漏的一类：若不保留，每拍都会先丢掉自己的名额再抢回来，
    ///    中间那一瞬足以让另一张卡启动。
    ///
    /// **锁纪律**：磁盘读取（board.json / 观测 / merge journal）全部在取 `Inner`
    /// 之前完成；`Inner` 只在两段短临界区里被持有——第一段算出「要放谁、要补
    /// 谁」，第二段把新租约入库。`flock`（`lease::acquire_in`）与 drop 租约都在
    /// 锁外，因此持 `self.lock()` 时不做任何 I/O、不碰 `FileLock`。
    fn reconcile_leases(&self, limit: u16) {
        let Some(dir) = self.leases_dir.as_deref() else {
            return;
        };
        let observations = crate::observation::load(&self.state_dir);
        let cards = persist::read_board(&self.state_dir).cards().to_vec();
        // 合并安全记录保护的卡集合：这三个阶段都说明「一次合并可能还在写目标
        // 树」。它们的会话这一拍哪怕没被完整快照命中，也**不能**凭一次未加载
        // 就把 lease 提前放走——放走的一瞬间别的项目就会在同一个名额上再起一个
        // 会话。记录坏读时同样不启动新动作：宁可本拍不动，也不猜。
        let protected: std::collections::HashSet<CardId> =
            match crate::merge_attempt::read(&self.state_dir) {
                Ok(Some(record)) => match record.phase {
                    crate::merge_attempt::MergePhase::Pending
                    | crate::merge_attempt::MergePhase::Accepted
                    | crate::merge_attempt::MergePhase::Uncertain => {
                        std::collections::HashSet::from([CardId::new(record.card_id)])
                    } // 未知阶段是坏记录，上面 `read` 已经会报错；这里保守不保护。
                },
                // 坏 journal：不新增动作（下面的 retain/acquire 全部跳过）。
                Err(error) => {
                    eprintln!("yi-agent kanban: {error}; leaving leases untouched");
                    return;
                }
                Ok(None) => std::collections::HashSet::new(),
            };

        // 短锁：计算活会话集合、抽离过期租约（留到锁外 drop）、并列出待补领卡号。
        let (stale, missing) = {
            let mut inner = self.lock();
            let awaiting_thread: std::collections::HashSet<CardId> = inner
                .pending_actions
                .values()
                .filter(|pending| pending.kind == PendingKind::Launch)
                .map(|pending| pending.card_id.clone())
                .collect();
            let live: std::collections::HashSet<CardId> = cards
                .iter()
                .filter(
                    |card| match card.thread_id.as_deref().filter(|id| !id.is_empty()) {
                        Some(thread) => match observations.threads.get(thread) {
                            Some(observation) => observation.holds_lease(),
                            // **没观测到**：对已交付的卡按「不活」算，其余按「活」算。
                            //
                            // 保守地把「缺证据」当「还活着」是为了不超发并发位——
                            // 一张刚认领、宿主还没上报的卡，若凭缺失就放名额，
                            // 同一拍里会凭空多出一个位子。但这个保守只对**可能
                            // 还在起跑线上**的卡成立。
                            //
                            // `done` / `cancelled` 的卡没有在飞的动作，它身上的
                            // thread_id 只是历史记录。线上出过事故：三张 `done` 卡
                            // 带着旧 thread_id，`observations.json` 恰是空的（daemon
                            // 刚重启、宿主还没上报），于是它们被永久判为「活」，全局
                            // 名额被占满，后面 `queued` 的卡一张都起不来，日志只说
                            // 「no slot could be re-adopted」——看起来像没有名额，
                            // 实际是名额被早就跑完的卡占着。
                            //
                            // 这里**不**用 `is_terminal()`：`failed` 虽也是终态，却常
                            // 是「会话还活着但报了失败」（见 `release` 的契约与用例
                            // `a_released_card_keeps_its_slot_while_its_session_is_alive`），
                            // 那种情况名额必须继续算它头上。
                            //
                            // 有记录时就只看 `holds_lease()`：`alive` 只说明「会话还
                            // 在宿主热表里」，不代表它在跑回合。仅加载但已 `idle` 的
                            // 会话（典型是旧 `done` 卡）必须靠这一条立刻还槽，否则
                            // 名额会被它永久占死——这正是本次要修的 bug。
                            None => !matches!(card.state, CardState::Done | CardState::Cancelled),
                        },
                        None => {
                            card.state == CardState::Running && awaiting_thread.contains(&card.id)
                        }
                    },
                )
                .map(|card| card.id.clone())
                .collect();

            // 放：不再对应活会话的租约一律抽出来（drop 即归还名额）。受保护的
            // 合并卡例外——见 `protected` 的注释。
            let stale_keys: Vec<CardId> = inner
                .leases
                .keys()
                .filter(|card_id| !live.contains(*card_id) && !protected.contains(*card_id))
                .cloned()
                .collect();
            let mut stale = Vec::with_capacity(stale_keys.len());
            for key in stale_keys {
                if let Some(lease) = inner.leases.remove(&key) {
                    stale.push(lease);
                }
            }

            // 领：只给「活着的」卡补租约。受保护但这一拍看起来不活的卡不在
            // `live` 里，所以也不会被领第二份——同卡永远只持一份 lease。
            let missing: Vec<CardId> = cards
                .iter()
                .filter(|card| live.contains(&card.id) && !inner.leases.contains_key(&card.id))
                .map(|card| card.id.clone())
                .collect();
            (stale, missing)
        };

        // 先在锁外归还过期槽位，确保本轮补领可立即复用：`acquire_in` 扫的是
        // 文件锁，过期槽位还开着的话这一拍就补不回来（下一条卡会白等一拍）。
        drop(stale);

        let mut acquired = Vec::new();
        for card_id in missing {
            match lease::acquire_in(dir, limit as usize) {
                Some(lease) => acquired.push((card_id, lease)),
                None => {
                    eprintln!(
                        "yi-agent kanban: {} has a live session but no slot could be re-adopted",
                        card_id.0
                    );
                }
            }
        }

        if !acquired.is_empty() {
            let mut excess = Vec::new();
            {
                let mut inner = self.lock();
                // 补领期间另一拍可能已经给同一张卡补过租约：多出来的那份留到
                // 锁外 drop，避免持锁做释放。
                for (card_id, lease) in acquired {
                    match inner.leases.entry(card_id) {
                        std::collections::hash_map::Entry::Occupied(_) => excess.push(lease),
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(lease);
                        }
                    }
                }
            }
            drop(excess);
        }
    }

    /// 启动时补领本进程既有活会话的全局名额（`next_launch` 每拍也会做一次）。
    pub fn adopt_running_leases(&self, limit: u16) {
        self.reconcile_leases(limit);
    }

    /// 回收长时间未收到宿主回报的普通 `Launch` 动作（不确定宿主是否已创建会话）。
    ///
    /// 必须在 `consume_results` 之后、`reconcile_leases` 之前调用：
    /// - 恰好在本拍到达的合法回报已被正常消费，不会误杀；
    /// - 摘除 `pending_actions` 并把卡片转入 `NeedsYou` 后，随后的 `reconcile_leases`
    ///   会自动释放该卡占用的全局并发租约。
    fn reap_expired_launches(&self, tick_seq: u64, now: std::time::Instant) {
        let expired: Vec<(String, CardId, u64, u64)> = {
            let mut inner = self.lock();
            let keys: Vec<String> = inner
                .pending_actions
                .iter()
                .filter_map(|(action_id, pending)| {
                    if pending.kind != PendingKind::Launch {
                        return None;
                    }
                    let elapsed_ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                    let elapsed_time = now.saturating_duration_since(pending.dispatched_at);
                    if elapsed_ticks >= LAUNCH_ACK_MIN_TICKS
                        && elapsed_time >= self.launch_ack_timeout
                    {
                        Some(action_id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            keys.into_iter()
                .filter_map(|action_id| {
                    inner.pending_actions.remove(&action_id).map(|pending| {
                        let ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                        let secs = now
                            .saturating_duration_since(pending.dispatched_at)
                            .as_secs();
                        (action_id, pending.card_id, ticks, secs)
                    })
                })
                .collect()
        };

        for (action_id, card_id, ticks, secs) in expired {
            let reason = format!(
                "launch action {action_id} received no acknowledgement from host after \
                 {ticks} ticks ({secs}s); cannot confirm whether a session was started — \
                 inspect and re-queue manually"
            );
            let transitioned = persist::with_board(&self.state_dir, |board| {
                let Some(card) = board.get(&card_id) else {
                    return Ok(false);
                };
                let unbound = card
                    .thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .is_none();
                if card.state != CardState::Running || !unbound {
                    return Ok(false);
                }
                board
                    .transition(&card_id, CardState::NeedsYou)
                    .map_err(|error| error.to_string())?;
                board
                    .set_detail(&card_id, Some(reason.clone()))
                    .map_err(|error| error.to_string())?;
                Ok(true)
            });
            match transitioned {
                Ok(true) => eprintln!(
                    "yi-agent kanban: expired unacknowledged launch {action_id} for {} -> needs_you",
                    card_id.0
                ),
                Ok(false) => {}
                Err(error) => eprintln!(
                    "yi-agent kanban: failed to expire launch {action_id} for {}: {error}",
                    card_id.0
                ),
            }
        }
    }

    /// 当 `driver/next` 返回的 `Launch` 动作在 IPC 写回阶段失败（如 `Broken pipe`）
    /// 时调用：此时 100% 确定宿主没有收到该动作、没有创建会话，因此安全回滚到 `Queued`
    /// 并立即释放并发租约。
    ///
    /// 严格限定于普通实现卡的 `PendingKind::Launch`；合并动作由 `merge.attempt.json`
    /// 独立兜底，绝不在此处回滚。
    pub fn rollback_undelivered_launch(&self, action_id: &str) {
        let (card_id, lease) = {
            let mut inner = self.lock();
            let is_plain_launch = inner
                .pending_actions
                .get(action_id)
                .is_some_and(|pending| pending.kind == PendingKind::Launch);
            if !is_plain_launch {
                return;
            }
            let Some(pending) = inner.pending_actions.remove(action_id) else {
                return;
            };
            let lease = inner.leases.remove(&pending.card_id);
            (pending.card_id, lease)
        };
        // 锁外释放文件锁租约。
        drop(lease);

        let rolled_back = persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&card_id) else {
                return Ok(false);
            };
            let unbound = card
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .is_none();
            if card.state != CardState::Running || !unbound {
                return Ok(false);
            }
            board
                .transition(&card_id, CardState::Queued)
                .map_err(|error| error.to_string())?;
            let _ = board.set_detail(&card_id, None);
            Ok(true)
        });
        match rolled_back {
            Ok(true) => eprintln!(
                "yi-agent kanban: rolled back undelivered launch {action_id} for {} to queued",
                card_id.0
            ),
            Ok(false) => {}
            Err(error) => eprintln!(
                "yi-agent kanban: failed to roll back undelivered launch {action_id} for {}: {error}",
                card_id.0
            ),
        }
    }

    /// 会话已起来：记下 thread id。
    ///
    /// **不碰卡片状态**：会话起来这件事只说明「插件交出去的动作成功了」，卡的
    /// 状态由模型声明。`Running` 是模型通常会写的第一个状态，但那是它的选择，
    /// 不是 daemon 的推断。
    pub fn mark_running(&self, card_id: &str, thread_id: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        let thread_id = thread_id.to_string();
        persist::with_board(&self.state_dir, |board| {
            board
                .set_thread_id(&id, thread_id)
                .map_err(|error| error.to_string())?;
            let _ = board.set_detail(&id, None);
            Ok(())
        })
    }

    /// 会话收尾：迁移到某个非终态结果并释放槽位。
    ///
    /// `detail` 是这张卡的判词（失败时就是原因）；它落盘并经 `list` 暴露，
    /// 否则 spec §4.6 要求的「原因取 `error`」在对账通路上就悄悄丢了
    /// （`running + idle → needs_you` 这一步也用它说明「为什么没人合」）。
    pub fn mark_terminal(
        &self,
        card_id: &str,
        outcome: &str,
        detail: Option<&str>,
    ) -> Result<(), String> {
        let next = match outcome {
            "awaiting_merge" => CardState::AwaitingMerge,
            "needs_you" => CardState::NeedsYou,
            "failed" => CardState::Failed,
            other => return Err(format!("unknown outcome: {other}")),
        };
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            board
                .transition(&id, next)
                .map_err(|error| error.to_string())?;
            // 判词落盘（spec §4.6）：人问「这张卡为什么停在这」只有这里答得出。
            board
                .set_detail(&id, detail.map(str::to_string))
                .map_err(|error| error.to_string())
        })?;
        // 名额不在这里放：会话可能还活着（模型只是提前声明了状态）。租约由
        // `reconcile_leases` 按观测统一收放。
        Ok(())
    }

    /// 启动没成：把卡片标为 `Failed` 并释放槽位。`detail` 是失败原因，同样落盘可读。
    ///
    /// **保留（不退役）**：它只经 `board.release` 这一个 IPC 方法到达
    /// （`dispatch.rs`），而宿主的驱动器已不再调任何 `board.*` 方法——但这不构成
    /// 退役理由。spec §6 明确把 `next_launch` / `mark_running` / `mark_terminal` /
    /// `release` **保留为插件内部函数**，由 `driver/next` 的决策逻辑调用；`board.release`
    /// 是插件查询面上仍在的方法（与 `board.mark_terminal` 同一组），CLI/桌面/后续
    /// 调试都可经它把一次启动失败落成「`failed` + 可读原因」。它也不是
    /// `mark_terminal(.., "failed", ..)` 的同义词：`release` 是**专用**契约
    /// （`Detail` 必填、语义就是「启动没成」），而 `mark_terminal` 收三种结果。
    /// 退役它会连带删掉一个 spec 保留的 IPC 面，收益只是少一个函数——不值得。
    pub fn release(&self, card_id: &str, detail: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            board
                .transition(&id, CardState::Failed)
                .map_err(|error| error.to_string())?;
            board
                .set_detail(&id, Some(detail.to_string()))
                .map_err(|error| error.to_string())
        })?;
        // 名额不在这里放：`release` 就是启动没成，本来没有会话，但只要卡片还可能
        // 带着 thread id（调用方拿它当通用失败口用），当场归还就会凭空多出一个
        // 并发位。租约统一由 `reconcile_leases` 按观测收放，只有一个释放者。
        Ok(())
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

    /// 申请一次合并名额。
    ///
    /// 名额由 `<state_dir>/merge.lock`（`flock`）承载，**持有者记录**另落一个小
    /// 文件说明「谁在合」。合并跨会话、持续数分钟，所以锁的 fd 必须存进 `Inner`
    /// 一直活着，直到 `merge_finish` 放掉——随函数返回就等于没锁。
    ///
    /// 上一位持有者崩在两次写之间时，`flock` 已经由内核释放，而 holder 记录里的
    /// pid 也查无此人：视为残留，直接接管。
    ///
    /// 不做 git 校验：分支存不存在、能不能合，是模型的判断，不是插件的。
    /// 把卡放进本项目的合并队列。**只改状态，不拿 `merge.lock`**——抢锁是 daemon
    /// 在开跑那一拍的事（`promote_merge_queue`）。申请与执行分开，「排队」才有
    /// 地方存在：名额忙时卡就一直在队列里，且能被人看见排在第几。
    pub fn merge_request(&self, card_id: &str) -> Result<MergeRequest, String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id).cloned() else {
                return Ok(MergeRequest::Denied(format!("unknown card: {card_id}")));
            };
            // 已在队列里：幂等，报告当前名次。绝不能重写时间戳——那等于让重复
            // 申请把自己排到队尾。名次判据与 `promote_merge_queue` / `list` 共用
            // `cmp_merge_queue_order`：时间戳相同（或同为 `None` 的旧数据）时按
            // `order` 再按 `id` 兜底，否则「回报的名次」会和「真被推进的那张」分家。
            if card.state == CardState::MergeQueued {
                return Ok(MergeRequest::Queued {
                    position: merge_queue_ahead(board, &card),
                });
            }
            // 授权的唯一入口：用户发话 → 模型跑这个动词。所以卡必须已经
            // 「活儿干完了」(`awaiting_merge`)。别的状态说明调用方走错了路，
            // 报清当前状态让它自己纠正——尤其是排队中的实现卡，它必须先在
            // 会话里干活。
            if card.state != CardState::AwaitingMerge {
                return Ok(MergeRequest::Denied(format!(
                    "card {card_id} is {:?}, not awaiting_merge",
                    card.state
                )));
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.mark_merge_queued(chrono::Local::now());
            }
            // 名次落在**写入之后**再数：入队时刻就是名次的第一个排序键，写之前
            // 只能猜。判据与幂等分支、`promote_merge_queue`、`list` 共用同一份。
            let queued = board
                .get(&id)
                .cloned()
                .ok_or_else(|| format!("card {card_id} vanished right after being queued"))?;
            Ok(MergeRequest::Queued {
                position: merge_queue_ahead(board, &queued),
            })
        })
    }

    /// 退队。**只在 `MergeQueued` 上生效**——这个前置条件是它与 `set_state` 的
    /// 全部区别。队列由 daemon 每拍自动推进，若退队走无条件写，就会在「用户反悔」
    /// 与「daemon 跑了下一拍」之间留下竞态：卡可能已被推进到 `Running`，那时再改
    /// 回去会与一个正在跑的合并回合打架。两边对同一张卡的判定互斥，就没有这个窗口。
    pub fn merge_cancel(&self, card_id: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id).cloned() else {
                return Err(format!("unknown card: {card_id}"));
            };
            if card.state != CardState::MergeQueued {
                return Err(format!(
                    "card {card_id} is {:?}, not merge_queued; there is nothing to cancel",
                    card.state
                ));
            }
            board
                .transition(&id, CardState::AwaitingMerge)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.clear_merge_queued();
            }
            Ok(())
        })
    }

    /// 卡片是否已经**明确收尾**，这是自动放门的前提之一。
    ///
    /// 只认模型/用户明确写下的收尾状态。`Running` 与所有排队态（`PreQueued` /
    /// `Queued` / `MergeQueued`）都不算：它们要么说明活儿还没干完，要么说明还有
    /// 一次合并排在前面。旧判据是「只要不再是 `Running`」，于是模型早写一个
    /// `done`、或卡片退回合队列，都能把还在写目标树的合并放走（spec §3.2）。
    fn is_merge_settled_state(state: CardState) -> bool {
        matches!(
            state,
            CardState::Done
                | CardState::Failed
                | CardState::Cancelled
                | CardState::NeedsYou
                | CardState::AwaitingMerge
        )
    }

    /// 在线恢复一条 `Uncertain` 的合并记录（spec §3.3 A）。
    ///
    /// 与离线 [`crate::merge_attempt::recover_offline`] 的区别只在**谁来执行**：
    /// 这里由运行中的 daemon 在自己的 `plugin.lock` 下完成，因此不必先停进程——
    /// 而桌面端的监督器会在几百毫秒内把停掉的 daemon 拉起来，离线路径在那种
    /// 环境下几乎必然撞上「插件还在运行」。
    ///
    /// 四条拒绝理由都不能省：
    /// 1. 目标状态只能是 `done` / `needs_you`（其余状态等于让界面替模型编结论）；
    /// 2. 主仓库不能有进行中的 git 事务（那说明目标树可能正被写坏）；
    /// 3. 记录必须存在、且已经是 `Uncertain`（不许打断 `Pending` / `Accepted`）；
    /// 4. `card_id` 与 `action_id` 必须双双对上（否则清的是别人的账）。
    ///
    /// 卡片仍 `Running` 时必须由调用方明确二选一：恢复一张还在跑的卡，等于替模型
    /// 决定这次合并的结局。
    pub fn merge_recover(
        &self,
        card_id: &str,
        action_id: &str,
        target_state: Option<CardState>,
    ) -> Result<MergeRecoverOutcome, String> {
        if let Some(state) = target_state
            && !matches!(state, CardState::Done | CardState::NeedsYou)
        {
            return Err(format!(
                "merge_recover only allows target_state `done` or `needs_you`, got {state:?}"
            ));
        }
        match crate::merge::check_target_git_clean(&self.project_root)? {
            crate::merge::TargetGitState::Clean => {}
            crate::merge::TargetGitState::InProgress(markers) => {
                return Err(format!(
                    "main repository still has in-progress git state ({}); finish or abort \
                     that git operation first",
                    markers.join(", ")
                ));
            }
        }
        let id = CardId::new(card_id);
        let final_state = persist::with_board(&self.state_dir, |board| {
            let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
                return Err("there is no merge attempt record to recover".to_string());
            };
            if current.phase != crate::merge_attempt::MergePhase::Uncertain {
                return Err(format!(
                    "merge attempt {} is {:?}, not uncertain; refusing to interrupt a merge \
                     that may still be running",
                    current.action_id, current.phase
                ));
            }
            if current.card_id != card_id {
                return Err(format!(
                    "the merge attempt on record belongs to {}, not {card_id}",
                    current.card_id
                ));
            }
            if current.action_id != action_id {
                return Err(format!(
                    "the merge attempt on record is {}, not {action_id}; pass the exact action \
                     id (see `yi-agent kanban list`)",
                    current.action_id
                ));
            }
            let next_state = match board.get(&id).map(|card| card.state) {
                Some(CardState::Running) => {
                    let target = target_state.ok_or_else(|| {
                        format!(
                            "{card_id} is still running; choose `done` or `needs_you` to recover"
                        )
                    })?;
                    board
                        .transition(&id, target)
                        .map_err(|error| error.to_string())?;
                    if target.is_terminal() {
                        board
                            .set_detail(&id, None)
                            .map_err(|error| error.to_string())?;
                    }
                    Some(target)
                }
                Some(existing) => {
                    // 已收尾的卡：可以与终态冲突的选择必须拒绝（终态不可复活那条
                    // 规则的 CLI 说法），一致的重复选择则无所谓。
                    if let Some(target) = target_state
                        && existing.is_terminal()
                        && existing != target
                    {
                        return Err(format!(
                            "card {card_id} is already terminal ({existing:?}) and cannot change \
                             to {target:?}"
                        ));
                    }
                    Some(existing)
                }
                // 卡已被归档/清掉：人已经核对过，允许清记录（与离线恢复同一条底线）。
                None => None,
            };
            if !crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id)? {
                return Err(format!(
                    "merge attempt {action_id} for {card_id} changed before it could be cleared"
                ));
            }
            Ok(next_state)
        })?;
        // 短锁只摘内存态：`MergeLock` / `Lease` 是 OS 锁句柄，drop 即 `flock`
        // 释放，必须留到锁外。
        let (gate, lease) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            (inner.merge_gate.take(), inner.leases.remove(&id))
        };
        crate::merge_lock::clear_holder(&self.state_dir);
        drop(gate);
        drop(lease);
        Ok(MergeRecoverOutcome {
            card_id: card_id.to_string(),
            action_id: action_id.to_string(),
            card_state: final_state,
        })
    }

    /// 释放合并名额。**不碰 git、不改卡片状态**。
    ///
    /// 合并成没成由模型自己看 git 判断并 `state <card> done`；这里只回答「名额
    /// 还在不在我手上」。`Cleared` 表示本进程根本没持有名额（别人的合并、或
    /// 已经释放过一次），不是错误。
    pub fn merge_finish(&self, card_id: &str) -> Result<MergeFinish, String> {
        // 安全记录还在:这一轮有没有结束不是调用方说了算。daemon 会在
        // 「匹配结果之后的一拍、匹配会话明确 idle」时自己放门。
        //
        // 读盘在锁外：安全记录不属于 `Inner`，也不该让整拍陪着等一次文件 I/O。
        let attempt = crate::merge_attempt::read(&self.state_dir)?;
        if attempt.is_some() {
            // 在飞（无论是不是这张卡的账）：零副作用，不碰 holder、不碰 gate。
            return Ok(MergeFinish::Waiting);
        }
        // 短锁：只把 gate 交出来，随即放锁。
        let gate = {
            let mut inner = self.lock();
            inner.merge_gate.take()
        };
        let Some(gate) = gate else {
            // 本进程没有名额。但记录的持有者可能已经死了（崩溃、或被换掉了）：
            // 那是条无从释放的残留，留着只会让 `list` 永远显示 `[merging]`、
            // 让用户以为还有人在合。`flock` 本身由内核释放，清记录是安全的。
            if crate::merge_lock::read_holder(&self.state_dir).is_some_and(|holder| {
                holder.card_id == card_id && !crate::merge_lock::holder_alive(&holder)
            }) {
                crate::merge_lock::clear_holder(&self.state_dir);
            }
            return Ok(MergeFinish::Cleared);
        };
        // 只清自己那份记录：holder 若已指向别人，别把别人的账抹了。
        if crate::merge_lock::read_holder(&self.state_dir)
            .is_some_and(|holder| holder.card_id == card_id)
        {
            crate::merge_lock::clear_holder(&self.state_dir);
        }
        // 锁外放 OS 锁：`drop` 会走 `flock` 释放，不能让 `inner` 等它。
        drop(gate);
        Ok(MergeFinish::Released)
    }

    /// 合并回合结束后放掉本进程持有的名额。
    ///
    /// **必须由 daemon 自己做。** 名额是 `flock` 的 fd，只能被持有它的进程释放；
    /// 合并回合一跑完，会话里那句 `merge-finish` 落在**另一个进程**里，只会拿到
    /// `cleared`，锁还在 daemon 手里。若这里不回收，本项目此后再也合并不了，
    /// 而界面上只会看到一张「没在合并」的卡和一个永远被占的名额。
    ///
    /// 判定只看卡片自己写下的状态：模型把合并收尾成 `done` / `failed` /
    /// `needs_you`（或退回 `awaiting_merge`）就说明这一轮结束了。
    fn release_gate_when_the_merge_is_over(&self, threads: &[ThreadFacts], tick_seq: u64) {
        // 先看盘上的安全记录:它才是"这一轮到底结束没有"的真相。旧版只凭
        // "卡不再是 Running"就放门,模型早写一个 `done` 就能把还在写目标树的
        // 合并回合放走（spec §8.2）。
        let record = match crate::merge_attempt::read(&self.state_dir) {
            Ok(Some(record)) => record,
            Ok(None) => {
                // 没有安全记录:那是旧版抛下的 holder。只做"死了就清"的回收,
                // 不凭它推断任何合并已经结束。
                return;
            }
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        let card_id = CardId::new(record.card_id.clone());
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        // 卡不存在:无从证明 git 子进程已经停。保留记录,等人工核对。
        let Some(card) = board.get(&card_id) else {
            return;
        };
        // "卡确实收尾了"= 存在、绑定的 thread/workdir 都没被换过、且已进入一个
        // **明确的收尾状态**。绑定变了说明这张卡已经在过另一种生活,本次记录不再
        // 是它的；排队态（含 `MergeQueued`）不是收尾,`Running` 更不是。
        let binding_holds = card.thread_id.as_deref() == record.thread_id.as_deref()
            && card.workdir.as_ref() == Some(&record.expected_workdir);
        let finished = binding_holds && Self::is_merge_settled_state(card.state);
        // 只认**这个** thread 的观测:别的会话 idle 不能证明它在写的那棵树停了。
        let fact = record
            .thread_id
            .as_deref()
            .and_then(|thread_id| thread_fact(threads, thread_id));
        // 本进程还有合并动作在飞（实现卡续跑、或独立合并卡的首次 Launch）:
        // 结果都没回来,谈不上结束。
        let pending = self.lock().pending_actions.values().any(|pending| {
            matches!(
                pending.kind,
                PendingKind::ResumeForMerge | PendingKind::LaunchForMerge
            )
        });
        let accepted_on_tick = self.lock().merge_accepted_on_tick;
        if can_release_merge(
            &record.phase,
            pending,
            accepted_on_tick,
            tick_seq,
            finished,
            fact,
        ) {
            self.release_settled_merge_gate(&record);
            return;
        }
        // 重启后原会话已经卸载:它在宿主账上再也不会变成 idle，等下去只会永远卡住。
        // 这一轮到底结束了没有，只能由**主仓库的 git 状态**回答——卡片收尾 + 没有
        // 进行中的 git 事务，就是同一件事的客观证据（spec §3.2 A）。
        //
        // 注意这里**不**把 `fact == None`（还没收到该会话的观测）当成卸载：
        // 「没观测到」不等于「确认没了」，那会把一个可能还在写的合并放走。
        if record.phase == crate::merge_attempt::MergePhase::Accepted
            && !pending
            && accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)
            && finished
            && fact.is_some_and(|fact| !fact.alive)
        {
            match crate::merge::check_target_git_clean(&self.project_root) {
                Ok(crate::merge::TargetGitState::Clean) => {
                    self.release_settled_merge_gate(&record);
                }
                Ok(crate::merge::TargetGitState::InProgress(markers)) => {
                    self.mark_merge_uncertain(
                        &record,
                        &format!(
                            "merge session unloaded while main repo still has in-progress git \
                             state: {}",
                            markers.join(", ")
                        ),
                    )
                    .ok();
                }
                Err(error) => {
                    self.mark_merge_uncertain(
                        &record,
                        &format!("merge session unloaded and git state check failed: {error}"),
                    )
                    .ok();
                }
            }
        }
        // 该收尾了却没有足够证据（卡片还 `Running`、绑定变了、或还没收到观测）:
        // 不能放门，也不必急着降级——真正的降级由上面那条「会话已卸载」分支做。
    }

    /// 「这一轮结束了」的唯一放门序列：CAS 删记录 → 清内存 gate/序号/租约 →
    /// CAS 清 holder → 清卡片判词。
    ///
    /// 抽出来是因为有两条入口（`alive && idle` 与「会话卸载 + 仓库干净」）必须
    /// **逐字一致**：任何一处少清一样，下一次合并就会带着别人的残留往下走。
    /// 先清记录是关键顺序——清不掉说明记录已经换了归属，绝不能继续清后面的东西。
    fn release_settled_merge_gate(&self, record: &crate::merge_attempt::MergeAttemptRecord) {
        match crate::merge_attempt::clear_if_matches(
            &self.state_dir,
            &record.card_id,
            &record.action_id,
        ) {
            Ok(true) => {
                // 短锁只做内存态摘除：`MergeLock` 与 `Lease` 都是 OS 锁句柄，
                // drop 即 `flock` 释放，必须在锁外做。
                let (gate, lease) = {
                    let mut inner = self.lock();
                    let gate = inner.merge_gate.take();
                    inner.merge_accepted_on_tick = None;
                    let lease = inner.leases.remove(&CardId::new(record.card_id.clone()));
                    (gate, lease)
                };
                // 仍持有 gate 时清 holder：先放 OS 锁再清记录，中间那一瞬别的
                // 进程可能已经抢到锁，我们就会把它的记录误删。
                crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &record.card_id,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                if let Err(error) = persist::with_board(&self.state_dir, |board| {
                    board
                        .set_detail(&CardId::new(record.card_id.clone()), None)
                        .map_err(|error| error.to_string())
                }) {
                    eprintln!("yi-agent kanban: {error}");
                }
            }
            Ok(false) => {}
            Err(error) => eprintln!("yi-agent kanban: {error}"),
        }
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
                .map_err(|error| error.to_string())
        })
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
        // 一次读出，别在逐卡闭包里反复开文件。
        let holder = crate::merge_lock::read_holder(&self.state_dir);
        // 安全记录是**顶层**字段:它必须看得见,哪怕卡已经被归档/清掉。
        // 卡片的 detail 承载不了这件事,因为那时已经没有那张卡了。
        // 解析出的记录要留一份用于逐卡判定 `merging`：`Uncertain` 那条记录虽然
        // 还占着安全门，却**不是**一轮正在跑的合并，界面上不该挂「合并中」。
        // 坏读保留错误文本：它是「记录损坏，请人工检查」的唯一来源。
        let read_attempt = crate::merge_attempt::read(&self.state_dir);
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
                            crate::merge_attempt::MergePhase::Pending
                                | crate::merge_attempt::MergePhase::Accepted
                        ) && record.card_id == card.id.0
                    }
                    None => holder
                        .as_ref()
                        .is_some_and(|holder| holder.card_id == card.id.0),
                },
                "stale": crate::observation::stale(card, &observations).is_some(),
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

    /// 启动时遇到 `Pending` 残留：要么自动收敛，要么降级为带原因的 `Uncertain`。
    ///
    /// 自动收敛的判据是三条同时成立，缺一条都必须阻塞：
    /// 1. `board.json` 严格可读（读不懂就不能假定卡片状态）；
    /// 2. 卡片存在且已进入明确收尾状态（`Running` / 排队态都不算）；
    /// 3. 主仓库没有任何进行中的 git 事务（探测失败也算不安全）。
    ///
    /// 为什么先清记录再清 holder：记录是「安全门」本身，holder 只是显示与旧版
    /// 恢复凭据。记录清不掉（CAS 对不上）说明它已经换了归属，此时更不能动 holder。
    fn settle_pending_attempt_on_startup(
        &self,
        record: &crate::merge_attempt::MergeAttemptRecord,
    ) -> Result<Option<String>, String> {
        let pending_label = format!(
            "a merge attempt for {} was still pending when the plugin restarted \
             (action {})",
            record.card_id, record.action_id
        );
        // 1) 卡片状态。读不懂看板就不能假定「它已经收尾」。
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                return self.demote_pending_attempt(
                    record,
                    &format!("{pending_label}; the board could not be read: {error}"),
                );
            }
        };
        // 2) 只有明确收尾的卡才算「那一轮结束了」。
        let Some(card) = board.get(&CardId::new(record.card_id.clone())) else {
            return self.demote_pending_attempt(
                record,
                &format!("{pending_label}; its card is no longer on the board"),
            );
        };
        if !Self::is_merge_settled_state(card.state) {
            return self.demote_pending_attempt(
                record,
                &format!("{pending_label}; its card is still {:?}", card.state),
            );
        }
        // 3) 主仓库必须干净。
        match crate::merge::check_target_git_clean(&self.project_root) {
            Ok(crate::merge::TargetGitState::Clean) => {
                crate::merge_attempt::clear_if_matches(
                    &self.state_dir,
                    &record.card_id,
                    &record.action_id,
                )?;
                crate::merge_lock::clear_holder(&self.state_dir);
                eprintln!(
                    "yi-agent kanban: settled a leftover pending merge attempt for {} \
                     (action {}): the card is {:?} and the main repo is clean",
                    record.card_id, record.action_id, card.state
                );
                Ok(None)
            }
            Ok(crate::merge::TargetGitState::InProgress(markers)) => self.demote_pending_attempt(
                record,
                &format!(
                    "{pending_label}; the main repo still has in-progress git state: {}",
                    markers.join(", ")
                ),
            ),
            Err(error) => self.demote_pending_attempt(
                record,
                &format!("{pending_label}; the git state check failed: {error}"),
            ),
        }
    }

    /// 把一条 `Pending` 残留降级为带原因的 `Uncertain`，并返回**同一句**原因。
    ///
    /// 落盘与返回值逐字相同是刻意的：操作者看到的那句话就是记录里的那句话，
    /// 排障时不必在两个措辞之间对照。
    fn demote_pending_attempt(
        &self,
        record: &crate::merge_attempt::MergeAttemptRecord,
        reason: &str,
    ) -> Result<Option<String>, String> {
        let reason = format!("{reason}; merges are blocked until it is confirmed by hand");
        self.mark_merge_uncertain(record, &reason)?;
        Ok(Some(reason))
    }

    /// daemon 启动时的合并安全检查与**接管**（spec §8.3 / 本需求 §3.1）。
    ///
    /// **只能由 daemon 在取得 `plugin.lock` 之后、开始回答查询之前调用。**
    /// 不能放进 `BoardService::new`：CLI 也会构造 service，那样一次 `list` 就会
    /// 把一个活跃 attempt 标成 uncertain、误伤正在合并的项目。
    ///
    /// 三种结局：
    ///
    /// - 没有残留 → `Ok(None)`；
    /// - 无法自动结算（`Pending` 已降级 / `Uncertain` / 孤儿 holder）→
    ///   `Ok(Some(reason))`，本项目所有合并继续阻塞，等人工核对；
    /// - 上一进程已经受理（`Accepted`）→ **接管**：非阻塞地重新取得
    ///   `merge.lock`（holder 刷新为本进程 pid），并把 `merge_accepted_on_tick`
    ///   记为 `Some(0)`。
    ///
    /// 为什么 `Some(0)` 是安全的：`driver_tick_seq` 在新进程里从 `0` 开始，第一次
    /// `driver_step` 推进到 `1`，于是 `can_release_merge` 的 `tick_seq > accepted`
    /// 依然成立——受理发生在上一进程，任何新进程收到的宿主观测都严格晚于它。
    /// 这样重启路径复用同一个纯判据，不必为它单开一条分支。
    ///
    /// 接管失败（锁被别的活进程持有 / 锁 I/O 出错）时降级为 `Uncertain`：不能
    /// 假装拿到了名额，而那条记录的归属又确实不明。
    pub fn recover_merge_attempt_on_startup(&self) -> Result<Option<String>, String> {
        match crate::merge_attempt::inspect_on_startup(&self.state_dir)? {
            crate::merge_attempt::StartupCheck::Clear => Ok(None),
            crate::merge_attempt::StartupCheck::Blocked(reason) => Ok(Some(reason)),
            // 派发写到一半就重启：动作可能已交出、也可能没有。能不能自动收敛，
            // 取决于「卡片是否已明确收尾」与「主仓库是否干净」——这两份上下文只有
            // 本层有，所以 `inspect_on_startup` 原样把记录交上来（spec §3.2 B）。
            crate::merge_attempt::StartupCheck::Pending(record) => {
                self.settle_pending_attempt_on_startup(&record)
            }
            crate::merge_attempt::StartupCheck::Adopted(record) => {
                match crate::merge_lock::acquire_with_holder(&self.state_dir, &record.card_id) {
                    Ok(crate::merge_lock::MergeAttempt::Granted(lock))
                    | Ok(crate::merge_lock::MergeAttempt::Reclaimed(lock)) => {
                        // 被替换的 gate 留到锁外 drop：它的 drop 会走 `flock`
                        // 释放，持 `Inner` 做这件事是违约。
                        let replaced = {
                            let mut inner = self.lock();
                            let replaced = inner.merge_gate.replace(lock);
                            // 见函数注释：新进程的第一拍是 1，严格晚于它。
                            inner.merge_accepted_on_tick = Some(0);
                            replaced
                        };
                        drop(replaced);
                        Ok(Some(format!(
                            "adopted in-flight accepted merge attempt for {} (action {}); \
                             waiting for the session to finish and become idle",
                            record.card_id, record.action_id
                        )))
                    }
                    Ok(crate::merge_lock::MergeAttempt::Busy { card_id, pid }) => {
                        let reason = format!(
                            "a merge attempt for {} was accepted before restart (action {}), \
                             but the merge gate is held by pid {pid} ({card_id}); marked uncertain",
                            record.card_id, record.action_id
                        );
                        self.mark_merge_uncertain(&record, &reason)?;
                        Ok(Some(reason))
                    }
                    Err(error) => {
                        let reason = format!(
                            "could not adopt merge gate for {} (action {}): {error}; \
                             marked uncertain",
                            record.card_id, record.action_id
                        );
                        self.mark_merge_uncertain(&record, &reason)?;
                        Ok(Some(reason))
                    }
                }
            }
        }
    }

    /// 看板上未被占用的合并卡 id（供 dispatch / CLI 共用）。
    pub fn next_free_merge_id(&self, source: &str, base: &str) -> String {
        persist::read_board(&self.state_dir)
            .next_free_merge_id(source, base)
            .0
    }

    /// 未被占用的预排队卡 id（供 dispatch / CLI 共用）。
    ///
    /// 走 core 的合体分配器：它既看看板、也看 `inbox/` 里尚未消费的投递
    /// （见 `inbox::next_free_prequeued_id` 的注释）。
    pub fn next_free_prequeued_id(&self, title: &str, now: DateTime<Local>) -> String {
        yi_agent_kanban_core::inbox::next_free_prequeued_id(
            &persist::read_board(&self.state_dir),
            &self.state_dir,
            title,
            now,
        )
        .0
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

/// 宿主报的这条会话闲不闲；`None` = 宿主账上没有这台会话，判不了。
/// 会话标题：由 spec 文件名派生，如 `a.spec.md` → `看板 · a.spec`。
fn title_for(board: &Board, id: &CardId) -> String {
    let spec = board
        .get(id)
        .map(|card| card.spec_path.clone())
        .unwrap_or_default();
    let stem = spec
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| id.0.clone());
    format!("看板 · {stem}")
}

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod tests;
