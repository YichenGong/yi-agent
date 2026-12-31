use std::collections::HashSet;
use std::path::PathBuf;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::card::{Card, CardId, CardKind, CardState};

/// 状态迁移被拒绝的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionError {
    UnknownCard(CardId),
    Illegal { from: CardState, to: CardState },
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransitionError::UnknownCard(id) => write!(f, "unknown card: {id}"),
            TransitionError::Illegal { from, to } => {
                write!(f, "illegal transition: {from:?} -> {to:?}")
            }
        }
    }
}

impl std::error::Error for TransitionError {}

/// 卡片队列。槽位只由 `CardState::Running` 占用。
///
/// `Serialize`/`Deserialize` 让插件进程能把队列原子落盘到 `<state-dir>/board.json`，
/// 控制面（TUI / desktop）再读同一个文件渲染看板——文件即契约，无需新增 IPC。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Board {
    cards: Vec<Card>,
    next_order: i64,
}

impl Board {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(
        &mut self,
        id: CardId,
        spec_path: PathBuf,
        plan_path: PathBuf,
        now: DateTime<Local>,
    ) -> &Card {
        let order = self.next_order;
        self.next_order += 1;
        let index = self.cards.len();
        self.cards.push(Card {
            id,
            spec_path,
            plan_path,
            state: CardState::Queued,
            enqueued_at: now,
            order,
            workdir: None,
            task_id: None,
            thread_id: None,
            origin_thread_id: None,
            kind: CardKind::Implementation,
            source_ref: None,
            base_ref: None,
            origin_card: None,
            archived: false,
            terminal_at: None,
            detail: None,
            title: None,
            merge_queued_at: None,
            merge_priority: None,
            depends_on: Vec::new(),
            auto_merge_opt_out: false,
        });
        &self.cards[index]
    }

    /// 排入一张合并卡。载荷是 `source`/`base` 两个分支名；`origin` 仅自动派生时非空。
    ///
    /// **直接进 `MergeQueued`**，不进 `Queued`。独立合并卡没有「先干活」的阶段：
    /// 投递它的人已经确认要合了，所以它一出生就排在合并队列里，由 daemon 的队列
    /// 推进开跑。留在 `Queued` 反而会走 `next_launch` 那条实现卡通路——那轮会话
    /// 手里没有名额，唯一能拿名额的 `merge-request` 又只收 `awaiting_merge`，
    /// 于是一张永远合不进来的卡。
    pub fn enqueue_merge(
        &mut self,
        id: CardId,
        source: String,
        base: String,
        origin: Option<CardId>,
        now: DateTime<Local>,
    ) -> &Card {
        let order = self.next_order;
        self.next_order += 1;
        let index = self.cards.len();
        self.cards.push(Card {
            id,
            spec_path: PathBuf::new(),
            plan_path: PathBuf::new(),
            state: CardState::MergeQueued,
            enqueued_at: now,
            order,
            workdir: None,
            task_id: None,
            thread_id: None,
            origin_thread_id: None,
            kind: CardKind::Merge,
            source_ref: Some(source),
            base_ref: Some(base),
            origin_card: origin,
            archived: false,
            terminal_at: None,
            detail: None,
            title: None,
            merge_queued_at: Some(now),
            merge_priority: None,
            depends_on: Vec::new(),
            auto_merge_opt_out: false,
        });
        &self.cards[index]
    }

    /// 排入一张预排队卡：无 spec/plan，只有一个标题；id 由调用方定死。
    /// `origin_thread_id` 是提出它的讨论会话（拿不到时为 `None`）。
    pub fn enqueue_prequeued(
        &mut self,
        id: CardId,
        title: String,
        origin_thread_id: Option<String>,
        now: DateTime<Local>,
    ) -> &Card {
        let order = self.next_order;
        self.next_order += 1;
        let index = self.cards.len();
        self.cards.push(Card {
            id,
            spec_path: PathBuf::new(),
            plan_path: PathBuf::new(),
            state: CardState::PreQueued,
            enqueued_at: now,
            order,
            workdir: None,
            task_id: None,
            thread_id: None,
            origin_thread_id,
            kind: CardKind::Implementation,
            source_ref: None,
            base_ref: None,
            origin_card: None,
            archived: false,
            terminal_at: None,
            detail: None,
            title: Some(title),
            merge_queued_at: None,
            merge_priority: None,
            depends_on: Vec::new(),
            auto_merge_opt_out: false,
        });
        &self.cards[index]
    }

    /// 未占用的预排队卡 id。
    ///
    /// `slug(title)` 只保留 ASCII 字母数字，中文标题会 slug 成空串——此时用
    /// `prequeued-<YYYYMMDDHHMMSS>` 回退。**绝不**把所有非 ASCII 标题塌成同一个
    /// `prequeued`：那会让每张中文卡的 id 撞成一个（`slugify` 再把它压成 `card`），
    /// worktree 分支名与追踪线一起废掉。
    pub fn next_free_prequeued_id(&self, title: &str, now: DateTime<Local>) -> CardId {
        let base = prequeued_id_base(title, now);
        if !self.contains(&base) {
            return CardId::new(base);
        }
        for n in 2u32.. {
            let candidate = format!("{base}-{n}");
            if !self.contains(&candidate) {
                return CardId::new(candidate);
            }
        }
        unreachable!("u32 suffix space exhausted")
    }

    /// 提升一张预排队卡：补 spec/plan、可换标题、翻 `Queued`、**重排到队尾**。
    /// id 不变——这是「追踪不断线」的核心保障。
    pub fn promote_prequeued(
        &mut self,
        id: &CardId,
        spec: PathBuf,
        plan: PathBuf,
        title: Option<String>,
    ) -> Result<(), TransitionError> {
        let order = self.next_order;
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        // 守卫必须严格盯「当前就是 PreQueued」，不能只问转移合法性：
        // 任何非终态都能转到 `Queued`（那是卡回队列的正常通路），拿它当守卫会让
        // 一次 id 搞错的 promote 直接覆写一张真卡的 spec/plan 并把它甩到队尾——
        // 静默数据丢失。`Queued` 输入仍然报
        // `Illegal { from: Queued, to: Queued }`（与非 PreQueued 输入一致）。
        if card.state != CardState::PreQueued {
            return Err(TransitionError::Illegal {
                from: card.state,
                to: CardState::Queued,
            });
        }
        card.spec_path = spec;
        card.plan_path = plan;
        if let Some(title) = title {
            card.title = Some(title);
        }
        card.order = order;
        card.state = CardState::Queued;
        self.next_order += 1;
        Ok(())
    }

    /// 可变借用一张卡。仅给「就地改一个字段」的场景（入队时刻、workdir），
    /// 状态迁移仍然必须走 `transition`，否则 `cards` 的不变式就没人看着了。
    pub fn get_mut(&mut self, id: &CardId) -> Option<&mut Card> {
        self.cards.iter_mut().find(|card| &card.id == id)
    }

    pub fn get(&self, id: &CardId) -> Option<&Card> {
        self.cards.iter().find(|card| &card.id == id)
    }

