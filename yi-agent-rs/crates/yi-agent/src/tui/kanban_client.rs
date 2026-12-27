//! 看板数据层：把「在线 socket」与「离线 board.json」两路数据统一成一份快照。
//!
//! 这一层只做 I/O 与数据归一化，不含任何 TUI 渲染或状态机。所有函数都是
//! **同步阻塞**的普通 `fn`，不依赖 tokio 运行时——TUI 主循环负责把它们丢进
//! `spawn_blocking`，因此这里既不能 `await`，也不能假定自己跑在 reactor 里。
//!
//! 两条路径的字符串表示必须不可能漂移：离线卡的状态名由
//! `serde_json::to_value(card.state)` 产出，与 `board/list` 的在线 JSON 同源。
//!
//! 只读约束：`fetch_board` 绝不创建 `.yi-agent/` 目录、绝不写
//! `preferences.json`；只有用户显式切换开关时才由 `set_project_switch` 落盘。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use yi_agent_kanban_core::board::Board;
use yi_agent_kanban_core::card::Card;
use yi_agent_kanban_core::layout::{global_preferences_path, project_preferences_path};
use yi_agent_kanban_core::switch::{SwitchValue, read_layer, resolve, write_layer};
use yi_agent_kanban_ipc::server::socket_path;
use yi_agent_supervisors::query_client::{QueryError, query};

/// A `git` command with the shared isolation flags
/// (null stdin, no terminal prompt, no pager, no console window).
fn git_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    yi_agent_tools::worktree::configure_git_command(&mut cmd);
    cmd
}

/// 「已完成」列默认最多展示的卡片数；超出时由界面提供展开 / 收起。
pub const DONE_COLLAPSED_LIMIT: usize = 10;

/// 单次查询超时。桌面端同值；1.5s 既能让断掉的 daemon 尽快降级，又不至于
/// 把一次正常的合并请求误杀。
const QUERY_TIMEOUT: Duration = Duration::from_millis(1500);

/// 合并类写操作在服务不可达时的统一提示。
const OFFLINE_MERGE_ERROR: &str = "看板服务未运行，请先启动项目 daemon 后再试";

/// 启动后等看板 socket 应答的预算。首次装配要建库、解析清单、起 daemon，
/// 10 秒是冷启动的实际上限；超时只报告「没起来」，不影响已落盘的装配结果。
const START_ONLINE_BUDGET: Duration = Duration::from_secs(10);

/// 停止后等看板不再应答的预算。宿主退出与 daemon 收尾通常在 1 秒内完成。
const STOP_OFFLINE_BUDGET: Duration = Duration::from_secs(3);

/// 移除前探测看板是否来得及应答的预算，与桌面端 `kanban/remove` 的 2 秒一致。
const REMOVAL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// 轮询看板状态的间隔。
const BOARD_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 看板快照的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardMode {
    /// 通过插件查询 socket 读到的实时看板。
    Online,
    /// socket 不可达，读的是磁盘上的 `board.json`；写操作不可用。
    OfflineReadOnly { reason: String },
    /// 项目还没有看板记录（`board.json` 不存在）。
    EmptyNoBoard,
}

/// 看板四列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KanbanColumn {
    /// `pre_queued`、`queued`
    Queued,
    /// `running`、`merge_queued`，以及任何未知状态串
    Doing,
    /// `needs_you`、`awaiting_merge`
    NeedDecision,
    /// `done`、`failed`、`cancelled`
    Done,
}

impl KanbanColumn {
    /// 四列的固定顺序（与桌面端一致）。
    pub const ALL: [KanbanColumn; 4] = [
        KanbanColumn::Queued,
        KanbanColumn::Doing,
        KanbanColumn::NeedDecision,
        KanbanColumn::Done,
    ];

    /// 列头文案，与桌面端 `COLUMN_TITLES` 逐字一致。
    pub fn title(&self) -> &'static str {
        match self {
            KanbanColumn::Queued => "排队中",
            KanbanColumn::Doing => "进行中",
            KanbanColumn::NeedDecision => "待处理",
            KanbanColumn::Done => "已完成",
        }
    }

    /// 状态串 → 列。未知状态兜底到 `Doing`，与桌面端 `columnForState` 一致。
    pub fn from_state(state: &str) -> Self {
        match state {
            "pre_queued" | "queued" => KanbanColumn::Queued,
            "needs_you" | "awaiting_merge" => KanbanColumn::NeedDecision,
            "done" | "failed" | "cancelled" => KanbanColumn::Done,
            // `running`、`merge_queued` 以及任何不认识的状态串。
            _ => KanbanColumn::Doing,
        }
    }
}

/// 一张卡片的展示视图。字段全部归一化为字符串 / 布尔，避免把后端类型泄漏到 UI。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanCardView {
    pub id: String,
    pub title: String,
    pub state: String,
    pub column: KanbanColumn,
    pub kind: String,
    pub spec_path: Option<String>,
    pub plan_path: Option<String>,
    pub workdir: Option<String>,
    pub thread_id: Option<String>,
    pub origin_thread_id: Option<String>,
    pub source_ref: Option<String>,
    pub base_ref: Option<String>,
    pub origin_card: Option<String>,
    pub detail: Option<String>,
    pub enqueued_at: Option<String>,
    pub terminal_at: Option<String>,
    pub merge_queued_at: Option<String>,
    pub observed_at: Option<String>,
    pub last_alive_at: Option<String>,
    pub stale: bool,
    pub merging: bool,
    pub merge_queue_position: Option<usize>,
    /// 本卡启动前必须先 `Done` 的前置卡 id（持久化事实，顺序稳定无重复）。
    pub depends_on: Vec<String>,
    /// `depends_on` 的实时投影：含已归档 / 已删除的前置卡，标题已在看板侧解析好。
    pub dependency_items: Vec<DependencyItemView>,
    /// 未满足的前置条目；非 `queued` 或已全部满足时为空。
    pub blocked_by: Vec<BlockedByEntryView>,
    /// 正在等本卡的未归档下游卡片。
    pub dependents: Vec<DependentEntryView>,
}

/// 单条前置依赖的展示项（spec §3.3）。
///
/// `status` 是看板**派生**的语义状态，不是卡片当前状态：已归档的 `Done` 前置卡
/// 仍是 `satisfied`，而被 `purge` 掉的前置卡是 `missing`。TUI 只负责展示，
/// 绝不从可见卡里自己重算——归档卡根本不在板面上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyItemView {
    pub id: String,
    pub title: String,
    /// 前置卡当前状态；看板上已经没有这张卡时为 `None`。
    pub state: Option<String>,
    /// 已归档的 `Done` 前置卡仍算满足，但板面上不再展示。
    pub archived: bool,
    /// `satisfied` / `waiting` / `failed` / `cancelled` / `missing`。
    pub status: String,
}

/// 一条未满足的前置依赖：列表标记与详情段落都读它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedByEntryView {
    pub id: String,
    pub title: String,
    pub state: Option<String>,
    /// `waiting` / `failed` / `cancelled` / `missing`。
    pub reason: String,
}

/// 一张在等本卡的下游卡片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependentEntryView {
    pub id: String,
    pub title: String,
    pub state: String,
}

/// 合并被卡住的信息。`phase == "uncertain"` 时可在线恢复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBlockInfo {
    pub card_id: String,
    pub action_id: Option<String>,
    pub reason: String,
    pub phase: Option<String>,
}

/// 统一的看板快照：在线与离线共用同一个结构。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanBoardSnapshot {
    pub mode: BoardMode,
    pub switch_enabled: bool,
    /// 开关来源：`"project"` / `"global"` / `"default"`。
    pub switch_scope: String,
    pub cards: Vec<KanbanCardView>,
    pub merge_block: Option<MergeBlockInfo>,
    pub parse_warning: Option<String>,
}

impl KanbanBoardSnapshot {
    /// 某一列的卡片。`Done` 列按 `terminal_at ?? enqueued_at` 倒序；
    /// `show_all_done == false` 时截断到 [`DONE_COLLAPSED_LIMIT`]。
    pub fn cards_in(&self, col: KanbanColumn, show_all_done: bool) -> Vec<&KanbanCardView> {
        let mut cards: Vec<&KanbanCardView> = self
            .cards
            .iter()
            .filter(|card| card.column == col)
            .collect();
        if col == KanbanColumn::Done {
            // 倒序：有时间的在前，时间大的在前。同键时 `sort_by` 稳定，
            // 保留看板原始顺序（与桌面端「后入队的仍在前」一致）。
            cards.sort_by(|left, right| {
                let left_key = left.terminal_at.as_deref().or(left.enqueued_at.as_deref());
                let right_key = right
                    .terminal_at
                    .as_deref()
                    .or(right.enqueued_at.as_deref());
                right_key.cmp(&left_key)
            });
            if !show_all_done {
                cards.truncate(DONE_COLLAPSED_LIMIT);
            }
        }
        cards
    }

