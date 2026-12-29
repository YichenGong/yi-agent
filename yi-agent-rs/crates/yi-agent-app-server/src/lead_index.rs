//! 组长的**只读视野**：从磁盘现算「名下有哪些 thread」与「某个 thread 最近说了什么」。
//!
//! 纯磁盘派（上级设计 §3.1）：**不读实时状态**。本模块按需提供目录概览、
//! 交付结论与转录尾部。
//!
//! 全为纯函数：不起 app-server、不调 LLM、可单测。
//!
//! # 权限边界（应用内部状态工具）
//!
//! 扫描范围被**结构性地**限制在两类目录内：
//!
//! 1. 组长自己的项目根（`project_root` 参数）；
//! 2. 归属该项目的卡片 worktree —— 仅限 `meta.driver_project` 规范化后等于
//!    `project_root`、且该目录当前存在于磁盘上的条目。
//!
//! 其它项目的会话不可见，跨项目隔离靠这条归属判定而不是靠调用方自觉。四个
//! `lead_*` 工具的 `ToolMetadata` 均为 `read_only: true` 且
//! `requires_confirmation: false`：它们是**应用内部状态**的只读视图，不受会话
//! 文件系统沙箱只读模式阻断（契约见 spec §4.4 第 2 条）。

use std::path::Path;

/// 一个 thread 的**磁盘**概览。不含实时状态（见模块头）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub thread_id: String,
    pub title: Option<String>,
    pub updated_at: i64,
    pub item_count: usize,
    /// 最后一条非空助手消息的文本（截断到 [`LIST_LAST_TEXT_MAX`]）。
    pub last_text: Option<String>,
    /// 该会话是否来自本项目的看板卡片 worktree（而不是项目根目录）。
    ///
    /// 组长需要它来区分「项目的常驻会话」与「某张卡片的一次执行」：同一个
    /// `lead_read_thread` 读到的东西性质不同。渲染时标成 `[看板卡]`。
    pub is_kanban_card: bool,
}

/// 一个 thread 的转录尾部窗口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTail {
    pub thread_id: String,
    /// 该 thread 的 item 总数（含窗口外的）。
    pub total_items: usize,
    /// 已渲染好的逐行文本（时间正序）。
    pub shown_items: Vec<String>,
}

pub const LIST_DEFAULT_LIMIT: usize = 50;
pub const LIST_MAX_LIMIT: usize = 200;
pub const READ_DEFAULT_ITEMS: usize = 20;
pub const READ_MAX_ITEMS: usize = 50;
pub const LIST_LAST_TEXT_MAX: usize = 200;
pub const READ_ITEM_MAX: usize = 500;
pub const READ_MAX_BYTES: usize = 32 * 1024;