    /// 只读遍历全部卡片。CLI 的 `list` 需要报告非排队中的卡片（running /
    /// done / failed / …），而逐个 `get` 需要先知道 id，做不到。
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// 记下某张卡片会话要跑在哪个 worktree。插件在启动前调用。
    pub fn set_workdir(&mut self, id: &CardId, workdir: PathBuf) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        card.workdir = Some(workdir);
        Ok(())
    }

    /// 记下某张卡片启动后 daemon 给它的根任务 id，供之后查询是否跑完。
    pub fn set_task_id(&mut self, id: &CardId, task_id: String) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        card.task_id = Some(task_id);
        Ok(())
    }

    /// 记下某张卡片会话在 app-server 里的 thread id。
    pub fn set_thread_id(&mut self, id: &CardId, thread_id: String) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|c| &c.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        card.thread_id = Some(thread_id);
        Ok(())
    }

    /// 记下这张卡**为什么**落到当前状态（启动失败的 `error` 等），供 `list` 读出。
    ///
    /// `None` 是显式的「无判词」——进入新一轮尝试或无关结局时清掉，免得旧原因
    /// 挂在一张状态已经变了的卡上误导人。
    pub fn set_detail(
        &mut self,
        id: &CardId,
        detail: Option<String>,
    ) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        card.detail = detail;
        Ok(())
    }

    /// 认领下一张排队卡：`budget` 是**调用方已算好的可用额度**。
    ///
    /// `budget` 的含义是「全机还能再起几个会话」（全局峰值 − 全机运行数），
    /// 由 `BoardService::next_launch` 从宿主上报的计数算出。这里**不得**再减一次
    /// 看板内的 `running_count()`：那批会话已经算在全机运行数里了。
    ///
    /// 只认领实现卡的会话通路：合并卡（`CardKind::Merge`）无论处于什么状态都
    /// 不经这里启动，只走合并队列（`MergeQueued` → `promote_merge_queue`），
    /// 由 `merge_gate` 与 attempt 记录护栏。
    pub fn claim_next_launch(&mut self) -> Option<CardId> {
        let next = self.next_startable()?;
        if let Some(card) = self.cards.iter_mut().find(|c| c.id == next) {
            card.state = CardState::Running;
        }
        Some(next)
    }

    /// 队首（`order` 最小）可启动的实现卡：`Queued`、前置全部满足。
    ///
    /// 合并卡（`CardKind::Merge`）**永不**出现在这里：它只能由合并队列
    /// （`MergeQueued` → `promote_merge_queue`）在 `merge_gate` 与 attempt
    /// 记录的保护下启动。旧数据或人工 `state queued` 把合并卡放进 `Queued`
    /// 时会被跳过，绝不绕过安全门走普通会话通路。
    pub fn next_startable(&self) -> Option<CardId> {
        self.cards
            .iter()
            // 队首被前置卡挡住时直接跳过它，去开排在后面且已就绪的卡：
            // 阻塞一张卡不该把整个队列钉死。
            .filter(|card| {
                card.state == CardState::Queued
                    && card.kind == CardKind::Implementation
                    && self.is_ready_to_start(card)
            })
            .min_by_key(|card| card.order)
            .map(|card| card.id.clone())
    }

    /// 看板上是否已有该 id（含终态），用于合并卡 id 去重。
    pub fn contains(&self, id: &str) -> bool {
        self.cards.iter().any(|card| card.id.0 == id)
    }

    /// 未被占用的合并卡 id：与已有卡撞名时追加 `-2`、`-3`…。
    pub fn next_free_merge_id(&self, source: &str, base: &str) -> CardId {
        let base_id = crate::card_id::merge_card_id_for(source, base);
        if !self.contains(&base_id) {
            return CardId::new(base_id);
        }
        for n in 2u32.. {
            let candidate = format!("{base_id}-{n}");
            if !self.contains(&candidate) {
                return CardId::new(candidate);
            }
        }
        unreachable!("u32 suffix space exhausted")
    }

    /// All queued cards in start order, without mutating the board.
    pub fn queued_in_order(&self) -> Vec<CardId> {
        let mut queued: Vec<&Card> = self
            .cards
            .iter()
            .filter(|card| card.state == CardState::Queued)
            .collect();
        queued.sort_by_key(|card| card.order);
        queued.into_iter().map(|card| card.id.clone()).collect()
    }

    /// 在 `limit` 之内启动尽可能多的排队卡片，返回本次启动的卡片（按启动顺序）。
    /// 迁移一张卡片的状态，非法迁移一律拒绝且不改动队列。
    pub fn transition(&mut self, id: &CardId, next: CardState) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        if !card.state.can_transition_to(next) {
            return Err(TransitionError::Illegal {
                from: card.state,
                to: next,
            });
        }
        card.state = next;
        if next.is_terminal() && card.terminal_at.is_none() {
            card.terminal_at = Some(Local::now());
        }
        Ok(())
    }

    /// 手动插队：把该卡片的排序键压到当前最小值之下。
    pub fn prioritize(&mut self, id: &CardId) -> Result<(), TransitionError> {
        let min_order = self.cards.iter().map(|card| card.order).min().unwrap_or(0);
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        if card.state.is_terminal() {
            return Err(TransitionError::Illegal {
                from: card.state,
                to: card.state,
            });
        }
        card.order = min_order.saturating_sub(1);
        Ok(())
    }

    /// 归档：隐藏但不删除。拒绝仍在活跃工作的卡（隐藏在跑的卡会打乱对账）。
    pub fn archive(&mut self, id: &CardId) -> Result<(), TransitionError> {
        let card = self
            .cards
            .iter_mut()
            .find(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        if matches!(card.state, CardState::Queued | CardState::Running) {
            return Err(TransitionError::Illegal {
                from: card.state,
                to: card.state,
            });
        }
        card.archived = true;
        Ok(())
    }

    /// 清除：仅接受已归档的卡；未归档一律拒绝（不可逆，多一道闸）。
    pub fn purge(&mut self, id: &CardId) -> Result<(), TransitionError> {
        let index = self
            .cards
            .iter()
            .position(|card| &card.id == id)
            .ok_or_else(|| TransitionError::UnknownCard(id.clone()))?;
        if !self.cards[index].archived {
            return Err(TransitionError::Illegal {
                from: self.cards[index].state,
                to: self.cards[index].state,
            });
        }
        self.cards.remove(index);
        Ok(())
    }

    /// 清除所有已归档卡，返回数量。
    pub fn purge_archived(&mut self) -> usize {
        let before = self.cards.len();
        self.cards.retain(|card| !card.archived);
        before - self.cards.len()
    }

    /// 撤销一次刚发生的入队：从板上移除该卡，返回它是否确实存在。
    ///
    /// 只给 `inbox::consume` 的回滚用：第三趟写依赖失败时，这一 tick 新建的卡
    /// 必须整张撤回，否则它会以「没有依赖」的样子混进队列、被调度器直接启动。
    /// 与 `purge` 的区别是**不看 `archived`**——刚建的卡从没归档过。
    pub fn remove_card(&mut self, id: &CardId) -> bool {
        match self.cards.iter().position(|card| &card.id == id) {
            Some(index) => {
                self.cards.remove(index);
                true
            }
            None => false,
        }
    }

    /// 恢复一张卡的完整快照（`inbox::consume` 撤销提升时用）。
    ///
    /// 提升会改 `spec_path` / `plan_path` / `title` / `order` / `state` 五处，
    /// 逐个字段回写迟早漏一个；直接换回提升前的快照最稳。`next_order` **不**
    /// 回退：它只是「下一个新卡的排序键」，让出去再发一次只会让后来的卡插队。
    pub fn restore_card(&mut self, card: Card) {
        match self
            .cards
            .iter_mut()
            .find(|existing| existing.id == card.id)
        {
            Some(existing) => *existing = card,
            // 提升不会删卡，正常路径上一定找得到；找不到就补回去，绝不静默丢失。
            None => self.cards.push(card),
        }
    }

    /// 归档「已到终态且超过宽限期」的卡；返回被归档的 id。非终态永不触碰。
    pub fn archive_due(&mut self, now: DateTime<Local>, grace: chrono::Duration) -> Vec<CardId> {
        let mut swept = Vec::new();
        for card in self.cards.iter_mut() {
            if card.archived || !card.state.is_terminal() {
                continue;
            }
            let due = card
                .terminal_at
                .map(|at| now.signed_duration_since(at) > grace)
                .unwrap_or(false);
            if due {
                card.archived = true;
                swept.push(card.id.clone());
            }
        }
        swept
    }

    /// 未归档的卡（`list` 与宿主默认只看这些）。
    pub fn visible(&self) -> impl Iterator<Item = &Card> {
        self.cards.iter().filter(|card| !card.archived)
    }

    /// 按本地自然日（`YYYY-MM-DD`）统计过去 `window_days` 天内（含 `today` 与起点）
    /// 用户提交的实现卡数量，包含已归档及所有状态卡片，排除自动派生的合并卡。
    ///
    /// 返回稀疏映射（仅保留计数 > 0 的日期），键按日期升序排列。
    pub fn submission_activity(
        &self,
        today: chrono::NaiveDate,
        window_days: u32,
    ) -> std::collections::BTreeMap<String, u32> {
        let start = today - chrono::Duration::days(i64::from(window_days));
        let mut counts = std::collections::BTreeMap::new();
        for card in &self.cards {
            if card.kind != CardKind::Implementation {
                continue;
            }
            let day = card.enqueued_at.date_naive();
            if day < start || day > today {
                continue;
            }
            let key = day.format("%Y-%m-%d").to_string();
            *counts.entry(key).or_insert(0) += 1;
        }
        counts
    }
}