    /// 某一列的总数（不受折叠影响）。
    pub fn total_in(&self, col: KanbanColumn) -> usize {
        self.cards.iter().filter(|card| card.column == col).count()
    }

    /// `Done` 列被折叠隐藏的张数。
    pub fn hidden_done_count(&self, show_all_done: bool) -> usize {
        if show_all_done {
            return 0;
        }
        self.total_in(KanbanColumn::Done)
            .saturating_sub(DONE_COLLAPSED_LIMIT)
    }

    /// 按 id 找卡片。
    pub fn find_card(&self, id: &str) -> Option<&KanbanCardView> {
        self.cards.iter().find(|card| card.id == id)
    }

    /// 这份快照里可恢复的合并锁坐标：`(card_id, action_id)`。
    ///
    /// 恢复是**在线写操作**，并且需要完整的阻塞记录，所以同时要求：在线、
    /// `card_id` 非空、`action_id` 存在。三处判断（能否按 `R` / 横幅写什么 /
    /// `/kanban list` 写什么）都必须用这一个函数——之前它们是三份手抄的
    /// 条件，漏掉「在线」这一条就导致离线时提示用户按 R，按了却只会回
    /// 「当前没有可恢复的合并锁」。
    pub fn recoverable_merge_block(&self) -> Option<(&str, &str)> {
        if !matches!(self.mode, BoardMode::Online) {
            return None;
        }
        let block = self.merge_block.as_ref()?;
        if block.card_id.is_empty() {
            return None;
        }
        let action_id = block.action_id.as_deref()?;
        Some((block.card_id.as_str(), action_id))
    }
}

/// `workdir` 对应的看板状态目录：`<workdir>/.yi-agent/superpowers-kanban`。
pub fn state_dir_for(workdir: &Path) -> PathBuf {
    workdir.join(".yi-agent").join("superpowers-kanban")
}

/// 读取一份看板快照。在线优先，socket 不可达时降级读本地 `board.json`。
///
/// 只读：绝不创建 `.yi-agent/`，绝不写 `preferences.json`。
pub fn fetch_board(workdir: &Path) -> KanbanBoardSnapshot {
    let state_dir = state_dir_for(workdir);
    match socket_path(&state_dir) {
        Ok(socket) => match query(&socket, "board/list", &json!({}), QUERY_TIMEOUT) {
            Ok(value) => {
                let (cards, parse_warning) = parse_online_cards(&value);
                let merge_block = parse_merge_block(&value);
                let (switch_enabled, switch_scope) = fetch_switch_online(&socket, &state_dir);
                KanbanBoardSnapshot {
                    mode: BoardMode::Online,
                    switch_enabled,
                    switch_scope,
                    cards,
                    merge_block,
                    parse_warning,
                }
            }
            Err(error) => offline_board(&state_dir, format!("看板服务未连接：{error}")),
        },
        Err(error) => offline_board(&state_dir, format!("无法解析看板 socket：{error}")),
    }
}

/// 切换当前项目的看板开关。在线优先，socket 不可达时写项目层偏好。
pub fn set_project_switch(workdir: &Path, enabled: bool) -> Result<String, String> {
    let state_dir = state_dir_for(workdir);
    let message = if enabled {
        "项目看板已开启"
    } else {
        "项目看板已关闭"
    };
    set_project_switch_at(&state_dir, socket_path(&state_dir), enabled, message)
}

/// `set_project_switch` 的纯逻辑体：socket 解析结果由调用方传入，好让「算不出
/// socket 就走离线」这条分支可被确定性地测到——真实的 `SocketPathError` 需要
/// `$TMPDIR` 本身深到回退也超长，那只能靠改进程全局环境变量造出来，在并行测试
/// 里不安全。
fn set_project_switch_at(
    state_dir: &Path,
    socket: Result<PathBuf, yi_agent_kanban_ipc::socket::SocketPathError>,
    enabled: bool,
    message: &str,
) -> Result<String, String> {
    match socket {
        Ok(socket) => {
            match query(
                &socket,
                "board/writeSwitch",
                &json!({ "on": enabled }),
                QUERY_TIMEOUT,
            ) {
                Ok(_) => Ok(message.to_string()),
                Err(QueryError::Connect { .. }) => {
                    write_switch_offline(state_dir, enabled, message)
                }
                Err(error) => Err(format!("切换看板开关失败：{error}")),
            }
        }
        // 解析不出 socket 路径（深项目路径下回退后仍超过 `sun_path` 上限）时
        // 只能走离线写：`write_switch_offline` 本来就不需要 socket，只有
        // `state_dir`，没有理由因为算不出 socket 就拒绝写开关。
        Err(_) => write_switch_offline(state_dir, enabled, message),
    }
}

/// 请求合并。仅在线可用。
pub fn request_merge(workdir: &Path, card_id: &str) -> Result<String, String> {
    let value = merge_query(workdir, "merge_request", json!({ "card_id": card_id }))?;
    match value.get("status").and_then(Value::as_str) {
        Some("queued") => match value.get("position").and_then(Value::as_u64) {
            // 线上 `position` 是「前面还有几张」（0 = 队首），不是从 1 起
            // 的名次；展示给人看要加一。别把它当成 1-based 直接用，那会让
            // 队首显示「第 0 位」。
            Some(position) => {
                let rank = position.saturating_add(1);
                Ok(format!("已加入合并队列，当前排第 {rank} 位"))
            }
            None => Ok("已加入合并队列".to_string()),
        },
        Some("denied") => {
            let reason = non_empty(value.get("reason").and_then(Value::as_str))
                .unwrap_or_else(|| "未说明原因".to_string());
            Err(format!("合并请求被拒绝：{reason}"))
        }
        other => Err(format!(
            "合并请求返回了未知状态：{}",
            other.unwrap_or("<missing>")
        )),
    }
}

/// 取消合并请求。仅在线可用。
pub fn cancel_merge(workdir: &Path, card_id: &str) -> Result<String, String> {
    let value = merge_query(workdir, "merge_cancel", json!({ "card_id": card_id }))?;
    match value.get("status").and_then(Value::as_str) {
        Some(status) if !status.is_empty() => Ok(format!("已取消合并请求（{status}）")),
        _ => Ok("已取消合并请求".to_string()),
    }
}

/// 恢复一条 `uncertain` 的合并锁。仅在线可用。
pub fn recover_merge(
    workdir: &Path,
    card_id: &str,
    action_id: &str,
    target_state: Option<&str>,
) -> Result<String, String> {
    let params = json!({
        "card_id": card_id,
        "action_id": action_id,
        "target_state": target_state,
    });
    let value = merge_query(workdir, "merge_recover", params)?;
    match value.get("card_state").and_then(Value::as_str) {
        Some(state) => Ok(format!("已恢复合并锁，卡片状态：{state}")),
        None => Ok("已恢复合并锁".to_string()),
    }
}

// -- 在线读 ---------------------------------------------------------------

/// `board/list` 应答 → 卡片视图。缺少 `cards` 数组时给出 `parse_warning`。
fn parse_online_cards(value: &Value) -> (Vec<KanbanCardView>, Option<String>) {
    let Some(entries) = value.get("cards").and_then(Value::as_array) else {
        return (
            Vec::new(),
            Some("board/list 应答缺少 `cards` 数组".to_string()),
        );
    };
    let mut cards = Vec::with_capacity(entries.len());
    for entry in entries {
        // 线上应答已由 `board.visible()` 过滤归档卡，但字段若出现仍要尊重它。
        if entry.get("archived").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = non_empty(entry.get("id").and_then(Value::as_str)) else {
            continue;
        };
        let spec_path = non_empty(entry.get("spec_path").and_then(Value::as_str));
        let state = entry
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind = if entry.get("kind").and_then(Value::as_str) == Some("merge") {
            "merge".to_string()
        } else {
            "implementation".to_string()
        };
        let title = derive_title(
            entry.get("title").and_then(Value::as_str),
            spec_path.as_deref(),
            &id,
        );
        cards.push(KanbanCardView {
            title,
            column: KanbanColumn::from_state(&state),
            state,
            kind,
            spec_path,
            plan_path: non_empty(entry.get("plan_path").and_then(Value::as_str)),
            workdir: non_empty(entry.get("workdir").and_then(Value::as_str)),
            thread_id: non_empty(entry.get("thread_id").and_then(Value::as_str)),
            origin_thread_id: non_empty(entry.get("origin_thread_id").and_then(Value::as_str)),
            source_ref: non_empty(entry.get("source").and_then(Value::as_str)),
            base_ref: non_empty(entry.get("base").and_then(Value::as_str)),
            origin_card: non_empty(entry.get("origin_card").and_then(Value::as_str)),
            detail: non_empty(entry.get("detail").and_then(Value::as_str)),
            enqueued_at: non_empty(entry.get("enqueued_at").and_then(Value::as_str)),
            terminal_at: non_empty(entry.get("terminal_at").and_then(Value::as_str)),
            merge_queued_at: non_empty(entry.get("merge_queued_at").and_then(Value::as_str)),
            observed_at: non_empty(entry.get("observed_at").and_then(Value::as_str)),
            last_alive_at: non_empty(entry.get("last_alive_at").and_then(Value::as_str)),
            stale: entry.get("stale").and_then(Value::as_bool) == Some(true),
            merging: entry.get("merging").and_then(Value::as_bool) == Some(true),
            merge_queue_position: merge_queue_position(entry),
            // 旧 daemon 不带这四个字段：缺省即「没有依赖」，行为与改版前一致。
            depends_on: dependency_ids(entry.get("depends_on")),
            dependency_items: dependency_items_of(entry.get("dependency_items")),
            blocked_by: blocked_by_of(entry.get("blocked_by")),
            dependents: dependents_of(entry.get("dependents")),
            id,
        });
    }
    (cards, None)
}