/// 截断到 `max` 个字符（按 `char` 计，避免切断多字节）。
fn elide(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// `canonicalize`，失败时退回原路径。
///
/// 路径比较的唯一正确形式：软链、`/tmp` → `/private/tmp`、尾斜杠都会让同一个
/// 目录有两种拼写。归属判定若按字符串比，就会「漏扫自己的卡片」或「把别人的
/// 卡片算进来」——两者都是静默的。
fn canonical_or_raw(path: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 一份 thread 转录的**流式**扫描结果。
///
/// 为什么不复用 `ThreadStore::load`：`load` 会把整份转录建成 `Vec<Item>`（还要合流
/// partial、重建 meta）再返回。列表要为每个 thread 取「最后一条结论 + item 数」，
/// 50 个 thread 就是 50 份完整转录同时进内存——正是 spec §4.2 / §10 要避免的。
/// 这里改为逐行流式读：内存只占「一行」加尾部窗口（≤ `keep_tail` 条），不建整份
/// items；`total_items` 顺带在流式过程中计数（列表要报「（N 条）」）。
struct TranscriptScan {
    /// 该 thread 的 item 总数（含尾部窗口之外的）。
    total_items: usize,
    /// 最后一条非空 `AgentMessage.text`（**未截断**；调用方按各自上限截断）。
    last_agent_text: Option<String>,
    /// 最后 `keep_tail` 条 item，时间升序（只有 `read_tail` 需要，故可为空）。
    tail_items: Vec<crate::protocol::Item>,
}

/// 扫某 thread 的转录：迁移过的走 SQLite，未迁移的仍流式读 `.jsonl`。
///
/// - `Ok(None)` = 该 id 在本 store 内既无 meta 也无历史（绝不读项目外路径）。
///   判定用 `ThreadStore::exists`（只查 SQLite 行与文件是否存在），**不**用 `load`
///   ——后者正是本函数要避开的整读。
/// - 两条分支都**不**触发迁移、**不**写盘：组长工具是只读观察者。
/// - 损坏行跳过并记 stderr（与 `ThreadStore::read_log` 的既有宽容口径一致，不让
///   一行坏数据废掉整个列表）。
/// - `keep_tail = 0` 时不留尾部窗口（列表只要计数与最后结论，内存更省）。
fn scan_transcript(
    project_root: &Path,
    thread_id: &str,
    keep_tail: usize,
) -> std::io::Result<Option<TranscriptScan>> {
    let store = crate::thread_store::ThreadStore::new(project_root);
    if !store.exists(thread_id) {
        return Ok(None);
    }

    // 未迁移的历史仍在 `.jsonl` 里：保留原来的流式分支，让迁移前的会话照常可用。
    let legacy = store.root().join(format!("{thread_id}.jsonl"));
    if legacy.exists() {
        return scan_legacy_log(&legacy, keep_tail).map(Some);
    }

    // 已迁移：先尝试只读打开，再取数。`open_read_only` 不会创建文件。
    let Some(conn) = crate::thread_db::open_read_only(&store.root().join("threads.db"))? else {
        // 没有 DB 也没有 `.jsonl`：exists 只可能由 meta 命中（极老的空会话）。
        return Ok(Some(TranscriptScan {
            total_items: 0,
            last_agent_text: None,
            tail_items: Vec::new(),
        }));
    };
    let scan = crate::thread_db::scan(&conn, thread_id, keep_tail)?;
    Ok(Some(TranscriptScan {
        total_items: scan.total_items,
        last_agent_text: scan.last_agent_text,
        tail_items: scan.tail_items,
    }))
}

/// 迁移前的流式分支：逐行扫描 `.jsonl`，绝不把整份转录读进内存。
fn scan_legacy_log(path: &Path, keep_tail: usize) -> std::io::Result<TranscriptScan> {
    use std::collections::VecDeque;
    use std::io::BufRead;

    let mut total_items = 0usize;
    let mut last_agent_text: Option<String> = None;
    let mut tail: VecDeque<crate::protocol::Item> = VecDeque::new();

    match std::fs::File::open(path) {
        Ok(file) => {
            for line in std::io::BufReader::new(file).lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("[app-server] skipping unreadable transcript line: {e}");
                        continue;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                let crate::thread_store::TurnLine::Turn { items, .. } =
                    match serde_json::from_str::<crate::thread_store::TurnLine>(&line) {
                        Ok(t) => t,
                        Err(e) => {
                            eprintln!("[app-server] skipping corrupt transcript line: {e}");
                            continue;
                        }
                    };
                for item in items {
                    total_items += 1;
                    if let crate::protocol::Item::AgentMessage { text, .. } = &item
                        && !text.trim().is_empty()
                    {
                        last_agent_text = Some(text.clone());
                    }
                    if keep_tail > 0 {
                        tail.push_back(item);
                        while tail.len() > keep_tail {
                            tail.pop_front();
                        }
                    }
                }
            }
        }
        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    Ok(TranscriptScan {
        total_items,
        last_agent_text,
        tail_items: tail.into_iter().collect(),
    })
}

/// 把一个 meta 连同它所在的 store 根变成一个概览。
///
/// `store_root` 必须与 `meta` 同源：卡片会话的转录在 worktree 里，而项目根的
/// store 读不到它（`scan_transcript` 会返回 `None`，概览就成了「0 条、无结论」
/// 的假空）。
fn summarize(
    store_root: &Path,
    meta: &crate::thread_store::ThreadMeta,
    is_kanban_card: bool,
) -> ThreadSummary {
    let scan = scan_transcript(store_root, &meta.thread_id, 0)
        .ok()
        .flatten();
    let (item_count, last_text) = match scan {
        Some(s) => (
            s.total_items,
            s.last_agent_text
                .as_deref()
                .map(|t| elide(t, LIST_LAST_TEXT_MAX)),
        ),
        // 读不到（文件权限 / 非 NotFound 的 IO 错误）不让整个列表失败，
        // 与 `ThreadStore::list` 跳损坏 meta 的宽容口径一致。
        None => (0, None),
    };
    ThreadSummary {
        thread_id: meta.thread_id.clone(),
        title: meta.title.clone(),
        updated_at: meta.updated_at,
        item_count,
        last_text,
        is_kanban_card,
    }
}

/// 列出本项目**名下全部**会话：项目根里的普通会话 + 归属本项目的看板卡片会话。
///
/// 归属判定与 `thread/listAll` 的 `fold_driver_cards` 同源（spec §5.1）：卡片会话
/// 的 `meta.driver_project` 规范化后必须等于 `project_root`。其它项目的卡片一律
/// 不可见——这条判据是跨项目隔离的唯一保证，不能靠调用方自觉。
///
/// 三处细节都是必需的：
/// - `workspaces.list()` 里的目录按 `is_dir()` 过滤：索引会残留已删目录。
/// - 项目根自身会被索引收录，扫两遍会重复计数，故按 canonical 形式跳过。
/// - 同一 thread id 在两处出现时只保留一次（防御性：`driver_project` 写错的历史
///   数据可能造成重叠）。
pub fn list_summaries_with_workspaces(
    project_root: &Path,
    workspaces: &crate::workspace_index::WorkspaceIndex,
    limit: usize,
) -> std::io::Result<(Vec<ThreadSummary>, usize)> {
    let canonical_root = canonical_or_raw(project_root);
    let mut entries: Vec<(std::path::PathBuf, crate::thread_store::ThreadMeta, bool)> = Vec::new();

    let project_store = crate::thread_store::ThreadStore::new(project_root);
    for meta in project_store.list()? {
        // 组长自己不进列表；`driver_project` 指向别处的条目属于别的项目。
        if crate::thread_store::is_lead_meta(&meta) {
            continue;
        }
        if let Some(owner) = &meta.driver_project
            && canonical_or_raw(Path::new(owner)) != canonical_root
        {
            continue;
        }
        let is_card = meta.driver_project.is_some();
        entries.push((project_root.to_path_buf(), meta, is_card));
    }

    for dir in workspaces.list() {
        let dir_path = std::path::PathBuf::from(&dir);
        if !dir_path.is_dir() || canonical_or_raw(&dir_path) == canonical_root {
            continue;
        }
        let store = crate::thread_store::ThreadStore::new(&dir_path);
        let metas = match store.list() {
            Ok(metas) => metas,
            Err(e) => {
                // 单个目录读失败不该让整份列表失败：这是发现路径，不是权威。
                eprintln!("[app-server] lead_index could not list {dir}: {e}");
                continue;
            }
        };
        for meta in metas {
            let Some(owner) = &meta.driver_project else {
                continue;
            };
            if canonical_or_raw(Path::new(owner)) != canonical_root {
                continue;
            }
            entries.push((dir_path.clone(), meta, true));
        }
    }

    // 防御性去重：同一 thread id 只留第一次出现的那份。
    let mut seen = std::collections::HashSet::new();
    entries.retain(|(_, meta, _)| seen.insert(meta.thread_id.clone()));

    entries.sort_by_key(|entry| std::cmp::Reverse(entry.1.updated_at));
    let total = entries.len();
    let summaries = entries
        .into_iter()
        .take(limit)
        .map(|(store_root, meta, is_card)| summarize(&store_root, &meta, is_card))
        .collect();
    Ok((summaries, total))
}

/// 读本项目**名下**任一会话的尾部：先看项目根，再看归属本项目的卡片 worktree。
///
/// 顺序是刻意的：项目根是权威，命中即返回；只有那里没有时才去卡片目录找。这样
/// 一个「项目根里也存在的 id」不会被卡片目录里的同名项劫持（注释见
/// [`read_tail_with_workspaces`] 的实现）。
pub fn read_tail_with_workspaces(
    project_root: &Path,
    workspaces: &crate::workspace_index::WorkspaceIndex,
    thread_id: &str,
    limit: usize,
) -> std::io::Result<Option<ThreadTail>> {
    // 项目根优先：绝大多数读取都在这里命中，且它不需要读索引。
    if let Some(tail) = render_tail_from(project_root, thread_id, limit)? {
        return Ok(Some(tail));
    }
    let canonical_root = canonical_or_raw(project_root);
    for dir in workspaces.list() {
        let dir_path = std::path::PathBuf::from(&dir);
        if !dir_path.is_dir() || canonical_or_raw(&dir_path) == canonical_root {
            continue;
        }
        let store = crate::thread_store::ThreadStore::new(&dir_path);
        // 归属先判：**只有** driver_project 指向本项目的卡片才可读。否则
        // `scan_transcript` 会把别的项目的转录也读出来——跨项目越界正是本函数
        // 唯一必须挡住的事。
        let owned = store
            .load(thread_id)
            .ok()
            .flatten()
            .and_then(|loaded| loaded.meta.driver_project)
            .map(|owner| canonical_or_raw(Path::new(&owner)) == canonical_root)
            .unwrap_or(false);
        if !owned {
            continue;
        }
        if let Some(tail) = render_tail_from(&dir_path, thread_id, limit)? {
            return Ok(Some(tail));
        }
    }
    Ok(None)
}

/// 尾部读取的实现体：扫 + 渲染 + 字节上限。
fn render_tail_from(
    store_root: &Path,
    thread_id: &str,
    limit: usize,
) -> std::io::Result<Option<ThreadTail>> {
    let Some(scan) = scan_transcript(store_root, thread_id, limit)? else {
        return Ok(None);
    };
    let mut shown_items: Vec<String> = scan.tail_items.iter().map(render_item).collect();
    // 整体字节上限：超了从**最旧**一端丢，并在头部标注（spec §5.3 / §6.4 注入预算）。
    let mut bytes: usize = shown_items.iter().map(|s| s.len()).sum();
    let mut dropped = 0usize;
    while bytes > READ_MAX_BYTES && !shown_items.is_empty() {
        bytes -= shown_items.remove(0).len();
        dropped += 1;
    }
    if dropped > 0 {
        shown_items.insert(0, format!("（更早的 {dropped} 条已省略）"));
    }
    Ok(Some(ThreadTail {
        thread_id: thread_id.to_string(),
        total_items: scan.total_items,
        shown_items,
    }))
}

/// 一条 item 的单行渲染（截断到 [`READ_ITEM_MAX`]）。
fn render_item(item: &crate::protocol::Item) -> String {
    use crate::protocol::Item;
    match item {
        Item::UserMessage { text, .. } => format!("用户：{}", elide(text, READ_ITEM_MAX)),
        Item::UserInterjection { text, .. } => {
            format!("用户（中途）：{}", elide(text, READ_ITEM_MAX))
        }
        Item::AgentMessage { text, .. } => format!("助手：{}", elide(text, READ_ITEM_MAX)),
        Item::ToolCall { name, status, .. } => format!("工具 {name}（{status:?}）"),
        Item::Thinking { .. } => "（思考块，略）".to_string(),
    }
}

/// 渲染列表。首行**必须**声明不含实时状态，防组长把「没看到状态」当成「没事」。
pub fn render_summaries(summaries: &[ThreadSummary], total: usize, project_root: &Path) -> String {
    if summaries.is_empty() {
        return format!(
            "本项目（{}）目前没有任何会话。\n（本列表来自磁盘快照，不含实时运行态。）",
            project_root.display()
        );
    }
    let mut out = format!(
        "本目录（{}）共有 {total} 个会话（含归属本项目的看板卡片；来自磁盘快照，不含实时运行态）：\n",
        project_root.display()
    );
    for s in summaries {
        let title = s.title.as_deref().unwrap_or("(无标题)");
        // 卡片会话与常驻会话在组长眼里是两种东西（一次执行 vs 持续存在），
        // 不标注就只能靠 id 里的 worktree 名去猜。
        let origin = if s.is_kanban_card { " [看板卡]" } else { "" };
        out.push_str(&format!(
            "- {}{origin} 「{title}」 更新 {}（{} 条）",
            s.thread_id, s.updated_at, s.item_count
        ));
        if let Some(last) = &s.last_text {
            out.push_str(&format!(" 最后：{last}"));
        }
        out.push('\n');
    }
    if total > summaries.len() {
        out.push_str(&format!(
            "（共 {total} 个会话，仅显示最近 {} 个。）\n",
            summaries.len()
        ));
    }
    out
}

/// 渲染转录尾部。截断必须披露，否则组长以为看到了全部。
pub fn render_tail(tail: &ThreadTail) -> String {
    let mut out = format!(
        "{} 的转录：共 {} 条，显示最近 {} 条：\n",
        tail.thread_id,
        tail.total_items,
        tail.shown_items.len()
    );
    for line in &tail.shown_items {
        out.push_str(line);
        out.push('\n');
    }
    out
}

use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use yi_agent_core::{Tool, ToolResult};

/// 列出本项目里组长的**手下会话**（磁盘真相，不含实时状态）。
///
/// 持有 `Arc<WorkspaceIndex>` 才能发现看板卡片：卡片活在
/// `.worktrees/<ns>/<slug>` 里，不在项目根的 store 下，没有索引就完全看不见
/// （spec §5.1）。索引在装配期传入、与 `thread/listAll` 用的是同一份。
pub struct LeadListThreadsTool {
    project_root: PathBuf,
    workspaces: std::sync::Arc<crate::workspace_index::WorkspaceIndex>,
}

impl LeadListThreadsTool {
    pub fn new(
        project_root: PathBuf,
        workspaces: std::sync::Arc<crate::workspace_index::WorkspaceIndex>,
    ) -> Self {
        Self {
            project_root,
            workspaces,
        }
    }
}

#[derive(Deserialize)]
struct LeadListArgs {
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait::async_trait]
impl Tool for LeadListThreadsTool {
    fn name(&self) -> &str {
        "lead_list_threads"
    }

    fn description(&self) -> &str {
        "List this project's conversations that you (the lead) are responsible for, including kanban card sessions owned by this project (marked [看板卡]). Shows each thread's id, title, last update time, item count, and its last assistant conclusion. This is a disk-only snapshot and does NOT include live status (running/awaiting approval); re-list when you need a fresher view."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "limit": { "type": "number", "description": "Max threads to list (default 50, max 200)." }
            }
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: LeadListArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let limit = parsed
            .limit
            .unwrap_or(LIST_DEFAULT_LIMIT)
            .min(LIST_MAX_LIMIT);
        match list_summaries_with_workspaces(&self.project_root, &self.workspaces, limit) {
            Ok((rows, total)) => {
                ToolResult::text(render_summaries(&rows, total, &self.project_root))
            }
            Err(e) => ToolResult::error(format!("failed to list threads: {e}")),
        }
    }

    fn metadata(&self) -> yi_agent_core::ToolMetadata {
        yi_agent_core::ToolMetadata {
            read_only: true,
            ..crate::lead_memory::lead_memory_metadata()
        }
    }
}

/// 读某个手下会话的**转录尾部**（最近的来往）。
pub struct LeadReadThreadTool {
    project_root: PathBuf,
    workspaces: std::sync::Arc<crate::workspace_index::WorkspaceIndex>,
}

impl LeadReadThreadTool {
    pub fn new(
        project_root: PathBuf,
        workspaces: std::sync::Arc<crate::workspace_index::WorkspaceIndex>,
    ) -> Self {
        Self {
            project_root,
            workspaces,
        }
    }
}

#[derive(Deserialize)]
struct LeadReadArgs {
    thread_id: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait::async_trait]
impl Tool for LeadReadThreadTool {
    fn name(&self) -> &str {
        "lead_read_thread"
    }

    fn description(&self) -> &str {
        "Read the tail of one of this project's conversation transcripts (the most recent items), including kanban card sessions owned by this project. Use it to see what a thread actually delivered or where it got stuck. Threads belonging to other projects are refused. Returns only the most recent items, and says how many were omitted."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string", "description": "The thread id to read (must belong to this project)." },
                "limit": { "type": "number", "description": "Max items to return (default 20, max 50)." }
            },
            "required": ["thread_id"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: LeadReadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let limit = parsed
            .limit
            .unwrap_or(READ_DEFAULT_ITEMS)
            .min(READ_MAX_ITEMS);
        match read_tail_with_workspaces(
            &self.project_root,
            &self.workspaces,
            &parsed.thread_id,
            limit,
        ) {
            Ok(Some(tail)) => ToolResult::text(render_tail(&tail)),
            Ok(None) => ToolResult::error(format!(
                "no such thread in this project: {} (it may belong to another project)",
                parsed.thread_id
            )),
            Err(e) => ToolResult::error(format!("failed to read thread: {e}")),
        }
    }

    fn metadata(&self) -> yi_agent_core::ToolMetadata {
        yi_agent_core::ToolMetadata {
            read_only: true,
            ..crate::lead_memory::lead_memory_metadata()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_store::{LEAD_ROLE, ThreadMeta, ThreadMode, ThreadStore};

    fn meta(id: &str, title: Option<&str>, updated_at: i64, role: Option<&str>) -> ThreadMeta {
        ThreadMeta {
            thread_id: id.into(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at,
            title: title.map(str::to_string),
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            sandbox_baseline: None,
            forked_from: None,

            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: role.map(str::to_string),
            content_epoch: 0,
            last_item_id: None,
        }
    }

    #[test]
    fn list_skips_the_lead_itself_but_counts_the_rest() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        store.create(&meta("t-a", Some("A"), 10, None)).unwrap();
        store.create(&meta("t-b", Some("B"), 20, None)).unwrap();
        store
            .create(&meta("lead-1", Some("组长"), 30, Some(LEAD_ROLE)))
            .unwrap();

        let (rows, total) = list_summaries_with_workspaces(
            dir.path(),
            &crate::test_support::empty_workspace_index(),
            50,
        )
        .expect("list");
        assert_eq!(total, 2, "the lead itself must not be counted");
        assert_eq!(rows.len(), 2);
        // 按 updated_at 降序（ThreadStore::list 的既有口径）。
        assert_eq!(rows[0].thread_id, "t-b");
        assert_eq!(rows[1].thread_id, "t-a");
    }

    #[test]
    fn list_reports_the_last_assistant_text_of_each_thread() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        store.create(&meta("t-a", Some("A"), 10, None)).unwrap();
        store
            .append_turn(
                "t-a",
                &crate::thread_store::TurnLine::Turn {
                    items: vec![
                        crate::protocol::Item::UserMessage {
                            id: "user-1".into(),
                            text: "干活".into(),
                            attachments: Vec::new(),
                            images: Vec::new(),
                            links: Vec::new(),
                            quotes: Vec::new(),
                        },
                        crate::protocol::Item::AgentMessage {
                            id: "a-1".into(),
                            text: "已完成，等你验收".into(),
                        },
                    ],
                    usage: None,
                    usage_total: None,
                    messages: Vec::new(),
                    turn_id: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            )
            .unwrap();

        let (rows, _) = list_summaries_with_workspaces(
            dir.path(),
            &crate::test_support::empty_workspace_index(),
            50,
        )
        .expect("list");
        assert_eq!(rows[0].last_text.as_deref(), Some("已完成，等你验收"));
        assert_eq!(rows[0].item_count, 2);
    }

    #[test]
    fn read_tail_returns_the_most_recent_items_and_the_total() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        store.create(&meta("t-a", Some("A"), 10, None)).unwrap();
        for n in 0..5 {
            store
                .append_turn(
                    "t-a",
                    &crate::thread_store::TurnLine::Turn {
                        items: vec![crate::protocol::Item::AgentMessage {
                            id: format!("a-{n}"),
                            text: format!("第 {n} 条"),
                        }],
                        usage: None,
                        usage_total: None,
                        messages: Vec::new(),
                        turn_id: None,
                        started_at: None,
                        completed_at: None,
                        duration_ms: None,
                    },
                )
                .unwrap();
        }
        let tail = read_tail_with_workspaces(
            dir.path(),
            &crate::test_support::empty_workspace_index(),
            "t-a",
            2,
        )
        .expect("read")
        .expect("some");
        assert_eq!(tail.total_items, 5);
        assert_eq!(tail.shown_items.len(), 2);
        // 取尾部：最近两条（第 3、4 条）。
        assert!(
            tail.shown_items[0].contains("第 3 条"),
            "{:?}",
            tail.shown_items
        );
        assert!(
            tail.shown_items[1].contains("第 4 条"),
            "{:?}",
            tail.shown_items
        );
    }

    #[test]
    fn read_tail_returns_none_for_a_thread_outside_this_store() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(
            read_tail_with_workspaces(
                dir.path(),
                &crate::test_support::empty_workspace_index(),
                "not-here",
                20
            )
            .expect("read")
            .is_none()
        );
    }

    #[test]
    fn render_summaries_says_it_carries_no_live_status() {
        let dir = tempfile::TempDir::new().unwrap();
        let rows = vec![ThreadSummary {
            thread_id: "t-a".into(),
            title: Some("A".into()),
            updated_at: 10,
            item_count: 3,
            last_text: Some("等你验收".into()),
            is_kanban_card: false,
        }];
        let out = render_summaries(&rows, 1, dir.path());
        // 首行必须声明这是磁盘快照、不含实时运行态，否则组长会把「没看到状态」
        // 当成「没事」。Task 2 删掉了后台巡检，所以旧文案承诺的「后台唤醒推送」
        // 也不许再出现——那会让组长一直等一个不会来的唤醒。
        assert!(out.contains("不含实时运行态"), "{out}");
        assert!(out.contains("磁盘快照"), "{out}");
        assert!(!out.contains("后台唤醒"), "{out}");
        assert!(out.contains("t-a"));
        assert!(out.contains("等你验收"));
    }

    /// 建一个带 `driver_project` 的卡片会话 meta（看板卡片的落盘形状）。
    fn card_meta(
        id: &str,
        title: Option<&str>,
        updated_at: i64,
        owner: &std::path::Path,
    ) -> ThreadMeta {
        ThreadMeta {
            driver_project: Some(owner.to_string_lossy().to_string()),
            ..meta(id, title, updated_at, None)
        }
    }

    fn temp_index() -> (tempfile::TempDir, crate::workspace_index::WorkspaceIndex) {
        let dir = tempfile::TempDir::new().unwrap();
        let index = crate::workspace_index::WorkspaceIndex::new(dir.path().join("workspaces.json"));
        (dir, index)
    }

    fn append_agent_turn(store: &ThreadStore, id: &str, text: &str) {
        store
            .append_turn(
                id,
                &crate::thread_store::TurnLine::Turn {
                    items: vec![crate::protocol::Item::AgentMessage {
                        id: format!("a-{id}-{text}"),
                        text: text.to_string(),
                    }],
                    usage: None,
                    usage_total: None,
                    messages: Vec::new(),
                    turn_id: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            )
            .unwrap();
    }

    #[test]
    fn list_summaries_includes_owned_kanban_cards_and_excludes_foreign_projects() {
        let project_a = tempfile::TempDir::new().unwrap();
        let project_b = tempfile::TempDir::new().unwrap();
        let worktree_a = tempfile::TempDir::new().unwrap();
        let worktree_b = tempfile::TempDir::new().unwrap();

        let store_a = ThreadStore::new(project_a.path());
        store_a
            .create(&meta("t-a", Some("常驻会话"), 10, None))
            .unwrap();
        store_a
            .create(&meta("lead-a", Some("组长"), 99, Some(LEAD_ROLE)))
            .unwrap();

        let store_b = ThreadStore::new(project_b.path());
        store_b
            .create(&meta("t-b", Some("别的项目"), 20, None))
            .unwrap();

        let store_wt_a = ThreadStore::new(worktree_a.path());
        store_wt_a
            .create(&card_meta("c-a", Some("卡片 A"), 30, project_a.path()))
            .unwrap();

        let store_wt_b = ThreadStore::new(worktree_b.path());
        store_wt_b
            .create(&card_meta("c-b", Some("卡片 B"), 40, project_b.path()))
            .unwrap();

        let (_index_dir, index) = temp_index();
        for dir in [
            project_a.path(),
            project_b.path(),
            worktree_a.path(),
            worktree_b.path(),
        ] {
            index.add(dir).unwrap();
        }

        let (rows, total) =
            list_summaries_with_workspaces(project_a.path(), &index, 50).expect("list");
        let ids: Vec<&str> = rows.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(
            total, 2,
            "only project A's own thread and its card: {ids:?}"
        );
        assert_eq!(ids, vec!["c-a", "t-a"], "descending by updated_at: {ids:?}");

        let card = rows.iter().find(|r| r.thread_id == "c-a").expect("card");
        assert!(card.is_kanban_card, "a card session must be marked as such");
        let normal = rows.iter().find(|r| r.thread_id == "t-a").expect("normal");
        assert!(
            !normal.is_kanban_card,
            "a project-root session is not a card"
        );

        let rendered = render_summaries(&rows, total, project_a.path());
        assert!(rendered.contains("[看板卡]"), "{rendered}");
        // Task 2 删掉了后台巡检,所以这条承诺已不成立,必须消失。
        assert!(
            !rendered.contains("后台唤醒推送"),
            "the old wake-up promise must be gone: {rendered}"
        );
    }

    #[test]
    fn read_tail_reads_owned_kanban_card_and_rejects_foreign_card() {
        let project_a = tempfile::TempDir::new().unwrap();
        let project_b = tempfile::TempDir::new().unwrap();
        let worktree_a = tempfile::TempDir::new().unwrap();
        let worktree_b = tempfile::TempDir::new().unwrap();

        let store_wt_a = ThreadStore::new(worktree_a.path());
        store_wt_a
            .create(&card_meta("c-a", Some("卡片 A"), 30, project_a.path()))
            .unwrap();
        append_agent_turn(&store_wt_a, "c-a", "卡片 A 的结论");

        let store_wt_b = ThreadStore::new(worktree_b.path());
        store_wt_b
            .create(&card_meta("c-b", Some("卡片 B"), 40, project_b.path()))
            .unwrap();
        append_agent_turn(&store_wt_b, "c-b", "别的项目的结论");

        let (_index_dir, index) = temp_index();
        for dir in [
            project_a.path(),
            project_b.path(),
            worktree_a.path(),
            worktree_b.path(),
        ] {
            index.add(dir).unwrap();
        }

        let tail = read_tail_with_workspaces(project_a.path(), &index, "c-a", 20)
            .expect("read")
            .expect("owned card must be readable");
        assert!(
            tail.shown_items.iter().any(|i| i.contains("卡片 A 的结论")),
            "{:?}",
            tail.shown_items
        );

        assert!(
            read_tail_with_workspaces(project_a.path(), &index, "c-b", 20)
                .expect("read")
                .is_none(),
            "another project's card must be invisible"
        );
    }

    #[test]
    fn render_tail_discloses_truncation() {
        let tail = ThreadTail {
            thread_id: "t-a".into(),
            total_items: 50,
            shown_items: vec!["助手：最近一条".into()],
        };
        let out = render_tail(&tail);
        assert!(out.contains("共 50 条"), "{out}");
        assert!(out.contains("最近 1 条"), "{out}");
    }

    #[tokio::test]
    async fn lead_list_threads_tool_reports_the_projects_threads() {
        use yi_agent_core::Tool;
        let dir = tempfile::TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        store.create(&meta("t-a", Some("A"), 10, None)).unwrap();
        let tool = LeadListThreadsTool::new(
            dir.path().to_path_buf(),
            crate::test_support::empty_workspace_index(),
        );
        assert_eq!(tool.name(), "lead_list_threads");
        assert!(tool.metadata().read_only);
        let out = tool.call(serde_json::json!({})).await;
        assert!(!out.is_error, "{out:?}");
        let text = tool_text(&out);
        assert!(text.contains("t-a"), "{text}");
    }

    #[tokio::test]
    async fn lead_read_thread_tool_refuses_a_thread_outside_the_project() {
        use yi_agent_core::Tool;
        let dir = tempfile::TempDir::new().unwrap();
        let tool = LeadReadThreadTool::new(
            dir.path().to_path_buf(),
            crate::test_support::empty_workspace_index(),
        );
        assert_eq!(tool.name(), "lead_read_thread");
        let out = tool.call(serde_json::json!({ "thread_id": "nope" })).await;
        assert!(out.is_error, "must refuse an unknown thread: {out:?}");
    }

    #[tokio::test]
    async fn lead_read_thread_tool_requires_a_thread_id() {
        use yi_agent_core::Tool;
        let dir = tempfile::TempDir::new().unwrap();
        let tool = LeadReadThreadTool::new(
            dir.path().to_path_buf(),
            crate::test_support::empty_workspace_index(),
        );
        let out = tool.call(serde_json::json!({})).await;
        assert!(out.is_error);
    }

    /// 从 `ToolResult` 里取纯文本（与既有测试同款小工具）。
    fn tool_text(result: &yi_agent_core::ToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|b| match b {
                yi_agent_core::ContentBlock::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