/// 单条前置依赖的派生状态（spec §2.3）。
///
/// 它**不落盘**：前置卡的状态随时会变，缓存的阻塞状态迟早和事实脱节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyStatus {
    /// 前置已 `Done`（开发完成且已合入），含已归档的 `Done`。
    Satisfied,
    /// 前置仍在进行中（排队、执行、待处理、待合并——含已入合并队列的 `merge_queued`）。
    Waiting,
    Failed,
    Cancelled,
    /// 前置已被 `purge` 物理删除，或异常处于 `PreQueued`。
    Missing,
}

impl DependencyStatus {
    /// 是否已满足——调度器只认这一条。
    pub fn is_satisfied(self) -> bool {
        self == DependencyStatus::Satisfied
    }

    /// 异常阻塞：需要人来决定（改依赖或处理前置），不会自己好。
    pub fn needs_attention(self) -> bool {
        matches!(
            self,
            DependencyStatus::Failed | DependencyStatus::Cancelled | DependencyStatus::Missing
        )
    }
}

/// 依赖写入被拒绝的原因。所有写入口（`set_depends_on`、投递预检）共用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyError {
    UnknownCard(CardId),
    /// 只有 `Queued` 的实现卡可声明依赖；离开队列即锁定为只读。
    NotEditable {
        id: CardId,
        state: CardState,
        kind: CardKind,
    },
    UnknownDependency(CardId),
    PreQueuedDependency(CardId),
    SelfDependency(CardId),
    /// 有向环，载荷是完整环路径（首尾同 id）。
    Cycle(Vec<CardId>),
}

impl std::fmt::Display for DependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DependencyError::UnknownCard(id) => write!(f, "unknown card: {id}"),
            DependencyError::NotEditable { id, state, kind } => write!(
                f,
                "card {id} cannot declare dependencies (state: {state:?}, kind: {kind:?})"
            ),
            DependencyError::UnknownDependency(id) => write!(f, "unknown dependency: {id}"),
            DependencyError::PreQueuedDependency(id) => {
                write!(f, "dependency {id} is pre-queued and cannot be depended on")
            }
            DependencyError::SelfDependency(id) => write!(f, "card {id} cannot depend on itself"),
            DependencyError::Cycle(path) => {
                let rendered: Vec<&str> = path.iter().map(|id| id.0.as_str()).collect();
                write!(f, "cycle detected: {}", rendered.join(" -> "))
            }
        }
    }
}

impl std::error::Error for DependencyError {}

/// 一条前置依赖的完整解析结果（`list` 快照直接给前端渲染）。
///
/// 与 `depends_on` 的区别是它**已经查过板**：标题、当前状态、是否归档都在这里，
/// 前端不必从 `cards[]` 自己拼——已归档的卡根本不在 `cards[]` 里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyItem {
    pub id: CardId,
    pub title: String,
    /// `None` = 看板上没有这张卡了（已 `purge`）。
    pub state: Option<CardState>,
    pub archived: bool,
    pub status: DependencyStatus,
}

/// 一条**未满足**的前置依赖：卡片列表用它回答「在等谁、为什么」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedByEntry {
    pub id: CardId,
    pub title: String,
    pub state: Option<CardState>,
    pub reason: DependencyStatus,
}

/// 一张正在等本卡的下游卡片。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependentEntry {
    pub id: CardId,
    pub title: String,
    pub state: CardState,
}

impl Board {
    /// 校验并写入一张卡的整表依赖，返回去重后的保存值。
    ///
    /// 整表替换而不是增删：并发编辑下「加一条」会与别人的「减一条」互相覆盖，
    /// 而整表写入天然收敛。
    pub fn set_depends_on(
        &mut self,
        id: &CardId,
        deps: Vec<CardId>,
    ) -> Result<Vec<CardId>, DependencyError> {
        let card = self
            .get(id)
            .ok_or_else(|| DependencyError::UnknownCard(id.clone()))?;
        // 卡一旦离开 `Queued` 就锁定为只读：它可能已经开跑，改依赖等于改一份
        // 已经提交的排期承诺。合并卡压根不参与依赖。
        if card.state != CardState::Queued || card.kind != CardKind::Implementation {
            return Err(DependencyError::NotEditable {
                id: id.clone(),
                state: card.state,
                kind: card.kind,
            });
        }
        let saved = self.validate_depends_on(id, &deps, &HashSet::new())?;
        // 校验通过后目标卡一定存在（上面刚 `get` 过）。
        if let Some(card) = self.get_mut(id) {
            card.depends_on = saved.clone();
        }
        Ok(saved)
    }

    /// 依赖合法性校验（纯函数式：只看不改）。`set_depends_on` 与投递预检共用。
    ///
    /// `pending_valid_ids` 是同 tick 已投递、尚未落进 `Board` 的卡：`add`/`promote`
    /// 预检时允许引用它们，否则「先投 A 再投依赖 A 的 B」会因 A 还没入队而失败。
    ///
    /// **刻意不校验目标卡自身**的状态/种类：预检时那张卡可能还不存在，这条判断
    /// 属于 `set_depends_on`。
    pub fn validate_depends_on(
        &self,
        id: &CardId,
        deps: &[CardId],
        pending_valid_ids: &HashSet<String>,
    ) -> Result<Vec<CardId>, DependencyError> {
        // 去重并保留首次出现的顺序：写入顺序就是人在界面上看到的顺序。
        let mut deduped: Vec<CardId> = Vec::with_capacity(deps.len());
        for dep in deps {
            if !deduped.contains(dep) {
                deduped.push(dep.clone());
            }
        }
        for dep in &deduped {
            if dep == id {
                return Err(DependencyError::SelfDependency(id.clone()));
            }
            // 投递凭据压过看板现状：同 tick 的 `promote A` 还没落盘时，A 在
            // `board.json` 里仍是 `PreQueued`，但它的提升投递已经就位——这一点
            // 必须判为合法，否则「先提升再依赖」这条正当路径会被误拒。
            let in_inbox = pending_valid_ids.contains(&dep.0);
            match self.get(dep) {
                Some(_) if in_inbox => {}
                Some(card) if card.state == CardState::PreQueued => {
                    return Err(DependencyError::PreQueuedDependency(dep.clone()));
                }
                Some(_) => {}
                // 已归档的 `Done` 卡仍在 `cards` 里，所以这里只漏真不存在的。
                None if in_inbox => {}
                None => return Err(DependencyError::UnknownDependency(dep.clone())),
            }
        }
        // 成环检查：从每个前置沿 `depends_on` 走，若能走回本卡就是环。
        // 走边时只认板上存在的卡——指向已删除卡的边不构成环。
        //
        // `cleared` 跨前置共享：目标是同一张卡，「这个节点到不了它」是一次性
        // 结论。菱形链上同一子图会被反复走到，不记这一笔就退化成指数级。
        let mut cleared: HashSet<CardId> = HashSet::new();
        for dep in &deduped {
            let mut path = vec![id.clone()];
            if self.reaches(dep, id, &mut path, &mut cleared) {
                path.push(id.clone());
                return Err(DependencyError::Cycle(path));
            }
        }
        Ok(deduped)
    }

    /// DFS：从 `from` 沿 `depends_on` 是否能到达 `target`；能则把路径写进 `path`。
    ///
    /// `cleared` 记已经证过「到不了 `target`」的节点，避免同一条菱形链把同一子图
    /// 反复展开。只记这类节点，因此它等价于一张可达性记忆表。
    fn reaches(
        &self,
        from: &CardId,
        target: &CardId,
        path: &mut Vec<CardId>,
        cleared: &mut HashSet<CardId>,
    ) -> bool {
        if from == target {
            return true;
        }
        let Some(card) = self.get(from) else {
            return false;
        };
        // 环里已经出现过的节点不再展开：只有「回到目标」才算命中。
        if path.contains(from) || cleared.contains(from) {
            return false;
        }
        path.push(from.clone());
        for next in &card.depends_on {
            if self.reaches(next, target, path, cleared) {
                return true;
            }
        }
        path.pop();
        cleared.insert(from.clone());
        false
    }

    /// 一张卡现在能否被调度：前置全部满足（空依赖 = 就绪）。
    pub fn is_ready_to_start(&self, card: &Card) -> bool {
        self.blocked_by(card).is_empty()
    }