/// 解析顶层合并锁。`uncertain` 才是阻塞；`pending` / `accepted` 是正常进行中。
fn parse_merge_block(value: &Value) -> Option<MergeBlockInfo> {
    if let Some(attempt) = value.get("merge_attempt").filter(|value| value.is_object()) {
        if attempt.get("phase").and_then(Value::as_str) == Some("uncertain") {
            // 解锁需要 `card_id` 坐标；缺了就退化成「没有可操作的阻塞」。
            let card_id = non_empty(attempt.get("card_id").and_then(Value::as_str))?;
            let action_id = non_empty(attempt.get("action_id").and_then(Value::as_str));
            let reason = non_empty(attempt.get("reason").and_then(Value::as_str))
                .unwrap_or_else(|| "合并结果不确定，需要人工确认".to_string());
            return Some(MergeBlockInfo {
                card_id,
                action_id,
                reason,
                phase: Some("uncertain".to_string()),
            });
        }
        // 正常进行中的合并（`pending` / `accepted`）不构成阻塞。
        return None;
    }
    // 记录读不出来时后端只给一句原因，没有可解锁的坐标。
    non_empty(value.get("merge_blocked_reason").and_then(Value::as_str)).map(|reason| {
        MergeBlockInfo {
            card_id: String::new(),
            action_id: None,
            reason,
            phase: None,
        }
    })
}

fn fetch_switch_online(socket: &Path, state_dir: &Path) -> (bool, String) {
    match query(socket, "board/readSwitch", &json!({}), QUERY_TIMEOUT) {
        Ok(value) => match value.get("on").and_then(Value::as_bool) {
            Some(on) => {
                let scope = value
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string();
                (on, scope)
            }
            None => read_switch_offline(state_dir),
        },
        Err(_) => read_switch_offline(state_dir),
    }
}

// -- 离线读 ---------------------------------------------------------------

fn offline_board(state_dir: &Path, reason: String) -> KanbanBoardSnapshot {
    let (switch_enabled, switch_scope) = read_switch_offline(state_dir);
    let path = state_dir.join("board.json");
    if !path.exists() {
        return KanbanBoardSnapshot {
            mode: BoardMode::EmptyNoBoard,
            switch_enabled,
            switch_scope,
            cards: Vec::new(),
            merge_block: None,
            parse_warning: None,
        };
    }
    let mut parse_warning = None;
    let cards = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Board>(&text) {
            Ok(board) => board
                .visible()
                .map(|card| card_to_view(&board, card))
                .collect(),
            Err(error) => {
                parse_warning = Some(format!("board.json 解析失败：{error}"));
                Vec::new()
            }
        },
        Err(error) => {
            parse_warning = Some(format!("board.json 读取失败：{error}"));
            Vec::new()
        }
    };
    KanbanBoardSnapshot {
        mode: BoardMode::OfflineReadOnly { reason },
        switch_enabled,
        switch_scope,
        cards,
        merge_block: None,
        parse_warning,
    }
}

fn read_switch_offline(state_dir: &Path) -> (bool, String) {
    let project = read_layer(&project_preferences_path(state_dir));
    let global = global_preferences_path().and_then(|path| read_layer(&path));
    let scope = if project.is_some() {
        "project"
    } else if global.is_some() {
        "global"
    } else {
        "default"
    };
    (resolve(global, project).is_enabled(), scope.to_string())
}

fn card_to_view(board: &Board, card: &Card) -> KanbanCardView {
    let id = card.id.0.clone();
    let spec_path = path_string(&card.spec_path);
    // 状态与种类都走 serde：与 `board/list` 的在线 JSON 同源，绝不自写 match。
    let state = enum_name(card.state);
    KanbanCardView {
        title: derive_title(card.title.as_deref(), spec_path.as_deref(), &id),
        column: KanbanColumn::from_state(&state),
        state,
        kind: enum_name(card.kind),
        spec_path,
        plan_path: path_string(&card.plan_path),
        workdir: card.workdir.as_deref().and_then(path_string),
        thread_id: non_empty(card.thread_id.as_deref()),
        origin_thread_id: non_empty(card.origin_thread_id.as_deref()),
        source_ref: non_empty(card.source_ref.as_deref()),
        base_ref: non_empty(card.base_ref.as_deref()),
        origin_card: card
            .origin_card
            .as_ref()
            .and_then(|card_id| non_empty(Some(card_id.0.as_str()))),
        detail: non_empty(card.detail.as_deref()),
        enqueued_at: Some(card.enqueued_at.to_rfc3339()),
        terminal_at: card.terminal_at.map(|at| at.to_rfc3339()),
        merge_queued_at: card.merge_queued_at.map(|at| at.to_rfc3339()),
        // 离线没有观测数据，也没有运行中的合并者。
        observed_at: None,
        last_alive_at: None,
        stale: false,
        merging: false,
        merge_queue_position: None,
        // 依赖三项都问 `Board`：已归档的前置卡不在 `visible()` 里，只有它能
        // 同时给出标题、归档标记与派生状态（spec §3.3）。
        depends_on: card.depends_on.iter().map(|id| id.0.clone()).collect(),
        dependency_items: board
            .dependency_items(card)
            .into_iter()
            .map(|item| DependencyItemView {
                id: item.id.0,
                title: item.title,
                state: item.state.map(enum_name),
                archived: item.archived,
                status: enum_name(item.status),
            })
            .collect(),
        blocked_by: board
            .blocked_by(card)
            .into_iter()
            .map(|entry| BlockedByEntryView {
                id: entry.id.0,
                title: entry.title,
                state: entry.state.map(enum_name),
                reason: enum_name(entry.reason),
            })
            .collect(),
        dependents: board
            .dependents(&card.id)
            .into_iter()
            .map(|entry| DependentEntryView {
                id: entry.id.0,
                title: entry.title,
                state: enum_name(entry.state),
            })
            .collect(),
        id,
    }
}

// -- 生命周期（start / stop） -----------------------------------------------

/// `/kanban start`：安装（若尚未安装）并拉起当前项目看板。
///
/// 两种宿主路径：
/// * 桌面端 app-server 在线（`app-server.lock` 被独占持有）→ 登记常驻请求并
///   唤醒项目 daemon，由桌面端的驱动循环推进看板；
/// * 只有 TUI 活着 → 拉起一个脱离进程组的无头宿主（`kanban-host`），TUI 退出
///   后它仍会把收尾做完。
///
/// 同步阻塞：调用方（后台线程或斜杠命令路径）负责不要放在 UI 渲染线程上。
pub fn start_project_kanban(workdir: &Path) -> Result<String, String> {
    start_project_kanban_in(
        workdir,
        yi_agent_store::paths::instance_home().as_deref(),
        is_inside_git_work_tree,
    )
}

