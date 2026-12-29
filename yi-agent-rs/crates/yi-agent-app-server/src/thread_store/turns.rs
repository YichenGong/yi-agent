use serde::{Deserialize, Serialize};
use yi_agent_core::Message;

use super::policy::rebuild_meta;
use super::*;
use crate::protocol::Item;

/// `thread/readItems` 向上翻页(`beforeItemId`)在未显式给 `limit` 时的默认页大小。
pub(crate) const DEFAULT_BEFORE_PAGE_LIMIT: usize = 200;

/// 任何模式下 `limit` 的硬上限:防止一次请求把整段历史经中继重发。
pub(crate) const MAX_READ_ITEMS_LIMIT: usize = 500;

/// 一次 turn 的 token 用量。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnUsage {
    pub model: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// 写入 prompt cache 的 token(Anthropic cache write);旧日志缺失按 0。
    #[serde(default)]
    pub cache_creation_input_tokens: u32,
    /// 命中 prompt cache 读取的 token;旧日志缺失按 0。
    #[serde(default)]
    pub cache_read_input_tokens: u32,
    /// 该次调用的**完整 prompt 总量**;旧日志缺失时 `None`，读侧回退
    /// `input_tokens`（与修复前的行为一致）。累计行不写（不是单次请求口径）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_total_tokens: Option<u32>,
}

/// 一个 thread 的累计用量。`u64`：长会话里 input 很容易超过 `u32` 上限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
}

impl UsageTotals {
    pub fn add_turn_usage(&mut self, usage: &TurnUsage) {
        self.input_tokens += usage.input_tokens as u64;
        self.output_tokens += usage.output_tokens as u64;
        self.cache_creation_input_tokens += usage.cache_creation_input_tokens as u64;
        self.cache_read_input_tokens += usage.cache_read_input_tokens as u64;
    }

    pub fn add(&mut self, other: &UsageTotals) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
    }

    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_creation_input_tokens == 0
            && self.cache_read_input_tokens == 0
    }
}

/// 一轮对话的耗时。与 `chrome` 展示的「本轮耗时」同口径：
/// `started_at` 为墙钟 epoch 毫秒，`duration_ms` 优先取单调时钟差（防墙钟回拨）。
///
/// 已完成轮次的记录来自 SQLite 的 `thread_turn_timings`；进行中轮次的记录由
/// 未提交 `.partial.json` 的 `turn_id` + `started_at` 合成，`completed_at` /
/// `duration_ms` 为 `None`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTimingRecord {
    pub turn_id: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

impl TurnTimingRecord {
    /// 由 `TurnLine::Turn` 的计时字段构造已完成记录。
    ///
    /// 只有 `turn_id` 非空且 `started_at` / `completed_at` / `duration_ms` 三者齐全
    /// 才返回 `Some`：`thread_turn_timings` 的这三列是 `NOT NULL`，半份计时不可落库
    /// （老日志缺字段一律 `None`）。
    pub fn from_turn_fields(
        turn_id: Option<&str>,
        started_at: Option<i64>,
        completed_at: Option<i64>,
        duration_ms: Option<u64>,
    ) -> Option<Self> {
        let turn_id = turn_id.filter(|id| !id.is_empty())?;
        Some(Self {
            turn_id: turn_id.to_string(),
            started_at: started_at?,
            completed_at: Some(completed_at?),
            duration_ms: Some(duration_ms?),
        })
    }

    /// 未提交 `.partial.json` 的进行中记录（`completed_at` / `duration_ms` 为 `None`）。
    ///
    /// 只有 `turn_id` 非空且 `started_at` 有值才合成：老 partial 没有该字段，不该
    /// 凭空造一个时间。
    pub fn in_progress(turn_id: &str, started_at: Option<i64>) -> Option<Self> {
        if turn_id.is_empty() {
            return None;
        }
        Some(Self {
            turn_id: turn_id.to_string(),
            started_at: started_at?,
            completed_at: None,
            duration_ms: None,
        })
    }
}

/// `.jsonl` 里的一行。用带 tag 的枚举,便于日后扩展其它行类型。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnLine {
    Turn {
        items: Vec<Item>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TurnUsage>,
        /// 本轮**所有** provider 调用的累加值；老日志缺失时由 `usage` 近似。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage_total: Option<TurnUsage>,
        #[serde(default)]
        messages: Vec<Message>,
        /// 回合标识；老日志缺失时 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        /// 回合开始时刻（墙钟 epoch 毫秒）；老日志缺失时 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<i64>,
        /// 回合结束时刻（墙钟 epoch 毫秒）；老日志缺失时 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed_at: Option<i64>,
        /// 回合耗时（毫秒，优先单调时钟差）；老日志缺失时 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
}

/// 进行中 turn 的 checkpoint：崩溃后据此恢复"已完成的部分"。
///
/// 写时机见 `server.rs` 的 driver：turn 开始写一次，之后每次 item finalize
/// 重写，turn 收尾（append 主 jsonl）后删除。`items` 只含已 finalize 的 item
/// （含本轮的 `UserMessage` 提问），进行中的流式文本不入内。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PartialTurn {
    pub turn_id: String,
    pub items: Vec<Item>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_total: Option<TurnUsage>,
    /// 本轮开始时刻（墙钟 epoch 毫秒）；老 checkpoint 缺失时 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
}