    /// `depends_on` 每一项的完整解析结果（含已归档卡的标题与归档标记）。
    pub fn dependency_items(&self, card: &Card) -> Vec<DependencyItem> {
        card.depends_on
            .iter()
            .map(|dep| match self.get(dep) {
                Some(found) => DependencyItem {
                    id: dep.clone(),
                    title: Board::card_display_title(found),
                    state: Some(found.state),
                    archived: found.archived,
                    status: dependency_status_of(found.state),
                },
                // 卡不在了（`purge`）或异常留在 `PreQueued`：两种都算 Missing，
                // 下游必须亮红灯等人处理，绝不能静默当成满足。
                None => DependencyItem {
                    id: dep.clone(),
                    title: dep.0.clone(),
                    state: None,
                    archived: false,
                    status: DependencyStatus::Missing,
                },
            })
            .collect()
    }

    /// 本卡当前的阻塞明细（只含未满足项）。
    ///
    /// 只有 `Queued` 卡才有「阻塞」这回事：`Running` 已经开跑了，再报阻塞只会
    /// 让界面自相矛盾。
    pub fn blocked_by(&self, card: &Card) -> Vec<BlockedByEntry> {
        if card.state != CardState::Queued {
            return Vec::new();
        }
        self.dependency_items(card)
            .into_iter()
            .filter(|item| !item.status.is_satisfied())
            .map(|item| BlockedByEntry {
                id: item.id,
                title: item.title,
                state: item.state,
                reason: item.status,
            })
            .collect()
    }

    /// 谁在等这张卡：未归档且 `depends_on` 含 `id` 的卡，按启动顺序。
    ///
    /// 排序用 `order` 而不是写入顺序——人在看板上看到的「下一个是谁」就是这个次序。
    pub fn dependents(&self, id: &CardId) -> Vec<DependentEntry> {
        let mut dependents: Vec<&Card> = self
            .visible()
            .filter(|card| card.depends_on.contains(id))
            .collect();
        dependents.sort_by_key(|card| card.order);
        dependents
            .into_iter()
            .map(|card| DependentEntry {
                id: card.id.clone(),
                title: Board::card_display_title(card),
                state: card.state,
            })
            .collect()
    }

    /// 展示标题：卡上的 `title` → `spec_path` 文件名 → 卡片 id。
    ///
    /// 正式实现卡没有 `title`，但 `spec_path` 的文件名对人足够可读；
    /// 两者都没有（合并卡、预排队卡的异常态）才回落到 id。
    pub fn card_display_title(card: &Card) -> String {
        if let Some(title) = card
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
        {
            return title.to_string();
        }
        if let Some(name) = card
            .spec_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .filter(|name| !name.is_empty())
        {
            return name;
        }
        card.id.0.clone()
    }
}

/// 前置卡状态 → 派生依赖状态。`PreQueued` 在这里落 Missing（spec §2.3）。
fn dependency_status_of(state: CardState) -> DependencyStatus {
    match state {
        CardState::Done => DependencyStatus::Satisfied,
        CardState::Failed => DependencyStatus::Failed,
        CardState::Cancelled => DependencyStatus::Cancelled,
        // 非终态、非 PreQueued：还在路上。
        CardState::Queued
        | CardState::Running
        | CardState::NeedsYou
        | CardState::AwaitingMerge
        | CardState::MergeQueued => DependencyStatus::Waiting,
        // 预排队卡不该被依赖；真出现了就当「不满足且需要人看一眼」。
        CardState::PreQueued => DependencyStatus::Missing,
    }
}