/// [`start_project_kanban`] 的逻辑体：实例根与 git 判定都由调用方给，测试可注入。
///
/// 只做「决定 + 调用」；真实拉起进程的分支在测试里不会被走到（那属于端到端
/// 范畴），可注入的是早期返回的判定。
fn start_project_kanban_in(
    workdir: &Path,
    instance_home: Option<&Path>,
    is_git_work_tree: impl Fn(&Path) -> bool,
) -> Result<String, String> {
    if !is_git_work_tree(workdir) {
        return Err(format!(
            "当前目录不是 git 工作树，无法启动项目看板：{}",
            workdir.display()
        ));
    }

    if fetch_board(workdir).mode == BoardMode::Online
        && yi_agent_app_server::kanban_ops::is_added(workdir)
    {
        return Ok("当前项目看板已在运行".to_string());
    }

    let exe = std::env::current_exe()
        .map_err(|error| format!("无法定位 yi-agent 可执行文件：{error}"))?;
    yi_agent_app_server::kanban_ops::install_project(workdir, &exe)?;

    let desktop_online = instance_home
        .map(|home| {
            yi_agent_store::flock::is_exclusive_held(&yi_agent_store::flock::app_server_lock_path(
                home,
            ))
            .unwrap_or(false)
        })
        .unwrap_or(false);

    if desktop_online {
        if let Some(home) = instance_home {
            // 登记失败不是致命错误：桌面端的驱动循环仍会按需自愈。但**不能静默**：
            // `resident-daemons.json` 损坏或不可写时桌面端就一直不知道要驱动这个
            // 项目，用户只看到「已启动」却永远没有卡片被推进——留一条日志才有线索。
            if let Err(error) = yi_agent_store::resident::require(
                home,
                &resident_key(workdir),
                "superpowers-kanban",
            ) {
                tracing::warn!(
                    project = %workdir.display(),
                    error = %error,
                    "failed to register resident project after starting kanban"
                );
            }
        }
        yi_agent_supervisors::daemon::ensure_running(workdir)?;
        return finish_start(workdir, "当前项目看板已启动（由桌面端驱动）");
    }

    crate::kanban_host::spawn_kanban_host_detached(workdir)?;
    finish_start(workdir, "当前项目看板已启动")
}

/// 启动的最后一步：等看板 socket 应答，成功返回提示，超时给出可诊断的错误。
fn finish_start(workdir: &Path, message: &str) -> Result<String, String> {
    if wait_until_online(workdir, START_ONLINE_BUDGET) {
        return Ok(message.to_string());
    }
    Err(format!(
        "看板在 {} 秒内没有就绪：装配已完成，但 socket 仍未应答。请稍后按 r 刷新，或查看项目下的看板日志。",
        START_ONLINE_BUDGET.as_secs()
    ))
}

/// `/kanban stop`：停止当前项目看板，保留 `board.json` 与历史卡片。
pub fn stop_project_kanban(workdir: &Path) -> Result<String, String> {
    stop_project_kanban_in(workdir, yi_agent_store::paths::instance_home().as_deref())
}

/// [`stop_project_kanban`] 的逻辑体：实例根由调用方给，测试可注入。
fn stop_project_kanban_in(workdir: &Path, instance_home: Option<&Path>) -> Result<String, String> {
    use yi_agent_app_server::kanban_ops::{RemovalPlan, plan_removal, uninstall_project};

    match plan_removal(workdir, REMOVAL_PROBE_TIMEOUT) {
        RemovalPlan::RefuseNotAdded => return Err("当前项目尚未启动看板".to_string()),
        RemovalPlan::RefuseBusy(reason) => {
            return Err(format!("看板当前正忙，无法安全停止：{reason}"));
        }
        RemovalPlan::Remove { board } => uninstall_project(workdir, board.as_ref())?,
    }

    if let Some(home) = instance_home {
        // 与启动侧同理：释放失败不翻转结果（清单已删、`added.json` 已清），但要
        // 留痕，否则「resident 表里永远残留这个项目」将无从排查。
        if let Err(error) =
            yi_agent_store::resident::release(home, &resident_key(workdir), "superpowers-kanban")
        {
            tracing::warn!(
                project = %workdir.display(),
                error = %error,
                "failed to release resident project after stopping kanban"
            );
        }
    }

    // 宿主在自己的驱动循环里看到「已移除」就会退出并停掉 daemon；这里等的是
    // 那个收尾真正完成。等不到不是错误：清单已删，`added.json` 已清，下一次
    // `kanban/board` 的按需自愈不会再拉起它。
    wait_until_offline(workdir, STOP_OFFLINE_BUDGET);
    Ok("当前项目看板已停止（历史数据已保留）".to_string())
}

/// `resident-daemons.json` 里项目键的规范形态。
///
/// `resident::release` 用 `PathBuf` 精确相等匹配条目（`resident.rs:80`），而
/// `kanban-host` 写进去的是 `canonicalize()` 之后的路径。TUI 这一侧若原样传
/// `workdir`（`resolve_workdir` 不规范化，相对路径、符号链接都会保留原形），
/// 同一项目就会有两个键：写进去的删不掉（`/kanban stop` 静默失败，项目永久
/// 残留在常驻表里），桌面端也可能拿到一个相对路径、按它自己的 cwd 去解析。
///
/// 规范化失败（路径不存在等）时退回原值：宁可留下一个不一致的键，也不该让
/// 「启动/停止看板」整体失败。
fn resident_key(workdir: &Path) -> PathBuf {
    workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf())
}

/// `workdir` 是否在 git 工作树里。用 `git` 而不是 `.git` 探测：worktree、
/// 子模块目录里 `.git` 是文件不是目录，裸目录探测会误判。
fn is_inside_git_work_tree(workdir: &Path) -> bool {
    git_command()
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(workdir)
        .output()
        .is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "true"
        })
}

/// 轮询到看板在线，超出预算返回 `false`。
fn wait_until_online(workdir: &Path, budget: Duration) -> bool {
    poll_board_mode(workdir, budget, |mode| *mode == BoardMode::Online)
}

/// 轮询到看板不再在线，超出预算返回 `false`。
fn wait_until_offline(workdir: &Path, budget: Duration) -> bool {
    poll_board_mode(workdir, budget, |mode| *mode != BoardMode::Online)
}

fn poll_board_mode(workdir: &Path, budget: Duration, done: impl Fn(&BoardMode) -> bool) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if done(&fetch_board(workdir).mode) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(BOARD_POLL_INTERVAL);
    }
}

// -- 写操作 ---------------------------------------------------------------

fn merge_query(workdir: &Path, method: &str, params: Value) -> Result<Value, String> {
    let state_dir = state_dir_for(workdir);
    let socket =
        socket_path(&state_dir).map_err(|error| format!("无法解析看板 socket：{error}"))?;
    match query(&socket, method, &params, QUERY_TIMEOUT) {
        Ok(value) => Ok(value),
        Err(QueryError::Connect { .. }) => Err(OFFLINE_MERGE_ERROR.to_string()),
        Err(error) => Err(format!("看板操作失败：{error}")),
    }
}

fn write_switch_offline(state_dir: &Path, enabled: bool, message: &str) -> Result<String, String> {
    let path = project_preferences_path(state_dir);
    let value = if enabled {
        SwitchValue::Enabled
    } else {
        SwitchValue::Disabled
    };
    write_layer(&path, value).map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    Ok(message.to_string())
}

// -- 归一化工具 -----------------------------------------------------------

/// 非空（trim 后）字符串才有意义；空白与错类型一律当成「没给」。
fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn path_string(path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        None
    } else {
        Some(path.to_string_lossy().into_owned())
    }
}