/// `load` 的结果:meta + 拼接后的 items + 最后一条记录的 messages/usage。
#[derive(Debug)]
pub struct LoadedThread {
    pub meta: ThreadMeta,
    pub items: Vec<Item>,
    pub messages: Vec<Message>,
    pub usage: Option<TurnUsage>,
    /// 该 thread 所有已落盘轮次的累计用量（老轮次按最后一次快照近似）。
    pub totals: UsageTotals,
    /// 末尾是否是一段崩溃残留的、未收尾的 turn（来自 `.partial.json`）。
    /// `true` 时调用方（`thread/resume`）应在回放后补发 interrupted 标记。
    pub pending_turn: bool,
    /// 该 thread 已落盘的每回合耗时（按 `started_at ASC`），外加未提交 partial
    /// 的进行中记录（若其带 `started_at`）。
    pub turn_timings: Vec<TurnTimingRecord>,
}

/// `thread/readItems` 的入参:四种分页模式互斥,优先级 `after` > `before` > `limit` > 全量。
#[derive(Debug, Clone, Default)]
pub struct ReadItemsQuery {
    pub after: Option<String>,
    pub before: Option<String>,
    pub limit: Option<usize>,
}

/// `thread/readItems` 的一页结果。
///
/// 与 `rpc/thread/content` 既有的 `ReadItemsSlice` 字段一一对应,外加 `usage` /
/// `totals`,好让 `/usage` 从 `read_items_page` 与 `load` 拿到一致的数。
#[derive(Debug)]
pub struct ReadItemsPage {
    pub items: Vec<Item>,
    pub has_older: bool,
    pub oldest_item_id: Option<String>,
    pub total_count: usize,
    pub anchor_missing: bool,
    pub usage: Option<TurnUsage>,
    pub totals: UsageTotals,
    /// 该 thread 已落盘的每回合耗时（按 `started_at ASC`），外加未提交 partial
    /// 的进行中记录（若其带 `started_at`）。
    pub turn_timings: Vec<TurnTimingRecord>,
}

/// [`ThreadStore::read_item`] 的结果。
///
/// 三态而不是 `Option`:调用方要把「没有这个会话」映射成 `unknown_thread`、
/// 把「有这个会话但没有这条 item」映射成参数错误,两者在线上是不同错误码。
#[derive(Debug)]
pub enum ReadItemLookup {
    /// 这个 thread id 没有任何痕迹(meta / 旧日志 / SQLite 行都没有)。
    UnknownThread,
    /// 会话存在,但没有这条 item。
    NotFound,
    /// 命中完整(未截断)的一条。
    Found(Item),
}

/// 取 `items` 的**最后** `n` 条(按显示顺序保留尾部)。
///
/// `read_items_page` 在「窗口完全落在未提交 partial 里」时用它截尾部;写成
/// 独立小函数是为了让那几处 `saturating_sub` 的边界一眼可见。
fn trim_tail(mut items: Vec<Item>, n: usize) -> Vec<Item> {
    if items.len() > n {
        items.drain(..items.len() - n);
    }
    items
}

/// How [`ThreadStore::load_with_meta_policy`] treats an unreadable meta file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MetaPolicy {
    /// Rebuild from the transcript and carry on (listing/UI reads).
    Tolerant,
    /// Fail (activation reads, where a guess could grant unrecorded access).
    Strict,
}