/// 预排队卡 id 的基名：`slug(title)`；slug 为空（非 ASCII 标题）回退
/// `prequeued-<YYYYMMDDHHMMSS>`。
///
/// 基名单独抽出来，是因为「未占用」的判据不止看板一处：投递要等下一个 tick 才
/// 入队，`inbox::next_free_prequeued_id` 必须在同一套基名上再避开 inbox 里尚未
/// 消费的投递。两处各写一份推导就会漂移。
pub fn prequeued_id_base(title: &str, now: DateTime<Local>) -> String {
    let slug = crate::card_id::slug(title);
    if slug.is_empty() {
        format!("prequeued-{}", now.format("%Y%m%d%H%M%S"))
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表驱动用例：`(case 名, 驱动闭包)`，失败消息必须带上 case 名。
    type CaseFn = (&'static str, fn(&str));
    use chrono::TimeZone;

    /// 取到终态的板子（`queued -> running -> awaiting_merge -> done`）。
    fn terminal_board(ids: &[&str]) -> Board {
        let mut board = board_with(ids);
        for id in ids {
            let card = CardId::new(*id);
            board.transition(&card, CardState::Running).unwrap();
            board.transition(&card, CardState::AwaitingMerge).unwrap();
            board.transition(&card, CardState::Done).unwrap();
        }
        board
    }

    /// 测试用：直接改某卡的 `terminal_at`。
    fn set_terminal_at(board: &mut Board, id: &CardId, at: chrono::DateTime<Local>) {
        board
            .cards
            .iter_mut()
            .find(|c| &c.id == id)
            .unwrap()
            .terminal_at = Some(at);
    }

    #[test]
    fn entering_a_terminal_state_records_terminal_at() {
        let mut board = board_with(&["a"]);
        let a = CardId::new("a");
        board.transition(&a, CardState::Running).unwrap();
        assert!(
            board.get(&a).unwrap().terminal_at.is_none(),
            "running 不是终态"
        );
        board.transition(&a, CardState::Cancelled).unwrap();
        assert!(board.get(&a).unwrap().terminal_at.is_some(), "终态要记时刻");
    }

    #[test]
    fn archive_hides_without_removing_and_refuses_active_cards() {
        let mut board = board_with(&["a", "b"]);
        let a = CardId::new("a");
        let b = CardId::new("b");
        // a 在队列中(活跃) → 拒绝归档
        assert!(board.archive(&a).is_err(), "queued 卡不该被归档");
        board.transition(&b, CardState::Running).unwrap();
        assert!(board.archive(&b).is_err(), "running 卡不该被归档");
        // b 到终态后可归档，且记录仍在
        board.transition(&b, CardState::Cancelled).unwrap();
        board.archive(&b).unwrap();
        assert!(board.get(&b).unwrap().archived);
        assert_eq!(board.visible().count(), 1, "归档卡不计入可见");
    }

    #[test]
    fn purge_only_accepts_archived_cards() {
        let mut board = terminal_board(&["a"]);
        let a = CardId::new("a");
        assert!(board.purge(&a).is_err(), "未归档不得 purge");
        board.archive(&a).unwrap();
        board.purge(&a).unwrap();
        assert!(board.get(&a).is_none(), "purge 后记录消失");
    }

    #[test]
    fn purge_archived_removes_only_archived() {
        let mut board = terminal_board(&["a", "b"]);
        board.archive(&CardId::new("a")).unwrap();
        assert_eq!(board.purge_archived(), 1);
        assert!(board.get(&CardId::new("a")).is_none());
        assert!(board.get(&CardId::new("b")).is_some(), "未归档卡保留");
    }

    #[test]
    fn archive_due_only_takes_terminal_cards_past_the_grace() {
        let mut board = board_with(&["a", "b"]);
        let a = CardId::new("a");
        let b = CardId::new("b");
        board.transition(&a, CardState::Running).unwrap();
        board.transition(&a, CardState::AwaitingMerge).unwrap(); // 非终态，需人决策
        board.transition(&b, CardState::Running).unwrap();
        board.transition(&b, CardState::Cancelled).unwrap();
        set_terminal_at(&mut board, &b, Local::now() - chrono::Duration::days(2));

        let swept = board.archive_due(Local::now(), chrono::Duration::hours(24));
        assert_eq!(swept, vec![b.clone()], "只有超期终态被归档");
        assert!(board.get(&b).unwrap().archived);
        assert!(
            !board.get(&a).unwrap().archived,
            "awaiting_merge 永不自动归档"
        );
    }

    fn at(day: u32, hour: u32) -> chrono::DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 10, day, hour, 0, 0)
            .single()
            .expect("valid local time")
    }

    fn board_with(ids: &[&str]) -> Board {
        let mut board = Board::new();
        for (index, id) in ids.iter().enumerate() {
            board.enqueue(
                CardId::new(*id),
                format!("{id}.spec.md").into(),
                format!("{id}.plan.md").into(),
                at(1, index as u32),
            );
        }
        board
    }

    #[test]
    fn claim_takes_the_oldest_queued_card() {
        let mut board = board_with(&["a", "b", "c"]);
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
        assert_eq!(
            board.get(&CardId::new("a")).unwrap().state,
            CardState::Running
        );
        assert_eq!(board.claim_next_launch(), Some(CardId::new("b")));
    }

    /// 名额由 service 的租约说了算：`claim_next_launch` 只管取队首。
    #[test]
    fn claim_does_not_consult_a_slot_count() {
        let mut board = board_with(&["a", "b", "c"]);
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
        assert_eq!(board.claim_next_launch(), Some(CardId::new("b")));
        assert_eq!(board.claim_next_launch(), Some(CardId::new("c")));
        assert_eq!(board.claim_next_launch(), None);
    }

    #[test]
    fn prioritize_moves_a_card_to_the_front() {
        let mut board = board_with(&["a", "b", "c"]);
        board.prioritize(&CardId::new("c")).unwrap();
        assert_eq!(board.next_startable(), Some(CardId::new("c")));
    }

    /// 迁移表已经放开，只剩「终态不复活」这一条：它必须仍然从 `transition` 返回错误。
    #[test]
    fn reviving_a_terminal_card_is_rejected() {
        let mut board = board_with(&["a"]);
        board
            .transition(&CardId::new("a"), CardState::Done)
            .unwrap();
        let error = board
            .transition(&CardId::new("a"), CardState::Queued)
            .unwrap_err();
        assert_eq!(
            error,
            TransitionError::Illegal {
                from: CardState::Done,
                to: CardState::Queued,
            }
        );
    }

    #[test]
    fn a_terminal_card_is_never_claimed_again() {
        let mut board = board_with(&["a", "b"]);
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
        board
            .transition(&CardId::new("a"), CardState::Failed)
            .unwrap();
        assert_eq!(board.claim_next_launch(), Some(CardId::new("b")));
        assert_eq!(
            board.get(&CardId::new("a")).unwrap().state,
            CardState::Failed
        );
    }

    #[test]
    fn a_card_that_went_back_to_the_queue_is_claimable_again() {
        let mut board = board_with(&["a"]);
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
        board
            .transition(&CardId::new("a"), CardState::NeedsYou)
            .unwrap();
        board
            .transition(&CardId::new("a"), CardState::Queued)
            .unwrap();
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
    }

    #[test]
    fn a_board_survives_a_serialization_round_trip() {
        // 控制面靠这个文件渲染看板：队列必须能完整地写出去再读回来。
        let mut board = board_with(&["a", "b"]);
        board.claim_next_launch();
        board
            .set_workdir(&CardId::new("a"), PathBuf::from("/w/a"))
            .unwrap();
        let json = serde_json::to_string(&board).unwrap();
        let restored: Board = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(
            restored.get(&CardId::new("a")).unwrap().state,
            CardState::Running
        );
        assert_eq!(
            restored.get(&CardId::new("a")).unwrap().workdir,
            Some(PathBuf::from("/w/a"))
        );
        assert_eq!(
            restored.get(&CardId::new("a")).unwrap().state,
            CardState::Running
        );
    }

    #[test]
    fn a_delivered_merge_card_is_born_queued_for_merge() {
        let mut board = Board::new();
        board.enqueue_merge(
            CardId::new("m1"),
            "kanban/a".into(),
            "main".into(),
            None,
            at(1, 0),
        );
        board.enqueue(
            CardId::new("a"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            at(1, 1),
        );
        let merge = board.get(&CardId::new("m1")).unwrap();
        // 投递它的人已经确认要合了，所以它不经过「先开一轮会话干活」那段。
        assert_eq!(merge.state, CardState::MergeQueued);
        assert_eq!(merge.merge_queued_at, Some(at(1, 0)));
        // 起点就比实现卡靠前，也不会抢走实现卡的会话通路。
        assert_eq!(board.claim_next_launch(), Some(CardId::new("a")));
        assert_eq!(board.claim_next_launch(), None);
    }

    /// 合并卡哪怕被旧数据/人工 `state queued` 放进了 `Queued`，也绝不能被
    /// 普通认领通路取走（那条路没有 `merge_gate` 与 attempt 记录）。它要
    /// 么被跳过让后面的实现卡照常启动，要么让队列保持空转——绝不 `Running`。
    #[test]
    fn a_merge_card_planted_in_queued_is_never_claimable() {
        let mut board = Board::new();
        board.enqueue_merge(
            CardId::new("m1"),
            "kanban/a".into(),
            "main".into(),
            None,
            at(1, 0),
        );
        let m1 = CardId::new("m1");
        board.transition(&m1, CardState::Queued).unwrap();
        // 只有这张卡时：队列没有可启动项。
        assert_eq!(board.next_startable(), None);
        assert_eq!(board.claim_next_launch(), None);
        assert_eq!(board.get(&m1).unwrap().state, CardState::Queued);

        // 后面排着实现卡：跳过合并卡去开实现卡，不把整个队列钉死。
        board.enqueue(
            CardId::new("impl"),
            "impl.spec.md".into(),
            "impl.plan.md".into(),
            at(1, 1),
        );
        assert_eq!(board.next_startable(), Some(CardId::new("impl")));
        assert_eq!(board.claim_next_launch(), Some(CardId::new("impl")));
        assert_eq!(
            board.get(&m1).unwrap().state,
            CardState::Queued,
            "合并卡必须留在原地，绝不被认领成 Running"
        );
    }

    #[test]
    fn a_used_merge_id_gets_a_numeric_suffix() {
        let mut board = Board::new();
        board.enqueue_merge(
            CardId::new("merge-a-into-main"),
            "a".into(),
            "main".into(),
            None,
            at(1, 0),
        );
        assert_eq!(
            board.next_free_merge_id("a", "main"),
            CardId::new("merge-a-into-main-2")
        );
        assert_eq!(
            board.next_free_merge_id("b", "main"),
            CardId::new("merge-b-into-main")
        );
    }

    #[test]
    fn a_card_without_a_workdir_field_still_deserializes() {
        // 前向兼容：早期落盘的 board.json 没有 workdir 字段，读回时必须是 None，
        // 而不是整份状态解析失败。
        let json = r#"{"cards":[{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}],"next_order":1}"#;
        let board: Board = serde_json::from_str(json).unwrap();
        assert_eq!(board.get(&CardId::new("a")).unwrap().workdir, None);
    }

    #[test]
    fn a_pre_queued_card_is_queued_nowhere_near_a_slot() {
        let mut board = Board::new();
        board.enqueue_prequeued(CardId::new("idea"), "一个想法".into(), None, at(1, 0));
        let card = board.get(&CardId::new("idea")).unwrap();
        assert_eq!(card.state, CardState::PreQueued);
        assert_eq!(card.title.as_deref(), Some("一个想法"));
        assert!(card.spec_path.as_os_str().is_empty());
        assert!(card.plan_path.as_os_str().is_empty());
        // 不占槽、不会被 claim 起来跑（它压根不是 Queued）。
        assert_eq!(board.next_startable(), None);
        assert_eq!(board.claim_next_launch(), None);
    }

    #[test]
    fn a_pre_queued_id_falls_back_and_gets_a_suffix_on_collision() {
        let mut board = Board::new();
        assert_eq!(
            board.next_free_prequeued_id("idea", at(1, 0)),
            CardId::new("idea")
        );
        // `slug()` 只保留 ASCII 字母数字，中文标题会 slug 成空串——此时回退到
        // 带时间戳的 id，绝不能全部塌成同一个 `prequeued`（否则每张卡同 id，
        // 追踪就废了，且 worktree 分支名会互撞）。
        let fallback = board.next_free_prequeued_id("我的想法", at(1, 0));
        assert!(
            fallback.0.starts_with("prequeued-"),
            "非 ASCII slug 回退到带时间戳的 id: {fallback:?}"
        );
        let other = board.next_free_prequeued_id("另一个想法", at(1, 1));
        assert_ne!(fallback, other, "两张中文标题的卡必须拿到不同 id");
        board.enqueue_prequeued(CardId::new("idea"), "idea".into(), None, at(1, 0));
        assert_eq!(
            board.next_free_prequeued_id("idea", at(1, 1)),
            CardId::new("idea-2")
        );
    }

    #[test]
    fn promoting_fills_the_paths_keeps_the_id_and_moves_to_the_back() {
        // 预排队卡**先**入队，竞争者**后**入队——否则被提升的卡本来就排在最后，
        // 「重排到队尾」这一断言在任何情况下都成立，测不出重排逻辑（原来那个
        // 版本的 `board_with(&["older"])` 就是这样：删掉 `card.order = order`
        // 测试照样绿）。
        let mut board = Board::new();
        let idea = CardId::new("idea");
        board.enqueue_prequeued(idea.clone(), "想法".into(), None, at(1, 0));
        board.enqueue(
            CardId::new("newer"),
            "newer.spec.md".into(),
            "newer.plan.md".into(),
            at(1, 1),
        );
        // 提升前：`idea` 的 order 更小——正是它「本来就排在竞争者之前」的证据。
        // （不能用 `next_startable` 证：预排队卡压根不参与启动。）
        let newer_before = board.get(&CardId::new("newer")).unwrap().clone();
        assert!(
            board.get(&idea).unwrap().order < newer_before.order,
            "前提：idea 原本排在竞争者之前"
        );
        board
            .promote_prequeued(
                &idea,
                "docs/idea.spec.md".into(),
                "docs/idea.plan.md".into(),
                None,
            )
            .unwrap();
        let card = board.get(&idea).unwrap();
        assert_eq!(card.id, idea, "id 绝不重算");
        assert_eq!(card.state, CardState::Queued);
        assert_eq!(card.spec_path, PathBuf::from("docs/idea.spec.md"));
        assert_eq!(card.plan_path, PathBuf::from("docs/idea.plan.md"));
        assert_eq!(card.title.as_deref(), Some("想法"), "未给新标题则保留");
        // 重排到队尾：若 `promote_prequeued` 里删掉 `card.order = order`，`idea`
        // 会保留 order 0 留在队首，下面两条断言都会失败——这就是本测试的强制点。
        assert!(
            card.order > newer_before.order,
            "提升后必须排到原本在它后面的卡之后"
        );
        assert_eq!(
            board.next_startable(),
            Some(CardId::new("newer")),
            "提升后的卡让位于竞争者"
        );
    }

    #[test]
    fn promoting_a_prequeued_card_keeps_its_origin_thread() {
        // 提升不重算 id、也不动溯源：讨论会话随卡走到 Queued。
        let mut board = Board::new();
        board.enqueue_prequeued(
            CardId::new("idea"),
            "一个想法".into(),
            Some("thread-discuss-1".into()),
            at(1, 0),
        );
        board
            .promote_prequeued(
                &CardId::new("idea"),
                "a.spec.md".into(),
                "a.plan.md".into(),
                None,
            )
            .unwrap();
        let card = board.get(&CardId::new("idea")).unwrap();
        assert_eq!(card.state, CardState::Queued);
        assert_eq!(card.origin_thread_id.as_deref(), Some("thread-discuss-1"));
    }

    #[test]
    fn promoting_with_a_new_title_overwrites_it_but_not_the_id() {
        let mut board = Board::new();
        let idea = CardId::new("idea");
        board.enqueue_prequeued(
            idea.clone(),
            "旧标题".into(),
            Some("thread-x".into()),
            at(1, 0),
        );
        board
            .promote_prequeued(&idea, "s".into(), "p".into(), Some("新标题".into()))
            .unwrap();
        let card = board.get(&idea).unwrap();
        assert_eq!(card.title.as_deref(), Some("新标题"));
        assert_eq!(card.id, idea);
    }

    #[test]
    fn promoting_a_card_that_is_not_pre_queued_is_rejected() {
        let mut board = board_with(&["a"]); // a 已是 Queued
        let error = board
            .promote_prequeued(&CardId::new("a"), "s".into(), "p".into(), None)
            .unwrap_err();
        assert_eq!(
            error,
            TransitionError::Illegal {
                from: CardState::Queued,
                to: CardState::Queued,
            }
        );
    }

    #[test]
    fn promoting_a_needs_you_or_awaiting_merge_card_leaves_it_untouched() {
        // 这些状态都能合法地转回 `Queued`（见 `can_transition_to`）。若 `promote_prequeued`
        // 拿转移合法性当守卫，一次 id 搞错的提升就会覆写真卡的 spec/plan 并把它
        // 甩到队尾——静默数据丢失。这里把「拒绝且原封不动」钉死。
        let mut board = board_with(&["a", "b"]);
        board.claim_next_launch(); // a -> Running
        board
            .transition(&CardId::new("a"), CardState::NeedsYou)
            .unwrap();
        let before = board.get(&CardId::new("a")).unwrap().clone();

        let error = board
            .promote_prequeued(
                &CardId::new("a"),
                "docs/hijacked.spec.md".into(),
                "docs/hijacked.plan.md".into(),
                Some("劫持".into()),
            )
            .unwrap_err();
        assert_eq!(
            error,
            TransitionError::Illegal {
                from: CardState::NeedsYou,
                to: CardState::Queued,
            }
        );
        let after = board.get(&CardId::new("a")).unwrap().clone();
        assert_eq!(after.state, CardState::NeedsYou, "状态不许被改动");
        assert_eq!(after.spec_path, before.spec_path, "spec 路径不许被覆写");
        assert_eq!(after.plan_path, before.plan_path, "plan 路径不许被覆写");
        assert_eq!(after.title, before.title, "标题不许被覆写");
        assert_eq!(after.order, before.order, "不许被重排");
        // 队列秩序不受影响：b 仍是队首。
        assert_eq!(board.next_startable(), Some(CardId::new("b")));

        // AwaitingMerge 同样必须被拒（转 `Queued` 也是合法边）。
        let mut board = board_with(&["c"]);
        board.claim_next_launch(); // c -> Running
        board
            .transition(&CardId::new("c"), CardState::AwaitingMerge)
            .unwrap();
        let before = board.get(&CardId::new("c")).unwrap().clone();
        let error = board
            .promote_prequeued(&CardId::new("c"), "s".into(), "p".into(), None)
            .unwrap_err();
        assert_eq!(
            error,
            TransitionError::Illegal {
                from: CardState::AwaitingMerge,
                to: CardState::Queued,
            }
        );
        let after = board.get(&CardId::new("c")).unwrap();
        assert_eq!(after.state, CardState::AwaitingMerge);
        assert_eq!(after.spec_path, before.spec_path);
        assert_eq!(after.plan_path, before.plan_path);
        assert_eq!(after.order, before.order);
    }

    #[test]
    fn a_prequeued_card_keeps_the_discussion_session_it_was_captured_in() {
        let mut board = Board::new();
        board.enqueue_prequeued(
            CardId::new("idea"),
            "一个想法".into(),
            Some("thread-discuss-1".into()),
            at(1, 0),
        );
        let card = board.get(&CardId::new("idea")).unwrap();
        assert_eq!(card.origin_thread_id.as_deref(), Some("thread-discuss-1"));
    }

    #[test]
    fn a_prequeued_card_without_a_discussion_session_has_none() {
        let mut board = Board::new();
        board.enqueue_prequeued(CardId::new("idea"), "一个想法".into(), None, at(1, 0));
        assert_eq!(
            board.get(&CardId::new("idea")).unwrap().origin_thread_id,
            None
        );
    }

    #[test]
    fn implementation_and_merge_cards_have_no_origin_thread() {
        // 只有预排队卡记录讨论会话；实现卡/合并卡的该字段为空。
        let mut board = Board::new();
        board.enqueue(
            CardId::new("impl"),
            "a.spec.md".into(),
            "a.plan.md".into(),
            at(1, 0),
        );
        board.enqueue_merge(
            CardId::new("merge"),
            "kanban/a".into(),
            "main".into(),
            None,
            at(1, 0),
        );
        assert_eq!(
            board.get(&CardId::new("impl")).unwrap().origin_thread_id,
            None
        );
        assert_eq!(
            board.get(&CardId::new("merge")).unwrap().origin_thread_id,
            None
        );
    }

    // —— 卡片依赖（depends_on）——

    fn id(value: &str) -> CardId {
        CardId::new(value)
    }

    #[test]
    fn set_depends_on_deduplicates_and_keeps_the_first_seen_order() {
        let mut board = board_with(&["a", "b", "target"]);
        let saved = board
            .set_depends_on(&id("target"), vec![id("b"), id("a"), id("b")])
            .unwrap();
        assert_eq!(saved, vec![id("b"), id("a")], "去重且保留首次出现顺序");
        assert_eq!(board.get(&id("target")).unwrap().depends_on, saved);
    }

    #[test]
    fn set_depends_on_rejects_illegal_targets_and_dependencies() {
        let cases: &[CaseFn] = &[
            ("self_dependency", |name| {
                let mut board = board_with(&["a"]);
                let error = board.set_depends_on(&id("a"), vec![id("a")]).unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::SelfDependency(id("a")),
                    "case `{name}`: error"
                );
                assert!(
                    board.get(&id("a")).unwrap().depends_on.is_empty(),
                    "case `{name}`: rejected write must not mutate"
                );
            }),
            ("unknown_card", |name| {
                let mut board = board_with(&["a"]);
                let error = board.set_depends_on(&id("ghost"), vec![]).unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::UnknownCard(id("ghost")),
                    "case `{name}`"
                );
            }),
            ("unknown_dependency", |name| {
                let mut board = board_with(&["a"]);
                let error = board
                    .set_depends_on(&id("a"), vec![id("nope")])
                    .unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::UnknownDependency(id("nope")),
                    "case `{name}`"
                );
            }),
            ("pre_queued_dependency", |name| {
                let mut board = board_with(&["a"]);
                board.enqueue_prequeued(id("idea"), "想法".into(), None, at(2, 0));
                let error = board
                    .set_depends_on(&id("a"), vec![id("idea")])
                    .unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::PreQueuedDependency(id("idea")),
                    "case `{name}`"
                );
            }),
            ("target_no_longer_queued", |name| {
                let mut board = board_with(&["a", "b"]);
                board.claim_next_launch(); // a -> Running
                let error = board.set_depends_on(&id("a"), vec![id("b")]).unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::NotEditable {
                        id: id("a"),
                        state: CardState::Running,
                        kind: CardKind::Implementation,
                    },
                    "case `{name}`"
                );
            }),
            ("merge_card_target", |name| {
                let mut board = Board::new();
                board.enqueue_merge(id("m1"), "kanban/a".into(), "main".into(), None, at(1, 0));
                let error = board.set_depends_on(&id("m1"), vec![]).unwrap_err();
                assert_eq!(
                    error,
                    DependencyError::NotEditable {
                        id: id("m1"),
                        state: CardState::MergeQueued,
                        kind: CardKind::Merge,
                    },
                    "case `{name}`"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    #[test]
    fn set_depends_on_rejects_a_two_node_cycle_and_reports_the_path() {
        let mut board = board_with(&["a", "b"]);
        board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
        let error = board.set_depends_on(&id("b"), vec![id("a")]).unwrap_err();
        assert_eq!(
            error,
            DependencyError::Cycle(vec![id("b"), id("a"), id("b")])
        );
        // 被拒绝的写入不得改动原值。
        assert!(board.get(&id("b")).unwrap().depends_on.is_empty());
    }

    #[test]
    fn set_depends_on_rejects_a_three_node_cycle_and_reports_the_path() {
        let mut board = board_with(&["a", "b", "c"]);
        board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
        board.set_depends_on(&id("b"), vec![id("c")]).unwrap();
        let error = board.set_depends_on(&id("c"), vec![id("a")]).unwrap_err();
        assert_eq!(
            error,
            DependencyError::Cycle(vec![id("c"), id("a"), id("b"), id("c")])
        );
    }

    #[test]
    fn a_cycle_error_names_the_path_in_its_message() {
        let mut board = board_with(&["a", "b"]);
        board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
        let error = board.set_depends_on(&id("b"), vec![id("a")]).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("a") && text.contains("b") && text.contains("->"),
            "环路径必须可读: {text}"
        );
    }

    #[test]
    fn validate_depends_on_accepts_ids_pending_in_the_same_tick() {
        // 同 tick 投递：依赖的卡还没落进 Board，但它的投递已经就位。
        let board = board_with(&["a"]);
        let mut pending = std::collections::HashSet::new();
        pending.insert("sibling".to_string());
        let saved = board
            .validate_depends_on(&id("a"), &[id("sibling")], &pending)
            .unwrap();
        assert_eq!(saved, vec![id("sibling")]);
    }

    /// 同 tick 的 `promote A` + `add B --depends-on A`：A 此刻还以 `PreQueued`
    /// 留在盘上看板里，但它的提升投递已经就位。预检必须让 `pending_valid_ids`
    /// 压过看板状态——否则「先提升再依赖」这条正当路径会被误判为
    /// `PreQueuedDependency`，而投递还没落盘就失败。
    #[test]
    fn a_pre_queued_card_pending_in_the_same_tick_is_an_acceptable_dependency() {
        let mut board = board_with(&["target"]);
        board.enqueue_prequeued(id("idea"), "想法".into(), None, at(2, 0));
        let mut pending = std::collections::HashSet::new();
        pending.insert("idea".to_string());
        let saved = board
            .validate_depends_on(&id("target"), &[id("idea")], &pending)
            .unwrap();
        assert_eq!(saved, vec![id("idea")]);

        // 没有投递凭据时，同一张 `PreQueued` 卡仍然必须被拒：预排队卡不该被依赖。
        let empty = std::collections::HashSet::new();
        let error = board
            .validate_depends_on(&id("target"), &[id("idea")], &empty)
            .unwrap_err();
        assert_eq!(error, DependencyError::PreQueuedDependency(id("idea")));
    }

    /// 调度器与阻塞明细必须对每种前置状态给出同一套派生结果；本表是各派生入口的共同事实源。
    #[test]
    fn startability_and_blocked_by_derive_from_dependency_statuses() {
        let cases: &[CaseFn] = &[
            ("next_startable_skips_blocked_head", |name| {
                let mut board = board_with(&["a", "b"]);
                // a 队首但等 b：调度器必须跳过它去开 b。
                board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
                assert_eq!(
                    board.next_startable(),
                    Some(id("b")),
                    "case `{name}`: skips blocked head"
                );
                board.claim_next_launch();
                assert_eq!(
                    board.next_startable(),
                    None,
                    "case `{name}`: a remains blocked"
                );
            }),
            ("blocked_card_unlocks_when_dependency_is_done", |name| {
                let mut board = board_with(&["a", "b"]);
                board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
                board.claim_next_launch(); // b -> Running
                board.transition(&id("b"), CardState::Done).unwrap();
                assert_eq!(
                    board.next_startable(),
                    Some(id("a")),
                    "case `{name}`: 前置 Done 即解锁"
                );
            }),
            ("archived_done_dependency_still_satisfies", |name| {
                let mut board = board_with(&["a", "b"]);
                board.set_depends_on(&id("a"), vec![id("b")]).unwrap();
                board.claim_next_launch();
                board.transition(&id("b"), CardState::Done).unwrap();
                board.archive(&id("b")).unwrap();
                assert!(
                    board.get(&id("b")).unwrap().archived,
                    "case `{name}`: 前提：前置卡已归档"
                );
                assert_eq!(board.next_startable(), Some(id("a")), "case `{name}`");
            }),
            ("next_startable_none_when_all_queued_blocked", |name| {
                let mut board = board_with(&["a", "b", "upstream"]);
                board
                    .set_depends_on(&id("a"), vec![id("upstream")])
                    .unwrap();
                board
                    .set_depends_on(&id("b"), vec![id("upstream")])
                    .unwrap();
                // upstream 自己先跑起来，于是队列里只剩两张被阻塞的卡。
                assert_eq!(
                    board.next_startable(),
                    Some(id("upstream")),
                    "case `{name}`: upstream runs first"
                );
                board.claim_next_launch();
                assert_eq!(
                    board.next_startable(),
                    None,
                    "case `{name}`: only blocked cards left"
                );
            }),
            (
                "is_ready_to_start_false_while_dependency_unsatisfied",
                |name| {
                    let mut board = board_with(&["target", "dep"]);
                    assert!(
                        board.is_ready_to_start(board.get(&id("target")).unwrap()),
                        "case `{name}`: no deps -> ready"
                    );
                    board
                        .set_depends_on(&id("target"), vec![id("dep")])
                        .unwrap();
                    assert!(
                        !board.is_ready_to_start(board.get(&id("target")).unwrap()),
                        "case `{name}`: unsatisfied dep -> not ready"
                    );
                },
            ),
            ("blocked_by_lists_only_unsatisfied", |name| {
                let mut board = board_with(&["target", "ready", "waiting", "failed"]);
                board.transition(&id("ready"), CardState::Done).unwrap();
                board.transition(&id("failed"), CardState::Failed).unwrap();
                board
                    .set_depends_on(
                        &id("target"),
                        vec![id("ready"), id("waiting"), id("failed")],
                    )
                    .unwrap();
                let blocked = board.blocked_by(board.get(&id("target")).unwrap());
                assert_eq!(
                    blocked
                        .iter()
                        .map(|entry| (entry.id.clone(), entry.reason))
                        .collect::<Vec<_>>(),
                    vec![
                        (id("waiting"), DependencyStatus::Waiting),
                        (id("failed"), DependencyStatus::Failed),
                    ],
                    "case `{name}`"
                );
            }),
            ("blocked_by_empty_for_non_queued", |name| {
                let mut board = board_with(&["target", "dep"]);
                board
                    .set_depends_on(&id("target"), vec![id("dep")])
                    .unwrap();
                // 直接迁移而不是 claim：被阻塞的 target 不会被调度器认领。
                board.transition(&id("target"), CardState::Running).unwrap();
                let blocked = board.blocked_by(board.get(&id("target")).unwrap());
                assert!(
                    blocked.is_empty(),
                    "case `{name}`: 非 Queued 卡不派生阻塞明细"
                );
                // 而 dependency_items 仍然给出完整解析结果（抽屉只读展示要用）。
                assert_eq!(
                    board
                        .dependency_items(board.get(&id("target")).unwrap())
                        .len(),
                    1,
                    "case `{name}`: dependency_items still resolves"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    /// 一条前置在每种状态下的派生结果。这张表就是 spec §2.3 的单一事实源。
    #[test]
    fn dependency_items_report_each_derived_status() {
        let mut board = board_with(&["target", "waiting", "done", "failed", "cancelled", "gone"]);
        // done / failed / cancelled 是终态。
        board.transition(&id("done"), CardState::Done).unwrap();
        board.transition(&id("failed"), CardState::Failed).unwrap();
        board
            .transition(&id("cancelled"), CardState::Cancelled)
            .unwrap();
        // gone: 先声明依赖，再归档并物理删除——purge 是 Missing 的唯一来源。
        board
            .set_depends_on(
                &id("target"),
                vec![
                    id("waiting"),
                    id("done"),
                    id("failed"),
                    id("cancelled"),
                    id("gone"),
                ],
            )
            .unwrap();
        board.transition(&id("gone"), CardState::Done).unwrap();
        board.archive(&id("gone")).unwrap();
        board.purge(&id("gone")).unwrap();
        let items = board.dependency_items(board.get(&id("target")).unwrap());
        let statuses: Vec<_> = items
            .iter()
            .map(|item| (item.id.clone(), item.status))
            .collect();
        assert_eq!(
            statuses,
            vec![
                (id("waiting"), DependencyStatus::Waiting),
                (id("done"), DependencyStatus::Satisfied),
                (id("failed"), DependencyStatus::Failed),
                (id("cancelled"), DependencyStatus::Cancelled),
                (id("gone"), DependencyStatus::Missing),
            ]
        );
        let done = items.iter().find(|item| item.id == id("done")).unwrap();
        assert!(!done.archived);
        assert_eq!(done.state, Some(CardState::Done));
        let gone = items.iter().find(|item| item.id == id("gone")).unwrap();
        assert_eq!(gone.state, None, "已删除的前置没有状态");
        assert_eq!(gone.title, "gone");

        // 已归档的 Done 前置：仍然 Satisfied，且 archived 标记可读。
        let mut board = board_with(&["target", "old"]);
        board.transition(&id("old"), CardState::Done).unwrap();
        board.archive(&id("old")).unwrap();
        board
            .set_depends_on(&id("target"), vec![id("old")])
            .unwrap();
        let items = board.dependency_items(board.get(&id("target")).unwrap());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, DependencyStatus::Satisfied);
        assert!(items[0].archived);
    }

    #[test]
    fn dependents_list_unarchived_waiters_in_start_order() {
        let cases: &[CaseFn] = &[
            ("lists_in_start_order", |name| {
                let mut board = board_with(&["upstream", "first", "second"]);
                board
                    .set_depends_on(&id("second"), vec![id("upstream")])
                    .unwrap();
                board
                    .set_depends_on(&id("first"), vec![id("upstream")])
                    .unwrap();
                let dependents = board.dependents(&id("upstream"));
                // 按 order 排序，不是按写入顺序。
                assert_eq!(
                    dependents
                        .iter()
                        .map(|entry| entry.id.clone())
                        .collect::<Vec<_>>(),
                    vec![id("first"), id("second")],
                    "case `{name}`"
                );
                assert_eq!(dependents[0].state, CardState::Queued, "case `{name}`");
            }),
            ("excludes_archived", |name| {
                let mut board = board_with(&["upstream", "waiter"]);
                board
                    .set_depends_on(&id("waiter"), vec![id("upstream")])
                    .unwrap();
                board
                    .transition(&id("waiter"), CardState::Cancelled)
                    .unwrap();
                board.archive(&id("waiter")).unwrap();
                assert!(
                    board.dependents(&id("upstream")).is_empty(),
                    "case `{name}`"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    #[test]
    fn card_display_title_falls_back_from_title_to_spec_file_to_id() {
        let mut board = board_with(&["no-title"]);
        let no_title = board.get(&id("no-title")).unwrap();
        assert_eq!(Board::card_display_title(no_title), "no-title.spec.md");

        board.enqueue_prequeued(id("idea"), "一个想法".into(), None, at(1, 0));
        let titled = board.get(&id("idea")).unwrap();
        assert_eq!(Board::card_display_title(titled), "一个想法");

        board.enqueue_merge(id("merge-x"), "a".into(), "main".into(), None, at(1, 0));
        let merge = board.get(&id("merge-x")).unwrap();
        assert_eq!(
            Board::card_display_title(merge),
            "merge-x",
            "无 title 也无 spec_path 时回落到 id"
        );
    }

    /// 菱形依赖不是环：两条路径共享一个中间节点也必须放行。
    #[test]
    fn a_diamond_is_not_a_cycle() {
        let mut board = board_with(&["a", "b", "c", "top"]);
        board.set_depends_on(&id("a"), vec![id("c")]).unwrap();
        board.set_depends_on(&id("b"), vec![id("c")]).unwrap();
        board
            .set_depends_on(&id("top"), vec![id("a"), id("b")])
            .unwrap();
        assert_eq!(
            board.get(&id("top")).unwrap().depends_on,
            vec![id("a"), id("b")]
        );
    }

    #[test]
    fn submission_activity_counts_implementation_cards_including_archived_and_excludes_merge() {
        use chrono::NaiveDate;

        let mut board = Board::new();
        let make_dt = |y, m, d, h| {
            Local
                .with_ymd_and_hms(y, m, d, h, 0, 0)
                .single()
                .expect("valid local datetime")
        };

        // Two implementation cards on the same day; one will be archived.
        board.enqueue(
            CardId::new("impl-1"),
            PathBuf::from("a.spec.md"),
            PathBuf::from("a.plan.md"),
            make_dt(2026, 12, 20, 9),
        );
        board.enqueue(
            CardId::new("impl-2"),
            PathBuf::from("b.spec.md"),
            PathBuf::from("b.plan.md"),
            make_dt(2026, 12, 20, 18),
        );
        board
            .transition(&CardId::new("impl-1"), CardState::Done)
            .unwrap();
        board.archive(&CardId::new("impl-1")).unwrap();

        // PreQueued card is also a user-submitted implementation card.
        board.enqueue_prequeued(
            CardId::new("pre-1"),
            "Future idea".into(),
            None,
            make_dt(2026, 12, 28, 10),
        );

        // Merge card must be excluded.
        board.enqueue_merge(
            CardId::new("merge-1"),
            "feat/a".into(),
            "main".into(),
            Some(CardId::new("impl-1")),
            make_dt(2026, 12, 20, 20),
        );

        // Out-of-window (too old) and future cards must be ignored.
        board.enqueue(
            CardId::new("too-old"),
            PathBuf::from("old.spec.md"),
            PathBuf::from("old.plan.md"),
            make_dt(2025, 12, 20, 10),
        );
        board.enqueue(
            CardId::new("future"),
            PathBuf::from("fut.spec.md"),
            PathBuf::from("fut.plan.md"),
            make_dt(2026, 12, 29, 10),
        );

        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let activity = board.submission_activity(today, 371);

        assert_eq!(activity.len(), 2);
        assert_eq!(activity.get("2026-12-20"), Some(&2));
        assert_eq!(activity.get("2026-12-28"), Some(&1));
        assert!(!activity.contains_key("2025-12-20"));
        assert!(!activity.contains_key("2026-12-29"));
    }

    #[test]
    fn submission_activity_on_empty_board_is_empty() {
        let board = Board::new();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        assert!(board.submission_activity(today, 371).is_empty());
    }
}