/// 标题回落：看板给的 `title` → `spec_path` 的文件名 → 卡片 id。
fn derive_title(title: Option<&str>, spec_path: Option<&str>, id: &str) -> String {
    if let Some(title) = non_empty(title) {
        return title;
    }
    if let Some(name) = non_empty(spec_path)
        .as_deref()
        .and_then(|spec_path| Path::new(spec_path).file_name())
        .and_then(|name| name.to_str())
    {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    id.to_string()
}

/// 用 serde 的 snake_case 名字，保证离线与在线字符串不可能漂移。
fn enum_name<T: serde::Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// `depends_on` 数组 → id 列表。缺字段 / 非数组一律为空；空串丢弃。
fn dependency_ids(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| non_empty(item.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

/// 依赖状态只认五个契约值：认不出的条目**丢掉**而不是补默认值。
///
/// 补一个 `"waiting"` 出去会把一张状态未知的卡说成「在等它」，比少显示一条
/// 更误导；桌面端 `toCards` 用的是同一条规矩。
fn dependency_status(value: Option<&Value>) -> Option<String> {
    const STATUSES: [&str; 5] = ["satisfied", "waiting", "failed", "cancelled", "missing"];
    let status = non_empty(value?.as_str())?;
    STATUSES
        .iter()
        .find(|known| **known == status)
        .map(|known| (*known).to_string())
}

/// 未满足原因只认四个契约值（`satisfied` 不在其中）。
fn blocked_reason(value: Option<&Value>) -> Option<String> {
    const REASONS: [&str; 4] = ["waiting", "failed", "cancelled", "missing"];
    let reason = non_empty(value?.as_str())?;
    REASONS
        .iter()
        .find(|known| **known == reason)
        .map(|known| (*known).to_string())
}

/// 前置卡的 `state` 可以是 `null`（已被 `purge`）。
fn nullable_state_of(value: Option<&Value>) -> Option<String> {
    non_empty(value.and_then(Value::as_str))
}

fn dependency_items_of(value: Option<&Value>) -> Vec<DependencyItemView> {
    let Some(entries) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let Some(id) = non_empty(object.get("id").and_then(Value::as_str)) else {
            continue;
        };
        // 缺 status 的条目整条丢掉：见 `dependency_status` 的取舍说明。
        let Some(status) = dependency_status(object.get("status")) else {
            continue;
        };
        items.push(DependencyItemView {
            title: non_empty(object.get("title").and_then(Value::as_str))
                .unwrap_or_else(|| id.clone()),
            state: nullable_state_of(object.get("state")),
            archived: object.get("archived").and_then(Value::as_bool) == Some(true),
            status,
            id,
        });
    }
    items
}

fn blocked_by_of(value: Option<&Value>) -> Vec<BlockedByEntryView> {
    let Some(entries) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let Some(id) = non_empty(object.get("id").and_then(Value::as_str)) else {
            continue;
        };
        let Some(reason) = blocked_reason(object.get("reason")) else {
            continue;
        };
        out.push(BlockedByEntryView {
            title: non_empty(object.get("title").and_then(Value::as_str))
                .unwrap_or_else(|| id.clone()),
            state: nullable_state_of(object.get("state")),
            reason,
            id,
        });
    }
    out
}

fn dependents_of(value: Option<&Value>) -> Vec<DependentEntryView> {
    let Some(entries) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let Some(id) = non_empty(object.get("id").and_then(Value::as_str)) else {
            continue;
        };
        out.push(DependentEntryView {
            title: non_empty(object.get("title").and_then(Value::as_str))
                .unwrap_or_else(|| id.clone()),
            state: object
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            id,
        });
    }
    out
}