impl ThreadStore {
    /// 追加一轮。写 SQLite 单事务:items 以 `(thread_id, seq)` 逐行插入,
    /// `thread_context` 更新为最新一份 `messages` / `usage` 并累加 `totals`。
    ///
    /// 先把可能存在的旧 `.jsonl` 懒迁移进库,避免同一 thread 一半在库、一半在
    /// 旧日志里。
    pub fn append_turn(&self, id: &str, turn: &TurnLine) -> io::Result<()> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        std::fs::create_dir_all(&self.root)?;
        self.ensure_migrated(id)?;
        self.db().append_turn(id, turn)
    }

    /// 读并拼接主 jsonl：返回 `(items, 最近一条 messages, 最近一条 usage, 累计用量)`。
    /// 文件缺失视为空；损坏行跳过并记 stderr（绝不因此报错）。
    pub(super) fn read_log(
        &self,
        id: &str,
    ) -> (Vec<Item>, Vec<Message>, Option<TurnUsage>, UsageTotals) {
        let mut items: Vec<Item> = Vec::new();
        let mut messages: Vec<Message> = Vec::new();
        let mut usage: Option<TurnUsage> = None;
        let mut totals = UsageTotals::default();
        match std::fs::read_to_string(self.log_path(id)) {
            Ok(text) => {
                for line in text.lines() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<TurnLine>(line) {
                        Ok(TurnLine::Turn {
                            items: turn_items,
                            usage: turn_usage,
                            usage_total: turn_total,
                            messages: turn_messages,
                            ..
                        }) => {
                            items.extend(turn_items);
                            if !turn_messages.is_empty() {
                                messages = turn_messages;
                            }
                            // 累计优先取本轮累加值；老日志没有就退回该轮最后快照。
                            if let Some(total) = &turn_total {
                                totals.add_turn_usage(total);
                            } else if let Some(last) = &turn_usage {
                                totals.add_turn_usage(last);
                            }
                            if turn_usage.is_some() {
                                usage = turn_usage;
                            }
                        }
                        Err(e) => {
                            eprintln!("[app-server] skipping corrupt thread log line ({id}): {e}");
                        }
                    }
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("[app-server] failed to read thread log ({id}): {e}"),
        }
        (items, messages, usage, totals)
    }

    /// 已落盘 jsonl 的 items 里是否已含某 item id。`None` 视为不匹配。
    pub(super) fn log_contains_item_id(items: &[Item], first: Option<&str>) -> bool {
        match first {
            Some(first) => items
                .iter()
                .any(|it| crate::protocol::item_id(it) == Some(first)),
            None => false,
        }
    }

    /// 该 partial 是否"已被收尾"：取 partial 的**首个 item id** 与已落盘 items 比对。
    /// `true` = 该轮已成功 append 进主 jsonl（只是 delete partial 失败）。
    ///
    /// 这是 `load` 与 `promote_partial` **共用**的唯一判据：传给本函数的 `log_items`
    /// 必须是主 jsonl（不含 partial 合流）的 items，两个调用点才一致。
    pub(super) fn partial_is_committed(partial: &PartialTurn, log_items: &[Item]) -> bool {
        let first = partial.items.first().and_then(crate::protocol::item_id);
        Self::log_contains_item_id(log_items, first)
    }

    /// 读 checkpoint,并判定它是否为**未提交**的一轮。
    ///
    /// 未提交 = 有 items 且首个 item id 不在 SQLite 里——与旧
    /// [`Self::partial_is_committed`] 同一判据,只是把「主日志 items」换成
    /// `thread_items` 的存在性查询(O(log N),不再全量扫日志)。已提交却残留的
    /// partial 一律忽略(不合并、不计数)。
    ///
    /// 返回 `(partial, uncommitted)`。`partial` 为 `None` 表示没有可读的
    /// checkpoint(缺失或损坏)。
    pub(super) fn uncommitted_partial(&self, id: &str) -> io::Result<Option<(PartialTurn, bool)>> {
        let Some(partial) = self.read_partial(id) else {
            return Ok(None);
        };
        if partial.items.is_empty() {
            return Ok(Some((partial, false)));
        }
        let first = partial.items.first().and_then(crate::protocol::item_id);
        let committed = match first {
            Some(first) => self.db().contains_item_id(id, first)?,
            None => false,
        };
        Ok(Some((partial, !committed)))
    }

    /// 严格读一次，供驱动侧「恢复原会话」使用（spec §7）。
    ///
    /// 与 [`Self::load`] 的区别是**一处都不吞错**：meta 缺失/损坏、ID 或 cwd 与
    /// 期望不符、日志坏行、partial 损坏，全部返回错误。为什么必须这么严：调用方
    /// 要用它恢复一个**真实发生过**的会话并继续合并，一份被静默拼错的历史会让
    /// 模型在失忆状态下操作仓库；宁可阻塞让人来处理。
    ///
    /// 调用方**必须**先持有 `acquire_thread_lock(store.root(), id)` 返回的锁——本方法
    /// 不重复抢锁（同进程会拿到同一把 `Arc`，但跨进程的意义在调用方那一侧）。
    ///
    /// 语义边界（与 spec §7 逐条对齐）：
    /// - 三个文件都不存在 ⇒ `Ok(None)`（这个会话根本没落过盘）。
    /// - meta 存在且合法、log 合法为空 ⇒ 空历史可恢复（合法的空会话）。
    /// - 只有 meta、没有 log 也没有可采纳的 partial ⇒ 拒绝：这包括用户 `/clear`
    ///   后的 meta-only 冷会话，不能拿失忆上下文去合并。
    /// - 有非空 items 却没有可恢复的 messages ⇒ 拒绝：那不是「合法空历史」，
    ///   而是旧记录丢了上下文，续跑会比阻塞更糟。
    /// - 坏 partial 即使主日志完好也拒绝：partial 可能是那一轮唯一的副本，
    ///   静默丢掉等于丢数据。
    ///
    /// 失败时不改写任何文件——测试用 `std::fs::read` 逐字节验证过。
    pub fn restore_for_driver(
        &self,
        id: &str,
        expected_cwd: &Path,
    ) -> io::Result<Option<LoadedThread>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        let meta_path = self.meta_path(id);
        let log_path = self.log_path(id);
        let partial_path = self.partial_path(id);

        let meta_text = read_optional_text(&meta_path)?;
        let log_text = read_optional_text(&log_path)?;
        let partial_text = read_optional_text(&partial_path)?;

        // 三个文件都没有，且 SQLite 里也没有它的行：这个会话从未落过盘。
        //
        // 注意这里只做「无任何痕迹」判定,不调用 `ensure_migrated`:后者会在
        // `.jsonl` 存在时把它改名成 `.migrated`,而本函数的严格路径要求继续逐行
        // 严格解析那个文件(失败时还断言文件字节未变)。迁移留给宽松入口。
        if meta_text.is_none()
            && log_text.is_none()
            && partial_text.is_none()
            && !self.db().has_thread_data(id)?
        {
            return Ok(None);
        }

        // meta 必须存在且可解析：没有它就没有模型、cwd、权限、关联根等恢复材料，
        // 用 `rebuild_meta` 猜一份等于换了个会话。
        let meta_text = meta_text.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("thread {id} has history but no meta file"),
            )
        })?;
        let meta: ThreadMeta = serde_json::from_str(&meta_text).map_err(io_err)?;
        if meta.thread_id != id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "thread {id} meta names a different thread: {:?}",
                    meta.thread_id
                ),
            ));
        }

        // cwd 必须精确对上（canonical 比较：同一个目录可以有尾斜杠等不同写法）。
        // 对不上的话恢复出来的会话会在错误的仓库里干活——比不恢复危险得多。
        let want = canonical_or_self(expected_cwd);
        let got = canonical_or_self(Path::new(&meta.cwd));
        if want != got {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "thread {id} lives in {} but was requested for {}",
                    meta.cwd,
                    expected_cwd.display()
                ),
            ));
        }

        // 日志(历史 items / 上下文)：坏行不跳过(宽松入口才跳),逐行严格解析。
        //
        // 两条来源互斥:
        // - `<id>.jsonl` 仍在 ⇒ 未迁移,沿用旧的严格文本解析(一字不改);
        // - `.jsonl` 不存在 ⇒ 已迁移(或本来就是新会话),从 SQLite 严格读取
        //   (`strict = true`:损坏的 item_json / messages_json 一律报错,不吞)。
        let mut items: Vec<Item> = Vec::new();
        let mut messages: Vec<Message> = Vec::new();
        let mut usage: Option<TurnUsage> = None;
        let mut totals = UsageTotals::default();
        let mut has_log = log_text.is_some();
        let mut turn_timings: Vec<TurnTimingRecord> = Vec::new();
        if log_text.is_none() {
            let full = self.db().load_full(id, true)?;
            // `has_rows` 含 `thread_context` 单行(空会话只写了上下文、没有 item)。
            has_log = full.has_rows;
            items = full.items;
            messages = full.messages;
            usage = full.usage;
            totals = full.totals;
            turn_timings = full.turn_timings;
        }
        if let Some(text) = &log_text {
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let turn: TurnLine = serde_json::from_str(line).map_err(io_err)?;
                match turn {
                    TurnLine::Turn {
                        items: turn_items,
                        usage: turn_usage,
                        usage_total: turn_total,
                        messages: turn_messages,
                        turn_id: line_turn_id,
                        started_at: line_started_at,
                        completed_at: line_completed_at,
                        duration_ms: line_duration_ms,
                    } => {
                        if let Some(rec) = TurnTimingRecord::from_turn_fields(
                            line_turn_id.as_deref(),
                            line_started_at,
                            line_completed_at,
                            line_duration_ms,
                        ) {
                            turn_timings.push(rec);
                        }
                        items.extend(turn_items);
                        if !turn_messages.is_empty() {
                            messages = turn_messages;
                        }
                        if let Some(total) = &turn_total {
                            totals.add_turn_usage(total);
                        } else if let Some(last) = &turn_usage {
                            totals.add_turn_usage(last);
                        }
                        if turn_usage.is_some() {
                            usage = turn_usage;
                        }
                    }
                }
            }
        }

        // partial：先在内存中严格解析与合流，不写盘；等所有合法性校验全部通过
        // 后再执行 `promote_partial_strict`，兑现「失败时不改写任何文件」契约。
        let mut pending_turn = false;
        let mut pending_timing: Option<TurnTimingRecord> = None;
        let mut pending_promote: Option<bool> = None;
        if let Some(text) = &partial_text {
            let partial: PartialTurn = serde_json::from_str(text).map_err(io_err)?;
            if !partial.items.is_empty() {
                // 升格前先算是否已收尾：已收尾只清 partial，绝不重复 append。
                let committed = Self::partial_is_committed(&partial, &items);
                if !committed {
                    pending_timing =
                        TurnTimingRecord::in_progress(&partial.turn_id, partial.started_at);
                    for item in partial.items {
                        // 防御性去重：正常不与已落盘 items 重叠。
                        if !items.iter().any(|it| {
                            crate::protocol::item_id(it) == crate::protocol::item_id(&item)
                        }) {
                            items.push(item);
                        }
                    }
                    if !partial.messages.is_empty() {
                        messages = partial.messages;
                    }
                    if let Some(total) = &partial.usage_total {
                        totals.add_turn_usage(total);
                    } else if let Some(last) = &partial.usage {
                        totals.add_turn_usage(last);
                    }
                    if partial.usage.is_some() {
                        usage = partial.usage;
                    }
                    pending_turn = true;
                }
                pending_promote = Some(committed);
            }
        }

        // SQLite 路径的已落盘计时已在 `load_full` 的 `DbFullThread.turn_timings`
        // 中取回；legacy `.jsonl` 路径则已在逐行解析时收集。未提交 partial 的
        // 进行中记录接在已落盘记录之后（按 `started_at` 它最新）。
        if let Some(rec) = pending_timing
            && !turn_timings.iter().any(|t| t.turn_id == rec.turn_id)
        {
            turn_timings.push(rec);
        }

        // meta-only（没有 log、没有可采纳的 partial）拒绝：`/clear` 后的冷会话
        // 正属此列，失忆续跑比让用户人工处理更危险。
        if !has_log && items.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("thread {id} has only meta and no restorable history"),
            ));
        }
        // 有内容却没有任何可恢复的 messages：旧记录丢了上下文。空 log（合法空会话）
        // 不受影响，因为那时 items 本来就是空的。
        if !items.is_empty() && messages.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("thread {id} has items but no restorable messages"),
            ));
        }

        // 全部只读校验通过后才改盘：升格未提交 partial 并清理文件。
        if let Some(committed) = pending_promote {
            self.promote_partial_strict(id, committed)?;
        }

        Ok(Some(LoadedThread {
            meta,
            items,
            messages,
            usage,
            totals,
            pending_turn,
            turn_timings,
        }))
    }

    /// partial 的严格升格：append 成功才清；append 失败保留 partial 并报错。
    ///
    /// `committed` 由调用方用**严格读出的**主日志 items 经
    /// [`Self::partial_is_committed`] 算好传入。刻意不在本函数里重读：宽松的
    /// [`Self::read_log`] 会吞掉坏行，用它判断「这轮是否已 append」正是严格入口
    /// 不该做的推断（spec §7「严格读取必须返回真实错误，不 validate 后再调宽松
    /// load」）。判据本身仍与宽松入口共用，故两边语义不会漂移。
    ///
    /// 幂等：`committed == true`（该轮已进主日志，只是上次清 partial 失败）时只
    /// 再清一次，绝不重复 append。
    pub(super) fn promote_partial_strict(&self, id: &str, committed: bool) -> io::Result<()> {
        let Some(partial) = self.read_partial_strict(id)? else {
            return Ok(());
        };
        if partial.items.is_empty() || committed {
            return self.clear_partial(id);
        }
        self.append_turn(
            id,
            &TurnLine::Turn {
                items: partial.items,
                usage: partial.usage,
                usage_total: partial.usage_total,
                messages: partial.messages,
                turn_id: (!partial.turn_id.is_empty()).then_some(partial.turn_id),
                started_at: partial.started_at,
                completed_at: None,
                duration_ms: None,
            },
        )?;
        // append 成功才清；clear 失败时返回错误，调用方不得投递新轮。
        self.clear_partial(id)
    }

    /// 严格读 partial：只有「文件不存在」才返回 `None`，损坏/不可读都是错误。
    pub(super) fn read_partial_strict(&self, id: &str) -> io::Result<Option<PartialTurn>> {
        match read_optional_text(&self.partial_path(id))? {
            Some(text) => serde_json::from_str(&text).map(Some).map_err(io_err),
            None => Ok(None),
        }
    }

    pub fn load(&self, id: &str) -> io::Result<Option<LoadedThread>> {
        self.load_with_meta_policy(id, MetaPolicy::Tolerant)
    }

    /// Activation read: the same transcript loading as [`ThreadStore::load`], but
    /// a meta file that exists yet cannot be read or parsed is an error instead
    /// of being silently rebuilt from the log.
    ///
    /// The difference matters only for decisions that must not run on a guess.
    /// `load`'s tolerance exists so a corrupt meta never hides a conversation
    /// from the UI; re-opening it to run tools is a different question, and there
    /// "we could not read the record of what this conversation was allowed to
    /// do" must refuse rather than default to *something*.
    ///
    /// A missing meta file is still compatible history (`None` from the meta
    /// reader), not corruption: that is the pre-baseline case the conservative
    /// fallback exists for.
    pub fn load_for_activation(&self, id: &str) -> io::Result<Option<LoadedThread>> {
        self.load_with_meta_policy(id, MetaPolicy::Strict)
    }

    pub(super) fn load_with_meta_policy(
        &self,
        id: &str,
        policy: MetaPolicy,
    ) -> io::Result<Option<LoadedThread>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        let meta_path = self.meta_path(id);
        if !self.thread_known(id)? {
            return Ok(None);
        }
        self.ensure_migrated(id)?;

        let full = self.db().load_full(id, false)?;
        let (mut items, mut messages, mut usage, mut totals) =
            (full.items, full.messages, full.usage, full.totals);
        let mut turn_timings = full.turn_timings;
        // `rebuild_meta` 只在 meta 缺失/损坏时用到 log 的 mtime 兜底;迁移后该
        // 文件已不存在,此时退回 `now_millis`,与旧实现的兜底同属尽力而为。
        let log = self.log_path(id);

        // One read, one decision: the policy below applies to this very meta
        // value, not to a pre-flight probe that a later read could contradict.
        let meta = match policy {
            MetaPolicy::Tolerant => std::fs::read_to_string(&meta_path)
                .ok()
                .and_then(|t| serde_json::from_str::<ThreadMeta>(&t).ok())
                .unwrap_or_else(|| rebuild_meta(id, &log, &messages)),
            MetaPolicy::Strict => match self.read_meta_strict(id)? {
                Some(meta) => meta,
                // No meta file at all: legacy history, still loadable.
                None => rebuild_meta(id, &log, &messages),
            },
        };

        // 合流 checkpoint：仅当 partial 的首个 item id 尚未出现在主 jsonl
        // （= 该轮未成功收尾）时采纳。首个 item 是本轮提问 `user-<turn_id>`，
        // 全局唯一，足以判断"这轮是否已 append"。
        let mut pending_turn = false;
        if let Some(partial) = self.read_partial(id)
            && !Self::partial_is_committed(&partial, &items)
        {
            for item in partial.items {
                // 防御性去重：正常不与已落盘 items 重叠。
                if !items
                    .iter()
                    .any(|it| crate::protocol::item_id(it) == crate::protocol::item_id(&item))
                {
                    items.push(item);
                }
            }
            if !partial.messages.is_empty() {
                messages = partial.messages;
            }
            // 未收尾的轮次同样计入累计（它已经真实发生过）。
            if let Some(total) = &partial.usage_total {
                totals.add_turn_usage(total);
            } else if let Some(last) = &partial.usage {
                totals.add_turn_usage(last);
            }
            if partial.usage.is_some() {
                usage = partial.usage;
            }
            if let Some(rec) = TurnTimingRecord::in_progress(&partial.turn_id, partial.started_at)
                && !turn_timings.iter().any(|t| t.turn_id == rec.turn_id)
            {
                turn_timings.push(rec);
            }
            pending_turn = true;
        }

        Ok(Some(LoadedThread {
            meta,
            items,
            messages,
            usage,
            totals,
            pending_turn,
            turn_timings,
        }))
    }

    /// 该 thread 是否含某 item id(用于校验客户端上报的上下文锚点)。
    ///
    /// 先查 SQLite 的 `idx_thread_items_item_id` 索引(`(thread_id, item_id)`),
    /// 命中即早退;未命中再看未提交的 `.partial.json`。
    ///
    /// 与更早的实现相比有一处**刻意的语义放宽**,不是等价重构:旧实现只扫主
    /// `.jsonl`,未提交的 `.partial.json` 一律不算「在」;本实现查完库未命中后
    /// 会再查 partial,命中即判存在(spec §2.2.1:崩溃恢复后的锚点不该被误判
    /// 缺失)。后果是调用方的语义也一起放宽——尤其是 `turn/start` 的
    /// `contextAnchor` 校验:锚点只存在于未提交 partial 时,以前报
    /// `stale_context`,现在放行。这是有意为之(更宽容的一侧),`thread_store`
    /// 里有测试钉住。
    pub fn contains_item_id(&self, id: &str, item_id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        self.ensure_migrated(id)?;
        if self.db().contains_item_id(id, item_id)? {
            return Ok(true);
        }
        // 主库未命中:未提交的 checkpoint 里的 item 仍算「在」,否则崩溃恢复
        // 后客户端会被误判成锚点缺失而做一次没必要的全量。
        Ok(self.read_partial(id).is_some_and(|partial| {
            partial
                .items
                .iter()
                .any(|it| crate::protocol::item_id(it) == Some(item_id))
        }))
    }

    /// 读**单条**完整 item,供 `thread/readItem` 在用 `compactToolCalls` 截断过的
    /// 列表里按需取回全文。
    ///
    /// 顺序与 [`Self::read_items_page`] 一致:先看未提交的 `.partial.json`(那一轮
    /// 还没落库,库里必然查不到),再查 SQLite。反过来的话,正在跑的回合里的
    /// toolCall 展开会被判成 NotFound。
    pub fn read_item(&self, thread_id: &str, item_id: &str) -> io::Result<ReadItemLookup> {
        if !valid_id(thread_id) {
            return Err(invalid_id(thread_id));
        }
        if !self.thread_known(thread_id)? {
            return Ok(ReadItemLookup::UnknownThread);
        }
        // 未提交的 partial 不算「已提交」,但仍属于这个会话,必须先查。
        if let Some((partial, _uncommitted)) = self.uncommitted_partial(thread_id)?
            && let Some(found) = partial
                .items
                .into_iter()
                .find(|it| crate::protocol::item_id(it) == Some(item_id))
        {
            return Ok(ReadItemLookup::Found(found));
        }
        self.ensure_migrated(thread_id)?;
        Ok(match self.db().read_item_by_id(thread_id, item_id)? {
            Some(item) => ReadItemLookup::Found(item),
            None => ReadItemLookup::NotFound,
        })
    }

    /// 该 thread 的主日志文件是否存在（用于无 meta 的极老会话兜底判定「还在」）。
    pub fn log_exists(&self, id: &str) -> bool {
        valid_id(id)
            && (self.log_path(id).exists() || self.db().has_thread_data(id).unwrap_or(false))
    }

    /// 低成本判断磁盘上是否存在未恢复的 partial checkpoint（仅做 `metadata` 检查，不反序列化全文）。
    ///
    /// 非空 `.partial.json` 才有意义：空文件（如崩溃在写入前）不算「有未恢复的 turn」。
    /// 该判断不区分会话当前是否在跑——调用方（`thread/listAll` / `thread/list`）
    /// 只在内存状态为 `ThreadStatus::Idle` 时才把它当作中断标记。
    pub fn has_pending_turn(&self, thread_id: &str) -> bool {
        let path = self.partial_path(thread_id);
        std::fs::metadata(path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    }

    /// 整体原子重写该 thread 的 checkpoint。`items` 已含本轮提问。
    pub fn write_partial(&self, id: &str, turn: &PartialTurn) -> io::Result<()> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        std::fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec(turn).map_err(io_err)?;
        write_atomic(&self.partial_path(id), &bytes)
    }

    /// 删除 checkpoint；不存在则幂等成功。
    pub fn clear_partial(&self, id: &str) -> io::Result<()> {
        match std::fs::remove_file(self.partial_path(id)) {
            Ok(()) => Ok(()),
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 把"崩溃残留、尚未收尾"的 partial **升格**为权威日志的一条 turn，并清掉
    /// partial。`thread/resume` 采纳 partial 后必须调用它：否则该 partial 是这一轮
    /// 唯一的持久副本，用户下一条消息的 turn-start checkpoint 会**整体原子覆盖**
    /// 同一文件，该轮的 items 就此永久丢失（而 session 上下文仍"记得"它们，
    /// 造成 item 与上下文不一致）。
    ///
    /// 返回 `Ok(true)` = 确实 append 了一轮（调用方恢复了真实内容）；
    /// `Ok(false)` = 无需 append：partial 不存在，或该轮已收尾（首个 item id 已在
    /// 主 jsonl 里）、或 partial 为空/损坏无法采纳。
    ///
    /// 判据与 `load` 共用 [`Self::partial_is_committed`]，故 promote 与 load 对
    /// "这轮是否已收尾"永远一致：已收尾只清 partial，绝不重复 append。清 partial
    /// 失败只记 stderr——重复调用时判据会再次命中"已收尾"而幂等跳过 append。
    /// 写入格式仍是既有 `TurnLine::Turn`，不改 `.jsonl` 结构、不碰 `.meta.json`。
    pub fn promote_partial(&self, id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        self.ensure_migrated(id)?;
        let Some(partial) = self.read_partial(id) else {
            return Ok(false);
        };
        // 空 items（无 id）足以判定"未收尾"，但采纳它没有意义，只清残留。
        if partial.items.is_empty() {
            self.clear_partial(id)?;
            return Ok(false);
        }
        let first = partial.items.first().and_then(crate::protocol::item_id);
        let committed = match first {
            Some(first) => self.db().contains_item_id(id, first)?,
            None => false,
        };
        if committed {
            self.clear_partial(id)?;
            return Ok(false);
        }
        self.append_turn(
            id,
            &TurnLine::Turn {
                items: partial.items,
                usage: partial.usage,
                usage_total: partial.usage_total,
                messages: partial.messages,
                turn_id: (!partial.turn_id.is_empty()).then_some(partial.turn_id),
                started_at: partial.started_at,
                completed_at: None,
                duration_ms: None,
            },
        )?;
        self.clear_partial(id)?;
        Ok(true)
    }

    /// 读 checkpoint；缺失或损坏返回 `None`（损坏记 stderr，绝不向上报错）。
    pub(super) fn read_partial(&self, id: &str) -> Option<PartialTurn> {
        let text = std::fs::read_to_string(self.partial_path(id)).ok()?;
        match serde_json::from_str::<PartialTurn>(&text) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("[app-server] ignoring corrupt partial turn ({id}): {e}");
                None
            }
        }
    }

    /// 读取「DB + 尾部未提交 partial」的最后 `limit` 条，用于纯 `limit` 与
    /// `after` 锚点缺失退化两条路径。
    ///
    /// 返回 `(items, has_older, db_page)`。当 `p_items` 本身就够 `limit` 条时，
    /// 不碰 `thread_items` 的行，只经 `read_page_meta` 取标量 usage/totals 与总行数。
    pub(super) fn read_tail_with_partial(
        &self,
        id: &str,
        p_items: Vec<Item>,
        limit: usize,
    ) -> io::Result<(Vec<Item>, bool, db::DbPageResult)> {
        let p_len = p_items.len();
        if p_len >= limit {
            let page = self.db().read_page_meta(id)?;
            let has_older = p_len > limit || page.total_count > 0;
            Ok((trim_tail(p_items, limit), has_older, page))
        } else {
            let mut page = self.db().read_tail(id, limit - p_len)?;
            page.items.extend(p_items);
            let has_older = page.has_older;
            Ok((std::mem::take(&mut page.items), has_older, page))
        }
    }

    /// 读一页展示用 items,供 `thread/readItems` 使用。
    ///
    /// **绝不读 `messages_json`**:整条路径只碰 `thread_items` 与
    /// `thread_context` 的两个小标量列(`usage_json` / `totals_json`)。这正是
    /// 本改造的目的——旧路径为了返回尾部 10 条而把整份(可能 36 MB)上下文快照
    /// 反序列化了一遍。
    ///
    /// 语义与旧的 `slice_read_items` 逐分支等价(四种模式互斥:`after` >
    /// `before` > `limit` > 全量),额外把**未提交的** `.partial.json` 合进来,
    /// 让崩溃残留的进行中 turn 在 UI 里立即可见。
    ///
    /// 返回 `None` = 没有这个 thread(调用方映射成 `unknown_thread`);存在但
    /// 零 items 的会话返回 `Some` 空页。
    pub fn read_items_page(
        &self,
        id: &str,
        query: &ReadItemsQuery,
    ) -> io::Result<Option<ReadItemsPage>> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        if !self.thread_known(id)? {
            return Ok(None);
        }
        self.ensure_migrated(id)?;

        // 未提交的 partial(有 items 且首个 id 尚未进库)。已提交却残留的忽略。
        let (p_items, p_usage, p_usage_total, p_timing) = match self.uncommitted_partial(id)? {
            Some((partial, true)) => {
                let timing = TurnTimingRecord::in_progress(&partial.turn_id, partial.started_at);
                (partial.items, partial.usage, partial.usage_total, timing)
            }
            _ => (Vec::new(), None, None, None),
        };
        let p_len = p_items.len();

        let clamped_limit = query.limit.map(|n| n.clamp(1, MAX_READ_ITEMS_LIMIT));

        // (items, has_older, anchor_missing, db_page) —— db_page 提供 usage /
        // totals 与库内总行数。
        let (items, has_older, anchor_missing, db_page) = if let Some(aid) = &query.after {
            if self.db().contains_item_id(id, aid)? {
                // 锚点在库里:返回它之后的一切(旧语义忽略 limit)。partial 严格
                // 更新,直接接在尾部。
                let mut page = self.db().read_after(id, aid, clamped_limit)?;
                page.items.extend(p_items);
                let has_older = page.has_older;
                (std::mem::take(&mut page.items), has_older, false, page)
            } else if let Some(idx) = p_items
                .iter()
                .position(|it| crate::protocol::item_id(it) == Some(aid.as_str()))
            {
                // 锚点在未提交的 partial 里:返回其后的一切。
                let items = p_items[idx + 1..].to_vec();
                (items, false, false, self.db().read_page_meta(id)?)
            } else {
                // 锚点哪都不在:退化为尾部窗口。有 limit 只取尾部并如实报告
                // has_older;没有 limit 返回全量。
                match clamped_limit {
                    Some(limit) => {
                        let (items, has_older, page) =
                            self.read_tail_with_partial(id, p_items, limit)?;
                        (items, has_older, false, page)
                    }
                    None => {
                        let mut page = self.db().read_all_items(id)?;
                        page.items.extend(p_items);
                        let has_older = false;
                        (std::mem::take(&mut page.items), has_older, false, page)
                    }
                }
            }
        } else if let Some(bid) = &query.before {
            let page_limit = clamped_limit.unwrap_or(DEFAULT_BEFORE_PAGE_LIMIT);
            // 一次查询同时回答「锚点在不在库里」(`anchor_missing` 就是它的否定)
            // 与「这一页是什么」,避免先 `contains_item_id` 再 `read_before` 的
            // 重复查找。
            let mut db_page = self.db().read_before(id, bid, page_limit)?;
            if !db_page.anchor_missing {
                // 锚点在库里:向上取一页。partial 严格更新(在锚点之后),绝不
                // 混进 before 页。
                let has_older = db_page.has_older;
                let items = std::mem::take(&mut db_page.items);
                (items, has_older, false, db_page)
            } else if let Some(idx) = p_items
                .iter()
                .position(|it| crate::protocol::item_id(it) == Some(bid.as_str()))
            {
                // 锚点在 partial 里:`p_items[..idx]` 即它的上文;若本身已够一页
                // 就直接裁尾部,否则向库里补更旧的行(库里的行整体更旧)。
                let prefix = p_items[..idx].to_vec();
                let (items, has_older, page) =
                    self.read_tail_with_partial(id, prefix, page_limit)?;
                (items, has_older, false, page)
            } else {
                // 锚点哪都不在:让前端重置分页并按尾部重拉。
                (Vec::new(), false, true, self.db().read_page_meta(id)?)
            }
        } else if let Some(page_limit) = clamped_limit {
            // 仅 limit:尾部窗口。
            let (items, has_older, page) = self.read_tail_with_partial(id, p_items, page_limit)?;
            (items, has_older, false, page)
        } else {
            // 全量兼容(老客户端)。
            let mut page = self.db().read_all_items(id)?;
            page.items.extend(p_items);
            let has_older = false;
            (std::mem::take(&mut page.items), has_older, false, page)
        };

        // 折叠未提交 partial 的 usage:与 `load_with_meta_policy` 同一规则,
        // 保证 `/usage` 从 `load` 与 `read_items_page` 拿到一致的数。
        let mut totals = db_page.totals;
        if let Some(total) = &p_usage_total {
            totals.add_turn_usage(total);
        } else if let Some(last) = &p_usage {
            totals.add_turn_usage(last);
        }
        let usage = p_usage.or(db_page.usage);

        // 已落盘的每回合耗时来自同一个连接（`DbPageResult.turn_timings`，按
        // `started_at ASC`）+ 未提交 partial 的进行中记录。
        let mut turn_timings = db_page.turn_timings;
        if let Some(rec) = p_timing
            && !turn_timings.iter().any(|t| t.turn_id == rec.turn_id)
        {
            turn_timings.push(rec);
        }

        let oldest_item_id = items
            .first()
            .and_then(crate::protocol::item_id)
            .map(str::to_string);
        Ok(Some(ReadItemsPage {
            items,
            has_older,
            oldest_item_id,
            total_count: db_page.total_count + p_len,
            anchor_missing,
            usage,
            totals,
            turn_timings,
        }))
    }
}