/// 队列名次只认正整数：`null` 表示不在队列，0 / 负数都算契约漂移。
fn merge_queue_position(entry: &Value) -> Option<usize> {
    entry
        .get("merge_queue_position")
        .and_then(Value::as_u64)
        .filter(|position| *position >= 1)
        .and_then(|position| usize::try_from(position).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::{BufRead, BufReader, Write};
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(unix)]
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use yi_agent_kanban_core::board::Board;
    use yi_agent_kanban_core::card::{CardId, CardState};
    #[cfg(unix)]
    use yi_agent_kanban_ipc::server::socket_path;

    // -- helpers -----------------------------------------------------------

    /// 起一个「每次连接答一条」的假插件服务端。返回 socket 路径与收到的请求。
    ///
    /// `expected` 是预期连接数：服务端只处理这么多条，避免测试结束时线程
    /// 永久阻塞在 `accept` 上。
    #[cfg(unix)]
    fn serve(
        state_dir: &Path,
        expected: usize,
        reply: impl Fn(&str, &Value) -> Value + Send + 'static,
    ) -> (PathBuf, Arc<Mutex<Vec<Value>>>) {
        let socket = socket_path(state_dir).expect("socket path");
        std::fs::create_dir_all(socket.parent().expect("socket parent")).expect("state dir");
        let listener = UnixListener::bind(&socket).expect("bind");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        std::thread::spawn(move || {
            for _ in 0..expected {
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    break;
                }
                let request: Value = serde_json::from_str(&line).expect("request json");
                captured.lock().expect("lock").push(request.clone());
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                let value = reply(method, &params);
                let frame = json!({"type": "plugin.result", "value": value});
                let mut bytes = serde_json::to_vec(&frame).expect("encode");
                bytes.push(b'\n');
                let mut stream = stream;
                let _ = stream.write_all(&bytes);
            }
        });
        (socket, seen)
    }

    #[cfg(unix)]
    fn card(id: &str, state: &str, enqueued_at: &str) -> Value {
        json!({
            "id": id,
            "state": state,
            "spec_path": format!("/proj/{id}.spec.md"),
            "plan_path": format!("/proj/{id}.plan.md"),
            "enqueued_at": enqueued_at,
        })
    }

    #[cfg(unix)]
    fn done_card(id: &str, terminal_at: Option<&str>, enqueued_at: &str) -> Value {
        let mut value = card(id, "done", enqueued_at);
        value["terminal_at"] = json!(terminal_at);
        value
    }

    #[cfg(unix)]
    fn wait_for_requests(seen: &Arc<Mutex<Vec<Value>>>, count: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while seen.lock().expect("lock").len() < count {
            assert!(
                std::time::Instant::now() < deadline,
                "server did not receive {count} requests"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    // -- tests -------------------------------------------------------------

    #[test]
    fn column_mapping_matches_desktop_rules() {
        assert_eq!(KanbanColumn::from_state("pre_queued"), KanbanColumn::Queued);
        assert_eq!(KanbanColumn::from_state("queued"), KanbanColumn::Queued);
        assert_eq!(KanbanColumn::from_state("running"), KanbanColumn::Doing);
        assert_eq!(
            KanbanColumn::from_state("merge_queued"),
            KanbanColumn::Doing
        );
        assert_eq!(
            KanbanColumn::from_state("needs_you"),
            KanbanColumn::NeedDecision
        );
        assert_eq!(
            KanbanColumn::from_state("awaiting_merge"),
            KanbanColumn::NeedDecision
        );
        assert_eq!(KanbanColumn::from_state("done"), KanbanColumn::Done);
        assert_eq!(KanbanColumn::from_state("failed"), KanbanColumn::Done);
        assert_eq!(KanbanColumn::from_state("cancelled"), KanbanColumn::Done);
        // 未知状态兜底到「进行中」。
        assert_eq!(
            KanbanColumn::from_state("brand_new_state"),
            KanbanColumn::Doing
        );
        assert_eq!(KanbanColumn::from_state(""), KanbanColumn::Doing);

        assert_eq!(KanbanColumn::ALL.len(), 4);
        assert_eq!(KanbanColumn::Queued.title(), "排队中");
        assert_eq!(KanbanColumn::Doing.title(), "进行中");
        assert_eq!(KanbanColumn::NeedDecision.title(), "待处理");
        assert_eq!(KanbanColumn::Done.title(), "已完成");
    }

    #[test]
    #[cfg(unix)]
    fn fetch_board_reads_online_socket_and_sorts_done_newest_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);

        let cards = vec![
            // 在线已归档卡：必须被过滤。
            {
                let mut archived = done_card(
                    "archived-1",
                    Some("2026-11-09T00:00:00+08:00"),
                    "2026-11-01T00:00:00+08:00",
                );
                archived["archived"] = json!(true);
                archived
            },
            done_card(
                "done-a",
                Some("2026-11-01T00:00:00+08:00"),
                "2026-10-30T00:00:00+08:00",
            ),
            done_card(
                "done-b",
                Some("2026-11-03T00:00:00+08:00"),
                "2026-10-30T00:00:00+08:00",
            ),
            // 没有 terminal_at：排序要回退到 enqueued_at，且它是最近完成的。
            done_card("done-c", None, "2026-11-05T00:00:00+08:00"),
            card("run-1", "running", "2026-11-02T00:00:00+08:00"),
            card("needs-1", "needs_you", "2026-11-02T00:00:00+08:00"),
            card("mergeq-1", "merge_queued", "2026-11-02T00:00:00+08:00"),
            card("weird-1", "brand_new_state", "2026-11-02T00:00:00+08:00"),
            card("q-1", "queued", "2026-11-02T00:00:00+08:00"),
            card("pre-1", "pre_queued", "2026-11-02T00:00:00+08:00"),
            card("fail-1", "failed", "2026-10-01T00:00:00+08:00"),
            card("cancel-1", "cancelled", "2026-10-01T00:00:00+08:00"),
        ];

        let board = json!({
            "cards": cards,
            "merge_attempt": {
                "action_id": "act-1",
                "card_id": "done-a",
                "thread_id": "thread-1",
                "phase": "uncertain",
                "reason": "merge outcome unknown",
            },
            "merge_blocked_reason": null,
        });

        let _ = serve(&state_dir, 2, move |method, _params| match method {
            "board/list" => board.clone(),
            "board/readSwitch" => json!({"on": true, "source": "project"}),
            other => panic!("unexpected method: {other}"),
        });

        let snapshot = fetch_board(workdir);

        assert_eq!(snapshot.mode, BoardMode::Online);
        assert!(snapshot.switch_enabled);
        assert_eq!(snapshot.switch_scope, "project");
        assert!(snapshot.parse_warning.is_none());

        // 归档卡被过滤。
        assert!(snapshot.find_card("archived-1").is_none());
        assert_eq!(snapshot.cards.len(), 11);

        // Done 列：done-c（回退 enqueued_at 最新）> done-b > done-a > failed > cancelled。
        let done = snapshot.cards_in(KanbanColumn::Done, true);
        assert_eq!(
            done.iter().map(|card| card.id.as_str()).collect::<Vec<_>>(),
            vec!["done-c", "done-b", "done-a", "fail-1", "cancel-1"]
        );
        assert_eq!(snapshot.total_in(KanbanColumn::Done), 5);
        assert_eq!(snapshot.hidden_done_count(true), 0);

        // 列归属。
        let doing: Vec<&str> = snapshot
            .cards_in(KanbanColumn::Doing, true)
            .iter()
            .map(|card| card.id.as_str())
            .collect();
        assert_eq!(doing, vec!["run-1", "mergeq-1", "weird-1"]);
        assert_eq!(
            snapshot
                .cards_in(KanbanColumn::NeedDecision, true)
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>(),
            vec!["needs-1"]
        );

        // 字段归一化的代表性断言（含后续任务会读取的观测字段）。
        let run = snapshot.find_card("run-1").expect("run-1");
        assert_eq!(run.column, KanbanColumn::Doing);
        assert_eq!(run.title, "run-1.spec.md");
        assert_eq!(run.spec_path.as_deref(), Some("/proj/run-1.spec.md"));
        assert_eq!(run.plan_path.as_deref(), Some("/proj/run-1.plan.md"));
        assert_eq!(
            run.enqueued_at.as_deref(),
            Some("2026-11-02T00:00:00+08:00")
        );
        assert_eq!(run.observed_at, None);
        assert_eq!(run.last_alive_at, None);
        assert!(!run.stale);
        assert!(!run.merging);
        assert_eq!(run.merge_queue_position, None);
        assert_eq!(run.origin_thread_id, None);
        assert_eq!(run.source_ref, None);
        assert_eq!(run.base_ref, None);
        assert_eq!(run.origin_card, None);
        assert_eq!(run.detail, None);
        assert_eq!(run.kind, "implementation");

        // 合并锁。
        let block = snapshot.merge_block.expect("merge block");
        assert_eq!(block.card_id, "done-a");
        assert_eq!(block.action_id.as_deref(), Some("act-1"));
        assert_eq!(block.phase.as_deref(), Some("uncertain"));
        assert_eq!(block.reason, "merge outcome unknown");
    }

    #[test]
    fn fetch_board_falls_back_to_offline_board_json_without_mutating_preferences() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        std::fs::create_dir_all(&state_dir).expect("state dir");

        let mut board = Board::new();
        board.enqueue_prequeued(
            CardId::new("pre-1"),
            "预排队卡".to_string(),
            None,
            chrono::Local::now(),
        );
        board.enqueue(
            CardId::new("q-1"),
            PathBuf::from("/proj/q.spec.md"),
            PathBuf::from("/proj/q.plan.md"),
            chrono::Local::now(),
        );
        let text = serde_json::to_string(&board).expect("encode board");
        std::fs::write(state_dir.join("board.json"), text).expect("write board");

        let snapshot = fetch_board(workdir);

        assert!(matches!(snapshot.mode, BoardMode::OfflineReadOnly { .. }));
        assert_eq!(snapshot.cards.len(), 2);
        // 状态名走 serde，与在线 JSON 同源。
        let pre = snapshot.find_card("pre-1").expect("pre-1");
        assert_eq!(pre.state, "pre_queued");
        assert_eq!(pre.column, KanbanColumn::Queued);
        assert_eq!(pre.title, "预排队卡");
        let q = snapshot.find_card("q-1").expect("q-1");
        assert_eq!(q.state, "queued");
        assert_eq!(q.title, "q.spec.md");
        assert_eq!(q.spec_path.as_deref(), Some("/proj/q.spec.md"));

        // 只读：不得创建项目偏好文件。
        assert!(
            !workdir.join(".yi-agent/preferences.json").exists(),
            "fetch_board must not create preferences.json"
        );
    }

    #[test]
    fn fetch_board_returns_empty_no_board_when_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();

        let snapshot = fetch_board(workdir);

        assert_eq!(snapshot.mode, BoardMode::EmptyNoBoard);
        assert!(snapshot.cards.is_empty());
        assert!(snapshot.parse_warning.is_none());
        // 只读：连 `.yi-agent/` 都不应出现。
        assert!(
            !workdir.join(".yi-agent").exists(),
            "fetch_board must not create .yi-agent"
        );
    }

    #[test]
    fn fetch_board_handles_corrupt_board_json_safely() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        std::fs::create_dir_all(&state_dir).expect("state dir");
        std::fs::write(state_dir.join("board.json"), "{ this is not json").expect("write board");

        let snapshot = fetch_board(workdir);

        assert!(matches!(snapshot.mode, BoardMode::OfflineReadOnly { .. }));
        assert!(snapshot.cards.is_empty());
        assert!(snapshot.parse_warning.is_some());
    }

    /// 可恢复性只有一处判定：离线时即使记录完整也不可恢复，确保「能否按 R」
    /// 与「横幅是否提示按 R」不会因为两份手抄的条件而走散。
    #[test]
    fn recoverable_merge_block_requires_online_and_a_complete_record() {
        fn snapshot(
            mode: &BoardMode,
            card_id: &str,
            action_id: Option<&str>,
        ) -> KanbanBoardSnapshot {
            KanbanBoardSnapshot {
                mode: mode.clone(),
                switch_enabled: true,
                switch_scope: "project".to_string(),
                cards: Vec::new(),
                merge_block: Some(MergeBlockInfo {
                    card_id: card_id.to_string(),
                    action_id: action_id.map(str::to_string),
                    reason: "合并结果不确定".to_string(),
                    phase: Some("uncertain".to_string()),
                }),
                parse_warning: None,
            }
        }

        let online = BoardMode::Online;
        let offline = BoardMode::OfflineReadOnly {
            reason: "看板服务未连接".to_string(),
        };

        assert_eq!(
            snapshot(&online, "card-1", Some("act-1")).recoverable_merge_block(),
            Some(("card-1", "act-1")),
            "online + complete record is recoverable"
        );
        assert_eq!(
            snapshot(&offline, "card-1", Some("act-1")).recoverable_merge_block(),
            None,
            "offline is never recoverable, even with a complete record"
        );
        assert_eq!(
            snapshot(&online, "", Some("act-1")).recoverable_merge_block(),
            None,
            "an empty card_id is not recoverable"
        );
        assert_eq!(
            snapshot(&online, "card-1", None).recoverable_merge_block(),
            None,
            "a missing action_id is not recoverable"
        );

        // 没有合并锁时也返回 None，而不是 panic。
        let mut no_block = snapshot(&online, "card-1", Some("act-1"));
        no_block.merge_block = None;
        assert_eq!(no_block.recoverable_merge_block(), None);
    }

    #[test]
    fn offline_merge_commands_return_clear_error_and_switch_writes_project_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();

        for result in [
            request_merge(workdir, "card-1"),
            cancel_merge(workdir, "card-1"),
            recover_merge(workdir, "card-1", "act-1", Some("done")),
        ] {
            let error = result.expect_err("offline merge must fail");
            assert!(
                error.contains("看板服务未运行"),
                "unexpected error: {error}"
            );
        }
        // 上述只读失败不应创建任何目录。
        assert!(!workdir.join(".yi-agent").exists());

        let message = set_project_switch(workdir, false).expect("switch writes offline");
        assert!(!message.is_empty());
        let prefs = workdir.join(".yi-agent/preferences.json");
        assert!(prefs.exists(), "switch must write project preferences");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&prefs).expect("read prefs"))
                .expect("prefs json");
        assert_eq!(value["superpowers_kanban"], json!(false));
    }

    #[test]
    #[cfg(unix)]
    fn online_write_commands_send_expected_plugin_query_frames() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);

        let (_, seen) = serve(&state_dir, 4, |method, params| match method {
            "board/writeSwitch" => json!({"on": params["on"]}),
            "merge_request" => json!({"status": "queued", "position": 2}),
            "merge_cancel" => json!({"status": "cancelled"}),
            "merge_recover" => json!({
                "status": "recovered",
                "card_id": params["card_id"],
                "action_id": params["action_id"],
                "card_state": "done",
            }),
            other => panic!("unexpected method: {other}"),
        });

        set_project_switch(workdir, false).expect("switch online");
        let queued = request_merge(workdir, "card-1").expect("merge request");
        assert!(
            queued.contains("第 3 位"),
            "wire position 2 (two cards ahead) must display as 第 3 位: {queued}"
        );
        cancel_merge(workdir, "card-1").expect("merge cancel");
        recover_merge(workdir, "card-1", "act-1", Some("done")).expect("merge recover");

        wait_for_requests(&seen, 4);
        let requests = seen.lock().expect("lock").clone();
        assert_eq!(requests.len(), 4);

        for request in &requests {
            assert_eq!(request["type"], json!("plugin.query"));
        }

        assert_eq!(requests[0]["method"], json!("board/writeSwitch"));
        assert_eq!(requests[0]["params"], json!({"on": false}));

        assert_eq!(requests[1]["method"], json!("merge_request"));
        assert_eq!(requests[1]["params"], json!({"card_id": "card-1"}));

        assert_eq!(requests[2]["method"], json!("merge_cancel"));
        assert_eq!(requests[2]["params"], json!({"card_id": "card-1"}));

        assert_eq!(requests[3]["method"], json!("merge_recover"));
        assert_eq!(
            requests[3]["params"],
            json!({"card_id": "card-1", "action_id": "act-1", "target_state": "done"})
        );
    }

    /// 队首必须是「第 1 位」，不是线上 0-based 的「第 0 位」。
    #[test]
    #[cfg(unix)]
    fn request_merge_displays_the_queue_head_as_first_position() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);

        let (_, _) = serve(&state_dir, 1, |method, _| match method {
            "merge_request" => json!({"status": "queued", "position": 0}),
            other => panic!("unexpected method: {other}"),
        });

        let queued = request_merge(workdir, "card-1").expect("merge request");
        assert!(
            queued.contains("第 1 位"),
            "wire position 0 (queue head) must display as 第 1 位: {queued}"
        );
        assert!(
            !queued.contains("第 0 位"),
            "a 0-based wire value must never reach the user: {queued}"
        );
    }

    /// 深项目路径下算不出 socket 时，开关仍要能离线写进项目偏好。
    ///
    /// 真实的 `SocketPathError` 需要 `$TMPDIR` 本身深到回退也超长；造它只能靠
    /// 改进程全局环境变量，在并行测试里不安全，所以在逻辑入口直接注入那个
    /// `Err`（`set_project_switch_at` 的参数就是为此开的）。被测分支与真实
    /// 深路径撞上的是同一条 `Err(_)` 臂。
    #[test]
    fn set_project_switch_writes_offline_when_socket_path_cannot_resolve() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        let unresolved = Err(yi_agent_kanban_ipc::socket::SocketPathError {
            path: "/deep/nowhere/superpowers-kanban.sock".to_string(),
            limit: 103,
        });

        let message = set_project_switch_at(&state_dir, unresolved, false, "项目看板已关闭")
            .expect("switch writes offline");
        assert!(!message.is_empty());

        let prefs = workdir.join(".yi-agent/preferences.json");
        assert!(
            prefs.exists(),
            "the switch must still land in the project preferences file"
        );
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&prefs).expect("read prefs"))
                .expect("prefs json");
        assert_eq!(value["superpowers_kanban"], json!(false));
    }

    // -- 依赖字段（spec §3.3） --------------------------------------------

    /// 在线应答里的四个依赖字段逐条归一化；认不出形状的条目丢弃而不是猜。
    #[test]
    #[cfg(unix)]
    fn online_snapshot_parses_dependency_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);

        let board = json!({
            "cards": [{
                "id": "target",
                "state": "queued",
                "spec_path": "/proj/target.spec.md",
                "enqueued_at": "2026-12-01T00:00:00+08:00",
                "depends_on": ["dep-a", "dep-b"],
                "dependency_items": [
                    {
                        "id": "dep-a",
                        "title": "前置 A",
                        "state": "running",
                        "archived": false,
                        "status": "waiting",
                    },
                    {
                        "id": "dep-b",
                        "title": "前置 B",
                        "state": "done",
                        "archived": true,
                        "status": "satisfied",
                    },
                    // 缺 status：整条丢弃。
                    {"id": "dep-c", "title": "坏条目", "state": "queued"},
                    // 缺 id：整条丢弃。
                    {"title": "无 id", "status": "waiting"},
                ],
                "blocked_by": [{
                    "id": "dep-a",
                    "title": "前置 A",
                    "state": "running",
                    "reason": "waiting",
                }],
                "dependents": [{"id": "down-1", "title": "下游 1", "state": "queued"}],
            }],
        });
        let _ = serve(&state_dir, 2, move |method, _params| match method {
            "board/list" => board.clone(),
            "board/readSwitch" => json!({"on": true, "source": "project"}),
            other => panic!("unexpected method: {other}"),
        });

        let snapshot = fetch_board(workdir);
        let card = snapshot.find_card("target").expect("target");

        assert_eq!(
            card.depends_on,
            vec!["dep-a".to_string(), "dep-b".to_string()]
        );

        assert_eq!(
            card.dependency_items.len(),
            2,
            "{:?}",
            card.dependency_items
        );
        let first = &card.dependency_items[0];
        assert_eq!(first.id, "dep-a");
        assert_eq!(first.title, "前置 A");
        assert_eq!(first.state.as_deref(), Some("running"));
        assert!(!first.archived);
        assert_eq!(first.status, "waiting");
        let second = &card.dependency_items[1];
        assert_eq!(second.state.as_deref(), Some("done"));
        assert!(second.archived);
        assert_eq!(second.status, "satisfied");

        assert_eq!(card.blocked_by.len(), 1);
        assert_eq!(card.blocked_by[0].reason, "waiting");
        assert_eq!(card.blocked_by[0].state.as_deref(), Some("running"));

        assert_eq!(card.dependents.len(), 1);
        assert_eq!(card.dependents[0].id, "down-1");
        assert_eq!(card.dependents[0].title, "下游 1");
        assert_eq!(card.dependents[0].state, "queued");
    }

    /// 旧 daemon 的应答没有这四个字段：一律回落为空，渲染与改版前完全一致。
    #[test]
    #[cfg(unix)]
    fn online_snapshot_without_dependency_fields_defaults_to_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);

        let board = json!({
            "cards": [card("old-1", "queued", "2026-12-01T00:00:00+08:00")],
        });
        let _ = serve(&state_dir, 2, move |method, _params| match method {
            "board/list" => board.clone(),
            "board/readSwitch" => json!({"on": true, "source": "project"}),
            other => panic!("unexpected method: {other}"),
        });

        let snapshot = fetch_board(workdir);
        let card = snapshot.find_card("old-1").expect("old-1");
        assert!(card.depends_on.is_empty());
        assert!(card.dependency_items.is_empty());
        assert!(card.blocked_by.is_empty());
        assert!(card.dependents.is_empty());
    }

    /// 离线路径必须问 `Board`，不能从可见卡里自己拼：已归档的 `Done` 前置卡
    /// 不在 `visible()` 里，却仍要解析出标题与 `satisfied`。
    #[test]
    fn offline_snapshot_resolves_dependency_fields_through_the_board() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        std::fs::create_dir_all(&state_dir).expect("state dir");

        let now = chrono::Local::now();
        let mut board = Board::new();
        for id in ["dep-done", "dep-fail", "dep-wait", "target", "down-1"] {
            board.enqueue(
                CardId::new(id),
                PathBuf::from(format!("/proj/{id}.spec.md")),
                PathBuf::from(format!("/proj/{id}.plan.md")),
                now,
            );
        }
        // dep-done: 跑完并归档 → 已满足，但不在板面上。
        board.claim_next_launch();
        board
            .transition(&CardId::new("dep-done"), CardState::Done)
            .unwrap();
        board.archive(&CardId::new("dep-done")).unwrap();
        // dep-fail: 异常前置。
        board
            .transition(&CardId::new("dep-fail"), CardState::Failed)
            .unwrap();
        // target 同时依赖三者；down-1 依赖 target。
        board
            .set_depends_on(
                &CardId::new("target"),
                vec![
                    CardId::new("dep-done"),
                    CardId::new("dep-fail"),
                    CardId::new("dep-wait"),
                ],
            )
            .unwrap();
        board
            .set_depends_on(&CardId::new("down-1"), vec![CardId::new("target")])
            .unwrap();

        std::fs::write(
            state_dir.join("board.json"),
            serde_json::to_string(&board).expect("encode board"),
        )
        .expect("write board");

        let snapshot = fetch_board(workdir);
        assert!(matches!(snapshot.mode, BoardMode::OfflineReadOnly { .. }));
        // 归档卡不展示。
        assert!(snapshot.find_card("dep-done").is_none());

        let target = snapshot.find_card("target").expect("target");
        assert_eq!(target.state, "queued");
        assert_eq!(target.depends_on.len(), 3);

        let items = &target.dependency_items;
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "dep-done");
        // 标题与状态都从 Board 解析，不是 id 占位。
        assert_eq!(items[0].title, "dep-done.spec.md");
        assert_eq!(items[0].state.as_deref(), Some("done"));
        assert!(items[0].archived, "归档标记必须来自 Board");
        assert_eq!(items[0].status, "satisfied");

        assert_eq!(items[1].status, "failed");
        assert!(!items[1].archived);
        assert_eq!(items[2].status, "waiting");

        // 未满足项只有后两条：`blocked_by` 由 Board 过滤。
        let blocked: Vec<&str> = target
            .blocked_by
            .iter()
            .map(|e| e.reason.as_str())
            .collect();
        assert_eq!(blocked, vec!["failed", "waiting"]);
        assert_eq!(target.blocked_by[0].id, "dep-fail");

        // 下游：target 的 down-1。
        assert_eq!(target.dependents.len(), 1);
        assert_eq!(target.dependents[0].id, "down-1");
        assert_eq!(target.dependents[0].state, "queued");
        assert_eq!(target.dependents[0].title, "down-1.spec.md");

        // dep-wait 有一个下游（target），自身没有前置。
        let wait = snapshot.find_card("dep-wait").expect("dep-wait");
        assert!(wait.dependency_items.is_empty());
        assert!(wait.blocked_by.is_empty());
        assert_eq!(wait.dependents.len(), 1);
        assert_eq!(wait.dependents[0].id, "target");
    }

    /// 前置卡被 `purge` 后板面上没有它：`state` 为 `None`、状态为 `missing`，
    /// 下游必须亮红灯而不是静默当作已满足。
    #[test]
    fn offline_snapshot_marks_purged_dependency_as_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        std::fs::create_dir_all(&state_dir).expect("state dir");

        let now = chrono::Local::now();
        let mut board = Board::new();
        board.enqueue(
            CardId::new("gone"),
            PathBuf::from("/proj/gone.spec.md"),
            PathBuf::from("/proj/gone.plan.md"),
            now,
        );
        board.enqueue(
            CardId::new("target"),
            PathBuf::from("/proj/target.spec.md"),
            PathBuf::from("/proj/target.plan.md"),
            now,
        );
        board
            .transition(&CardId::new("gone"), CardState::Cancelled)
            .unwrap();
        board.archive(&CardId::new("gone")).unwrap();
        board
            .set_depends_on(&CardId::new("target"), vec![CardId::new("gone")])
            .unwrap();
        board.purge(&CardId::new("gone")).unwrap();

        std::fs::write(
            state_dir.join("board.json"),
            serde_json::to_string(&board).expect("encode board"),
        )
        .expect("write board");

        let target = fetch_board(workdir)
            .find_card("target")
            .cloned()
            .expect("target");
        assert_eq!(target.dependency_items.len(), 1);
        let item = &target.dependency_items[0];
        assert_eq!(item.id, "gone");
        assert_eq!(item.state, None);
        assert!(!item.archived);
        assert_eq!(item.status, "missing");
        assert_eq!(target.blocked_by.len(), 1);
        assert_eq!(target.blocked_by[0].reason, "missing");
    }

    /// 启动的前置条件：不是 git 工作树就直接拒绝，绝不装配清单、绝不拉进程。
    #[test]
    fn start_project_kanban_rejects_non_git_workdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 注入一个恒假的 git 判定：钉死「拒绝发生装配之前」，同时不依赖
        // tempdir 是否恰好落在某个 git 仓库里。
        let error = start_project_kanban_in(dir.path(), None, |_| false).expect_err("must reject");
        assert!(
            error.contains("不是 git 工作树"),
            "unexpected error: {error}"
        );
        // 拒绝必须发生在装配之前：不留任何 `added.json` / 监督清单。
        assert!(!yi_agent_app_server::kanban_ops::is_added(dir.path()));
    }

    /// 已经在跑（在线 + 已添加）时启动是幂等的：直接返回「已在运行」，
    /// 不重新安装、不拉任何进程。
    #[test]
    #[cfg(unix)]
    fn start_project_kanban_reports_already_running() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path();
        let state_dir = state_dir_for(workdir);
        std::fs::create_dir_all(&state_dir).expect("state dir");
        std::fs::write(state_dir.join("added.json"), r#"{"switch_at_add":true}"#)
            .expect("added.json");
        // 在线由假服务端应答 `board/list` / `board/readSwitch` 决定。
        // 两次 `fetch_board`（本测试断言一次 + 函数内部一次），每次两条查询。
        let _ = serve(&state_dir, 4, |method, _params| match method {
            "board/list" => json!({"cards": []}),
            "board/readSwitch" => json!({"on": true, "source": "project"}),
            other => panic!("unexpected method: {other}"),
        });
        assert_eq!(fetch_board(workdir).mode, BoardMode::Online);
        assert!(yi_agent_app_server::kanban_ops::is_added(workdir));

        // git 判定恒真：这条测试要的是「在线 + 已添加」的提前返回分支。
        let message = start_project_kanban_in(workdir, None, |_| true).expect("already running");
        assert_eq!(message, "当前项目看板已在运行");

        // 幂等：没有把 `added.json` 覆盖成别的、也没有留下未决状态。
        assert!(yi_agent_app_server::kanban_ops::is_added(workdir));
    }

    /// `stop`：没添加过看板时给出明确提示，不删任何东西。
    #[test]
    fn stop_project_kanban_refuses_when_not_added() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error =
            stop_project_kanban_in(dir.path(), None).expect_err("must refuse when not added");
        assert_eq!(error, "当前项目尚未启动看板");
    }

    /// `stop`：已添加但看板没在跑（`NotRunning`）时正常移除记录，并释放登记。
    #[test]
    fn stop_project_kanban_uninstalls_and_releases_residency() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let state_dir = state_dir_for(&project);
        std::fs::create_dir_all(&state_dir).expect("state dir");
        std::fs::write(state_dir.join("added.json"), r#"{"switch_at_add":true}"#)
            .expect("added.json");
        assert!(yi_agent_app_server::kanban_ops::is_added(&project));
        // 登记用规范路径:这正是 `kanban-host` 写进 resident 表的形态,也是
        // `stop` 现在用来匹配的那个键(macOS 上 tempdir 的 `/var` 会规范成
        // `/private/var`,拿原样路径登记就等于造出一个删不掉的陈旧条目)。
        let registered = project.canonicalize().expect("canonicalize");
        yi_agent_store::resident::require(&home, &registered, "superpowers-kanban")
            .expect("require");
        assert!(
            yi_agent_store::resident::list(&home).contains(&registered),
            "residency must be registered before the stop"
        );

        let message = stop_project_kanban_in(&project, Some(&home)).expect("stop");
        assert_eq!(message, "当前项目看板已停止（历史数据已保留）");
        assert!(
            !yi_agent_app_server::kanban_ops::is_added(&project),
            "added.json must be removed"
        );
        assert!(
            !yi_agent_store::resident::list(&home).contains(&registered),
            "residency must be released"
        );
    }

    /// 回归:`stop` 用符号链接指向已登记项目时,必须能删掉那条登记。
    ///
    /// `kanban-host` 写进 `resident-daemons.json` 的是 `canonicalize()` 之后的
    /// 路径,而 `resolve_workdir` 不做规范化。若 `stop` 原样传 `workdir`,
    /// `resident::release` 的 `PathBuf` 精确比较就永远匹配不上——条目永久残留,
    /// 桌面端以后每次扫描都以为这个项目仍被需要。macOS 上 `/tmp -> /private/tmp`
    /// 本身就构成这种情形。
    #[test]
    #[cfg(unix)]
    fn stop_project_kanban_releases_residency_through_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let state_dir = state_dir_for(&project);
        std::fs::create_dir_all(&state_dir).expect("state dir");
        std::fs::write(state_dir.join("added.json"), r#"{"switch_at_add":true}"#)
            .expect("added.json");

        // 宿主登记的是规范化路径。
        let canonical = project.canonicalize().expect("canonicalize");
        yi_agent_store::resident::require(&home, &canonical, "superpowers-kanban")
            .expect("require");

        // 用户是经由符号链接进到这个项目的。
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&project, &link).expect("symlink");
        assert_ne!(
            link.as_path(),
            canonical.as_path(),
            "the symlink must differ from the canonical path for this test to mean anything"
        );

        let message = stop_project_kanban_in(&link, Some(&home)).expect("stop");
        assert_eq!(message, "当前项目看板已停止（历史数据已保留）");
        assert!(
            !yi_agent_store::resident::list(&home).contains(&canonical),
            "residency must be released even when stop is given a symlinked path"
        );
    }
}
