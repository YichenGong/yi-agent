//! SQLite-backed IM message & context store (`<threads_dir>/threads.db`).
//!
//! Private collaborator of [`super::ThreadStore`]: nothing outside `thread_store`
//! reaches into the raw database API except through [`super::TranscriptScan`].
//!
//! Separates display `thread_items` (indexed by `(thread_id, seq)` and
//! `(thread_id, item_id)`) from latest-only LLM `thread_context` (`messages_json`),
//! so paginated reads never deserialize conversation context snapshots.
//!
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use yi_agent_core::Message;

use super::{TurnLine, TurnTimingRecord, TurnUsage, UsageTotals};
use crate::protocol::{Item, item_id};

/// How many newest rows [`ThreadDb::scan`] will walk looking for the last
/// non-empty agent message before giving up.
///
/// A thread whose tail is a long run of tool calls (or whose items are all
/// user/system) would otherwise make the lead's `list_threads` scan the whole
/// transcript — exactly the unbounded read this card removes. Giving up
/// degrades the summary to "no last text", which is the same outcome as the old
/// streaming reader hitting its own limit.
const LAST_AGENT_TEXT_SCAN_LIMIT: usize = 400;

/// A bounded, display-only scan of one thread: item count, last agent text, and
/// optionally the newest `keep_tail` items.
///
/// Deliberately never touches `messages_json`: this backs the lead's read-only
/// tools, which must not pay for the conversation-context snapshots.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct TranscriptScan {
    pub total_items: usize,
    pub last_agent_text: Option<String>,
    /// Oldest→newest, at most `keep_tail` entries.
    pub tail_items: Vec<Item>,
}

/// Open an existing database strictly read-only.
///
/// `Ok(None)` when the file does not exist: the side parent resolver and `lead_index` are
/// read-only observers, and a cold read of an untouched workspace must not
/// create `threads.db`. Never runs the `CREATE TABLE` batch — a schema that
/// predates a column has to surface as an error, not be silently "repaired".
///
/// WAL handling, because a cold read must also not *create* files:
/// - No `-wal` beside the database ⇒ every connection closed cleanly, so the WAL
///   was checkpointed into the main file. Open with `immutable=1`, which reads
///   the file alone: no `-shm`, no `-wal`, nothing written.
/// - `-wal` present ⇒ a live writer may hold committed data there. `immutable=1`
///   would silently skip it and hand back a stale history, so fall back to a
///   normal read-only open. That does create the `-shm`/`-wal` sidecars (SQLite
///   needs them to read a WAL), which is the safe trade: correct over pristine.
pub(super) fn open_read_only(path: &Path) -> io::Result<Option<Connection>> {
    if !path.exists() {
        return Ok(None);
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if !wal_path(path).exists() {
        flags |= OpenFlags::SQLITE_OPEN_URI;
    }
    let target: std::borrow::Cow<'_, Path> = if flags.contains(OpenFlags::SQLITE_OPEN_URI) {
        // Percent-encode so a path containing `?` or `#` still parses as a URI.
        let encoded: String = path
            .to_string_lossy()
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                    (b as char).to_string()
                }
                other => format!("%{other:02X}"),
            })
            .collect();
        std::borrow::Cow::Owned(std::path::PathBuf::from(format!(
            "file:{encoded}?immutable=1"
        )))
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    // The file can disappear between the check and the open; treat that as "no
    // database" rather than as a hard failure.
    match Connection::open_with_flags(&*target, flags) {
        Ok(conn) => {
            // A read-only connection still parses `-wal`; set the same busy
            // timeout the writer uses so a checkpoint in progress parks instead
            // of failing.
            conn.busy_timeout(std::time::Duration::from_millis(5000))
                .map_err(db_err)?;
            Ok(Some(conn))
        }
        Err(_) if !path.exists() => Ok(None),
        Err(e) => Err(db_err(e)),
    }
}

fn wal_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push("-wal");
    PathBuf::from(name)
}

/// Databases whose schema (`WAL` + the four `CREATE TABLE/INDEX` statements)
/// this process has already initialized.
///
/// Re-running the DDL batch on every write connection turned every read into a
/// write transaction; a path is only trusted while the database file still
/// exists, so a deleted or recreated database is initialized again.
static INITIALIZED_DBS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Test-only tally of how many times the full DDL batch ran, per database path.
///
/// Proves that concurrent first connections on a fresh database initialize the
/// schema exactly once rather than each running the batch.
#[cfg(test)]
static DDL_INIT_RUNS: LazyLock<Mutex<std::collections::HashMap<PathBuf, usize>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
fn record_ddl_init(path: &Path) {
    *DDL_INIT_RUNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(path.to_path_buf())
        .or_insert(0) += 1;
}

/// Open an existing database strictly read-only for the production read path.
///
/// Unlike [`open_read_only`], the connection is never opened with
/// `?immutable=1`: that snapshot would silently miss rows a live writer has
/// committed to `-wal` since the reader connected. `Ok(None)` when the file
/// does not exist, so a cold read never creates an empty `threads.db`.
fn open_read_only_live(path: &Path) -> io::Result<Option<Connection>> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    // The file can disappear between the check and the open; treat that as "no
    // database" rather than as a hard failure.
    match Connection::open_with_flags(path, flags) {
        Ok(conn) => {
            conn.busy_timeout(std::time::Duration::from_millis(5000))
                .map_err(db_err)?;
            Ok(Some(conn))
        }
        Err(_) if !path.exists() => Ok(None),
        Err(e) => Err(db_err(e)),
    }
}

/// Whether `err` is SQLite reporting a missing table.
///
/// A database file that exists but has no schema yet (an empty file left by
/// something outside this module) must read as "no data", not as an error.
fn is_no_such_table(err: &rusqlite::Error) -> bool {
    matches!(err, rusqlite::Error::SqliteFailure(..)) && err.to_string().contains("no such table")
}

/// Error of the internal read helpers.
///
/// "The database exists but has no schema yet" is its own variant rather than
/// something sniffed back out of an [`io::Error`]'s kind or message, so
/// `with_read_conn` can degrade it to `Ok(None)` without any string matching.
#[derive(Debug)]
enum ReadError {
    /// SQLite reported `no such table`: the database has no schema yet.
    NoSchema(io::Error),
    /// Any other failure.
    Db(io::Error),
}

impl ReadError {
    /// Classify a read-path `rusqlite` error. Both variants keep the exact
    /// `"thread db error: ..."` message [`db_err`] produces.
    fn from_sqlite(err: rusqlite::Error) -> Self {
        let no_schema = is_no_such_table(&err);
        let io = db_err(err);
        if no_schema {
            Self::NoSchema(io)
        } else {
            Self::Db(io)
        }
    }

    /// Collapse back to an [`io::Error`].
    fn into_io(self) -> io::Error {
        match self {
            Self::NoSchema(io) | Self::Db(io) => io,
        }
    }
}

impl From<io::Error> for ReadError {
    fn from(err: io::Error) -> Self {
        Self::Db(err)
    }
}

/// Result of the internal read helpers: [`ReadError::NoSchema`] lets
/// [`ThreadDb::with_read_conn`] degrade a schema-less database to "no data".
type ReadResult<T> = Result<T, ReadError>;

/// Map a read-path `rusqlite` error into [`ReadError`].
fn read_err(err: rusqlite::Error) -> ReadError {
    ReadError::from_sqlite(err)
}

#[derive(Debug)]
pub(super) struct DbPageResult {
    pub items: Vec<Item>,
    pub has_older: bool,
    pub total_count: usize,
    pub anchor_missing: bool,
    pub usage: Option<TurnUsage>,
    pub totals: UsageTotals,
    pub turn_timings: Vec<TurnTimingRecord>,
}

impl DbPageResult {
    /// No database (or no schema yet) — every field at its empty value.
    pub(super) fn empty() -> Self {
        Self {
            items: Vec::new(),
            has_older: false,
            total_count: 0,
            anchor_missing: false,
            usage: None,
            totals: UsageTotals::default(),
            turn_timings: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub(super) struct DbFullThread {
    pub items: Vec<Item>,
    pub messages: Vec<Message>,
    pub usage: Option<TurnUsage>,
    pub totals: UsageTotals,
    pub has_rows: bool,
    pub turn_timings: Vec<TurnTimingRecord>,
}

impl DbFullThread {
    /// No database at all — every field at its empty value.
    pub(super) fn empty() -> Self {
        Self {
            items: Vec::new(),
            messages: Vec::new(),
            usage: None,
            totals: UsageTotals::default(),
            has_rows: false,
            turn_timings: Vec::new(),
        }
    }
}

pub(super) struct ThreadDb {
    path: PathBuf,
}

fn db_err(e: rusqlite::Error) -> io::Error {
    io::Error::other(format!("thread db error: {e}"))
}

fn json_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// Decode a stream of `item_json` column values into `Item`s.
///
/// `strict` is the one behavioural difference between readers: the tolerant
/// callers (`load`, `read_items_page`) skip a corrupt row and log it, while the
/// strict caller (`restore_for_driver`) must surface the error rather than hand
/// back a silently shortened history.
fn decode_items(
    rows: impl Iterator<Item = rusqlite::Result<String>>,
    thread_id: &str,
    strict: bool,
) -> ReadResult<Vec<Item>> {
    let mut items = Vec::new();
    for row in rows {
        let raw = row.map_err(read_err)?;
        match serde_json::from_str::<Item>(&raw) {
            Ok(it) => items.push(it),
            Err(e) if strict => return Err(json_err(e).into()),
            Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
        }
    }
    Ok(items)
}

/// Decode `count` rows into newest-first order, reporting whether an extra row
/// was fetched (i.e. whether history older than the window exists).
///
/// The queries that page backwards fetch `limit + 1` rows on purpose; that extra
/// row answers `has_older` without a second `COUNT` and is then dropped.
fn decode_desc_page(
    rows: impl Iterator<Item = rusqlite::Result<String>>,
    thread_id: &str,
    limit: usize,
) -> ReadResult<(Vec<Item>, bool)> {
    let mut raw_desc: Vec<String> = Vec::new();
    for row in rows {
        raw_desc.push(row.map_err(read_err)?);
    }
    let has_older = raw_desc.len() > limit;
    if has_older {
        raw_desc.truncate(limit);
    }
    raw_desc.reverse();
    let items = decode_items(raw_desc.into_iter().map(Ok), thread_id, false)?;
    Ok((items, has_older))
}

/// Whether `thread_id` has any row in either table, over an already-open
/// read-only connection.
///
/// A database that exists but has no schema yet reads as "no rows" (same
/// degradation [`ThreadDb::with_read_conn`] gives every other read path), so the
/// caller can keep zero-side-effect "is this thread known" probing on the
/// read-only connection instead of falling back to the live-open `exists`.
pub(super) fn has_thread_data_on_readonly(conn: &Connection, thread_id: &str) -> io::Result<bool> {
    match has_thread_data_on(conn, thread_id) {
        Ok(found) => Ok(found),
        Err(ReadError::NoSchema(_)) => Ok(false),
        Err(ReadError::Db(e)) => Err(e),
    }
}

/// Whether this thread has any row in either table, over an open connection.
fn has_thread_data_on(conn: &Connection, thread_id: &str) -> ReadResult<bool> {
    let has_items: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM thread_items WHERE thread_id = ?1 LIMIT 1)",
            params![thread_id],
            |r| r.get(0),
        )
        .map_err(read_err)?;
    if has_items {
        return Ok(true);
    }
    let has_ctx: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM thread_context WHERE thread_id = ?1 LIMIT 1)",
            params![thread_id],
            |r| r.get(0),
        )
        .map_err(read_err)?;
    Ok(has_ctx)
}

/// Bounded, display-only scan used by `lead_index`.
///
/// Loose decode (a corrupt row is skipped and logged, matching `read_log`), and
/// never reads `messages_json`.
pub(super) fn scan(
    conn: &Connection,
    thread_id: &str,
    keep_tail: usize,
) -> io::Result<TranscriptScan> {
    let total_items: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM thread_items WHERE thread_id = ?1",
            params![thread_id],
            |r| r.get(0),
        )
        .map_err(db_err)?;

    let last_agent_text = {
        let mut stmt = conn
            .prepare_cached(
                "SELECT item_json FROM thread_items
                 WHERE thread_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id, LAST_AGENT_TEXT_SCAN_LIMIT as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_err)?;
        let mut found = None;
        for row in rows {
            let raw = row.map_err(db_err)?;
            match serde_json::from_str::<Item>(&raw) {
                Ok(Item::AgentMessage { text, .. }) if !text.trim().is_empty() => {
                    found = Some(text);
                    break;
                }
                Ok(_) => {}
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }
        found
    };

    let tail_items = if keep_tail == 0 {
        Vec::new()
    } else {
        let mut stmt = conn
            .prepare_cached(
                "SELECT item_json FROM thread_items
                 WHERE thread_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id, keep_tail as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_err)?;
        let (items, _) =
            decode_desc_page(rows, thread_id, keep_tail).map_err(ReadError::into_io)?;
        items
    };

    Ok(TranscriptScan {
        total_items: total_items.max(0) as usize,
        last_agent_text,
        tail_items,
    })
}

/// 迁移前的 `.jsonl` 流式只读扫描：逐行读，绝不把整份转录读进内存。
///
/// 损坏/不可读行跳过并记 stderr（与 `ThreadStore::read_log` 的宽容口径
/// 一致）；文件缺失视为空。**只读**：绝不改名、绝不写 SQLite。
pub(super) fn scan_legacy_log(path: &Path, keep_tail: usize) -> io::Result<TranscriptScan> {
    use std::collections::VecDeque;
    use std::io::BufRead;

    let mut total_items = 0usize;
    let mut last_agent_text: Option<String> = None;
    let mut tail: VecDeque<Item> = VecDeque::new();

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
                let TurnLine::Turn { items, .. } = match serde_json::from_str::<TurnLine>(&line) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("[app-server] skipping corrupt transcript line: {e}");
                        continue;
                    }
                };
                for item in items {
                    total_items += 1;
                    if let Item::AgentMessage { text, .. } = &item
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
        Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    Ok(TranscriptScan {
        total_items,
        last_agent_text,
        tail_items: tail.into_iter().collect(),
    })
}

impl ThreadDb {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(super) fn exists(&self) -> bool {
        self.path.exists()
    }

    fn open_conn(&self) -> io::Result<Connection> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Hold the guard across the marker check, the open and the DDL batch so
        // concurrent first connections on a fresh database cannot both see
        // `already_init == false` and each run the full batch. It is dropped
        // before returning, so only the one-time init is serialized.
        let mut initialized = INITIALIZED_DBS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The marker is only trusted while the file still exists: a deleted or
        // recreated database must get the full DDL batch again.
        let already_init = self.path.exists() && initialized.contains(&self.path);
        let conn = Connection::open(&self.path).map_err(db_err)?;
        if already_init {
            conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;")
                .map_err(db_err)?;
        } else {
            initialized.remove(&self.path);
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA busy_timeout = 5000;
                 CREATE TABLE IF NOT EXISTS thread_items (
                     thread_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     item_id TEXT,
                     item_json TEXT NOT NULL,
                     PRIMARY KEY (thread_id, seq)
                 );
                 CREATE INDEX IF NOT EXISTS idx_thread_items_item_id
                     ON thread_items (thread_id, item_id)
                     WHERE item_id IS NOT NULL;
                 CREATE TABLE IF NOT EXISTS thread_context (
                     thread_id TEXT PRIMARY KEY,
                     messages_json TEXT NOT NULL,
                     usage_json TEXT,
                     totals_json TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS thread_turn_timings (
                     thread_id TEXT NOT NULL,
                     turn_id TEXT NOT NULL,
                     started_at INTEGER NOT NULL,
                     completed_at INTEGER NOT NULL,
                     duration_ms INTEGER NOT NULL,
                     PRIMARY KEY (thread_id, turn_id)
                 );",
            )
            .map_err(db_err)?;
            #[cfg(test)]
            record_ddl_init(&self.path);
            initialized.insert(self.path.clone());
        }
        drop(initialized);
        Ok(conn)
    }

    /// Run a read-path query on a read-only connection.
    ///
    /// `Ok(None)` when the database file does not exist or has no schema yet
    /// ([`ReadError::NoSchema`]): callers turn that into their empty result.
    /// Every other error is surfaced. Never creates the file and never runs
    /// DDL.
    fn with_read_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> ReadResult<T>,
    ) -> io::Result<Option<T>> {
        let Some(conn) = open_read_only_live(&self.path)? else {
            return Ok(None);
        };
        match f(&conn) {
            Ok(value) => Ok(Some(value)),
            Err(ReadError::NoSchema(_)) => Ok(None),
            Err(ReadError::Db(e)) => Err(e),
        }
    }

    pub(super) fn append_turn(&self, thread_id: &str, turn: &TurnLine) -> io::Result<()> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let TurnLine::Turn {
            items,
            usage,
            usage_total,
            messages,
            turn_id,
            started_at,
            completed_at,
            duration_ms,
        } = turn;

        let mut next_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM thread_items WHERE thread_id = ?1",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;

        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO thread_items (thread_id, seq, item_id, item_json)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(db_err)?;
            for it in items {
                next_seq += 1;
                let iid = item_id(it);
                let raw = serde_json::to_string(it).map_err(json_err)?;
                stmt.execute(params![thread_id, next_seq, iid, raw])
                    .map_err(db_err)?;
            }
        }

        let existing_ctx: Option<(String, Option<String>, String)> = tx
            .query_row(
                "SELECT messages_json, usage_json, totals_json
                 FROM thread_context WHERE thread_id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(db_err)?;

        let mut totals = existing_ctx
            .as_ref()
            .and_then(|(_, _, t)| serde_json::from_str::<UsageTotals>(t).ok())
            .unwrap_or_default();
        if let Some(total) = usage_total {
            totals.add_turn_usage(total);
        } else if let Some(last) = usage {
            totals.add_turn_usage(last);
        }

        let messages_json = if !messages.is_empty() {
            serde_json::to_string(messages).map_err(json_err)?
        } else {
            existing_ctx
                .as_ref()
                .map(|(m, _, _)| m.clone())
                .unwrap_or_else(|| "[]".to_string())
        };

        let usage_json = match usage {
            Some(u) => Some(serde_json::to_string(u).map_err(json_err)?),
            None => existing_ctx.and_then(|(_, u, _)| u),
        };
        let totals_json = serde_json::to_string(&totals).map_err(json_err)?;

        tx.execute(
            "INSERT INTO thread_context (thread_id, messages_json, usage_json, totals_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(thread_id) DO UPDATE SET
                 messages_json = excluded.messages_json,
                 usage_json = excluded.usage_json,
                 totals_json = excluded.totals_json",
            params![thread_id, messages_json, usage_json, totals_json],
        )
        .map_err(db_err)?;

        // 只有 `turn_id` 与三份计时字段齐全才落库：`thread_turn_timings` 的三列是
        // `NOT NULL`，半份计时（老日志 / 尚未收尾的回合）一律不插行。
        if let Some(rec) = super::TurnTimingRecord::from_turn_fields(
            turn_id.as_deref(),
            *started_at,
            *completed_at,
            *duration_ms,
        ) {
            let completed_at = rec
                .completed_at
                .expect("from_turn_fields guarantees completed_at");
            let duration_ms = rec
                .duration_ms
                .expect("from_turn_fields guarantees duration_ms");
            tx.execute(
                "INSERT OR REPLACE INTO thread_turn_timings
                 (thread_id, turn_id, started_at, completed_at, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    thread_id,
                    rec.turn_id,
                    rec.started_at,
                    completed_at,
                    duration_ms as i64,
                ],
            )
            .map_err(db_err)?;
        }

        tx.commit().map_err(db_err)
    }

    /// 该会话所有已落盘的每回合耗时，按 `started_at ASC` 排序。
    ///
    /// 库里没有这个会话（甚至还没有 `threads.db` 文件）时返回空 `Vec`——冷读
    /// 不该因为查一个可选扩展而创建数据库文件。
    ///
    /// 热路径（`read_items_page` / `load` / `restore_for_driver`）不自开连接：
    /// 它们直接用同一连接里 `DbPageResult` / `DbFullThread` 的 `turn_timings`。
    /// 这个入口留给测试与 `test-support` 观察，与同文件的 `observe_*` 同口径。
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn read_turn_timings(&self, thread_id: &str) -> io::Result<Vec<TurnTimingRecord>> {
        Ok(self
            .with_read_conn(|conn| Self::read_turn_timings_on(conn, thread_id))?
            .unwrap_or_default())
    }

    fn read_turn_timings_on(
        conn: &Connection,
        thread_id: &str,
    ) -> ReadResult<Vec<TurnTimingRecord>> {
        // 老库（本特性之前的 `threads.db`）没有这张表，且只读连接不会跑
        // `CREATE TABLE IF NOT EXISTS`：缺表等同「没有任何 timing」，不是错误。
        let has_table: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'thread_turn_timings')",
                [],
                |r| r.get(0),
            )
            .map_err(read_err)?;
        if !has_table {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare_cached(
                "SELECT turn_id, started_at, completed_at, duration_ms
                 FROM thread_turn_timings
                 WHERE thread_id = ?1
                 ORDER BY started_at ASC, turn_id ASC",
            )
            .map_err(read_err)?;
        let rows = stmt
            .query_map(params![thread_id], |r| {
                let duration_ms: i64 = r.get(3)?;
                Ok(TurnTimingRecord {
                    turn_id: r.get(0)?,
                    started_at: r.get(1)?,
                    completed_at: Some(r.get(2)?),
                    duration_ms: Some(duration_ms.max(0) as u64),
                })
            })
            .map_err(read_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(read_err)
    }

    /// 分叉会话：把源会话的 `thread_turn_timings` 原样复制到新 `thread_id` 下。
    ///
    /// `thread_turn_timings` 以 `thread_id` 为键，不随 `thread_items` 一起复制，
    /// 必须显式搬一次；单事务 `INSERT OR REPLACE` 保证幂等。
    pub(super) fn copy_turn_timings(&self, from: &str, to: &str) -> io::Result<usize> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let copied = tx
            .execute(
                "INSERT OR REPLACE INTO thread_turn_timings
                     (thread_id, turn_id, started_at, completed_at, duration_ms)
                 SELECT ?2, turn_id, started_at, completed_at, duration_ms
                 FROM thread_turn_timings WHERE thread_id = ?1",
                params![from, to],
            )
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(copied)
    }

    /// Idempotent migration write: inserts legacy turns only if this thread
    /// has no rows in `thread_items` and `thread_context` yet.
    pub(super) fn migrate_if_empty(
        &self,
        thread_id: &str,
        items: &[Item],
        messages: &[Message],
        usage: Option<&TurnUsage>,
        totals: &UsageTotals,
    ) -> io::Result<bool> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(db_err)?;

        let has_items: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_items WHERE thread_id = ?1 LIMIT 1)",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        let has_ctx: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_context WHERE thread_id = ?1 LIMIT 1)",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;

        if has_items || has_ctx {
            tx.commit().map_err(db_err)?;
            return Ok(false);
        }

        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO thread_items (thread_id, seq, item_id, item_json)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(db_err)?;
            for (idx, it) in items.iter().enumerate() {
                let seq = (idx as i64) + 1;
                let iid = item_id(it);
                let raw = serde_json::to_string(it).map_err(json_err)?;
                stmt.execute(params![thread_id, seq, iid, raw])
                    .map_err(db_err)?;
            }
        }

        let messages_json = serde_json::to_string(messages).map_err(json_err)?;
        let usage_json = usage
            .map(|u| serde_json::to_string(u).map_err(json_err))
            .transpose()?;
        let totals_json = serde_json::to_string(totals).map_err(json_err)?;

        tx.execute(
            "INSERT INTO thread_context (thread_id, messages_json, usage_json, totals_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![thread_id, messages_json, usage_json, totals_json],
        )
        .map_err(db_err)?;

        tx.commit().map_err(db_err)?;
        Ok(true)
    }

    fn read_usage_and_totals(
        conn: &Connection,
        thread_id: &str,
    ) -> ReadResult<(Option<TurnUsage>, UsageTotals)> {
        let row: Option<(Option<String>, String)> = conn
            .query_row(
                "SELECT usage_json, totals_json FROM thread_context WHERE thread_id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(read_err)?;
        match row {
            Some((u_raw, t_raw)) => {
                let usage = u_raw.and_then(|s| serde_json::from_str::<TurnUsage>(&s).ok());
                let totals = serde_json::from_str::<UsageTotals>(&t_raw).unwrap_or_default();
                Ok((usage, totals))
            }
            None => Ok((None, UsageTotals::default())),
        }
    }

    fn count_items(conn: &Connection, thread_id: &str) -> ReadResult<usize> {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM thread_items WHERE thread_id = ?1",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(read_err)?;
        Ok(count.max(0) as usize)
    }

    fn find_anchor_seq(
        conn: &Connection,
        thread_id: &str,
        target_id: &str,
    ) -> ReadResult<Option<i64>> {
        conn.query_row(
            "SELECT seq FROM thread_items
             WHERE thread_id = ?1 AND item_id = ?2
             ORDER BY seq ASC LIMIT 1",
            params![thread_id, target_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(read_err)
    }

    pub(super) fn read_tail(&self, thread_id: &str, limit: usize) -> io::Result<DbPageResult> {
        Ok(self
            .with_read_conn(|conn| {
                let (usage, totals) = Self::read_usage_and_totals(conn, thread_id)?;
                let total_count = Self::count_items(conn, thread_id)?;
                let fetch = (limit as i64).saturating_add(1);
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT item_json FROM thread_items
                         WHERE thread_id = ?1
                         ORDER BY seq DESC
                         LIMIT ?2",
                    )
                    .map_err(read_err)?;
                let rows = stmt
                    .query_map(params![thread_id, fetch], |r| r.get::<_, String>(0))
                    .map_err(read_err)?;
                let (items, has_older) = decode_desc_page(rows, thread_id, limit)?;
                let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;
                Ok(DbPageResult {
                    items,
                    has_older,
                    total_count,
                    anchor_missing: false,
                    usage,
                    totals,
                    turn_timings,
                })
            })?
            .unwrap_or_else(DbPageResult::empty))
    }

    pub(super) fn read_before(
        &self,
        thread_id: &str,
        before_item_id: &str,
        limit: usize,
    ) -> io::Result<DbPageResult> {
        let found = self.with_read_conn(|conn| {
            let (usage, totals) = Self::read_usage_and_totals(conn, thread_id)?;
            let total_count = Self::count_items(conn, thread_id)?;
            let Some(anchor_seq) = Self::find_anchor_seq(conn, thread_id, before_item_id)? else {
                return Ok(DbPageResult {
                    items: Vec::new(),
                    has_older: false,
                    total_count,
                    anchor_missing: true,
                    usage,
                    totals,
                    turn_timings: Self::read_turn_timings_on(conn, thread_id)?,
                });
            };
            let fetch = (limit as i64).saturating_add(1);
            let mut stmt = conn
                .prepare_cached(
                    "SELECT item_json FROM thread_items
                     WHERE thread_id = ?1 AND seq < ?2
                     ORDER BY seq DESC
                     LIMIT ?3",
                )
                .map_err(read_err)?;
            let rows = stmt
                .query_map(params![thread_id, anchor_seq, fetch], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(read_err)?;
            let (items, has_older) = decode_desc_page(rows, thread_id, limit)?;
            let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;
            Ok(DbPageResult {
                items,
                has_older,
                total_count,
                anchor_missing: false,
                usage,
                totals,
                turn_timings,
            })
        })?;
        // No database (or no schema) means the anchor cannot be in it, exactly
        // as the old write-connection path reported it.
        Ok(found.unwrap_or_else(|| DbPageResult {
            anchor_missing: true,
            ..DbPageResult::empty()
        }))
    }

    pub(super) fn read_after(
        &self,
        thread_id: &str,
        after_item_id: &str,
        fallback_limit: Option<usize>,
    ) -> io::Result<DbPageResult> {
        let found = self.with_read_conn(|conn| {
            let Some(anchor_seq) = Self::find_anchor_seq(conn, thread_id, after_item_id)? else {
                return Ok(None);
            };
            let (usage, totals) = Self::read_usage_and_totals(conn, thread_id)?;
            let total_count = Self::count_items(conn, thread_id)?;
            let mut stmt = conn
                .prepare_cached(
                    "SELECT item_json FROM thread_items
                     WHERE thread_id = ?1 AND seq > ?2
                     ORDER BY seq ASC",
                )
                .map_err(read_err)?;
            let rows = stmt
                .query_map(params![thread_id, anchor_seq], |r| r.get::<_, String>(0))
                .map_err(read_err)?;
            let items = decode_items(rows, thread_id, false)?;
            let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;
            Ok(Some(DbPageResult {
                items,
                has_older: false,
                total_count,
                anchor_missing: false,
                usage,
                totals,
                turn_timings,
            }))
        })?;
        match found.flatten() {
            Some(page) => Ok(page),
            None => match fallback_limit {
                Some(l) => self.read_tail(thread_id, l),
                None => self.read_all_items(thread_id),
            },
        }
    }

    pub(super) fn read_all_items(&self, thread_id: &str) -> io::Result<DbPageResult> {
        Ok(self
            .with_read_conn(|conn| {
                let (usage, totals) = Self::read_usage_and_totals(conn, thread_id)?;
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT item_json FROM thread_items
                         WHERE thread_id = ?1
                         ORDER BY seq ASC",
                    )
                    .map_err(read_err)?;
                let rows = stmt
                    .query_map(params![thread_id], |r| r.get::<_, String>(0))
                    .map_err(read_err)?;
                let items = decode_items(rows, thread_id, false)?;
                let total_count = items.len();
                let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;
                Ok(DbPageResult {
                    items,
                    has_older: false,
                    total_count,
                    anchor_missing: false,
                    usage,
                    totals,
                    turn_timings,
                })
            })?
            .unwrap_or_else(DbPageResult::empty))
    }

    /// Usage/totals plus the row count, with no items decoded.
    ///
    /// `read_items_page` needs the scalar context columns and `COUNT(*)` for its
    /// bookkeeping even on branches whose items come entirely from the
    /// uncommitted partial or not at all. Reading them without touching
    /// `item_json` (let alone `messages_json`) keeps those branches cheap.
    pub(super) fn read_page_meta(&self, thread_id: &str) -> io::Result<DbPageResult> {
        Ok(self
            .with_read_conn(|conn| {
                let (usage, totals) = Self::read_usage_and_totals(conn, thread_id)?;
                let total_count = Self::count_items(conn, thread_id)?;
                let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;
                Ok(DbPageResult {
                    items: Vec::new(),
                    has_older: false,
                    total_count,
                    anchor_missing: false,
                    usage,
                    totals,
                    turn_timings,
                })
            })?
            .unwrap_or_else(DbPageResult::empty))
    }

    pub(super) fn load_full(&self, thread_id: &str, strict: bool) -> io::Result<DbFullThread> {
        Ok(self
            .with_read_conn(|conn| Self::load_full_from(conn, thread_id, strict))?
            .unwrap_or_else(DbFullThread::empty))
    }

    /// The decode half of [`ThreadDb::load_full`], over an already-open
    /// connection.
    ///
    /// Split out so callers that already hold a connection (the `observe_*`
    /// read-only helpers and `with_read_conn`) can reuse the decode half without
    /// reopening the database.
    fn load_full_from(
        conn: &Connection,
        thread_id: &str,
        strict: bool,
    ) -> ReadResult<DbFullThread> {
        let (saw_item_row, items) = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT item_json FROM thread_items
                     WHERE thread_id = ?1
                     ORDER BY seq ASC",
                )
                .map_err(read_err)?;
            let rows = stmt
                .query_map(params![thread_id], |r| r.get::<_, String>(0))
                .map_err(read_err)?;
            let mut saw_item_row = false;
            let items = decode_items(rows.inspect(|_| saw_item_row = true), thread_id, strict)?;
            (saw_item_row, items)
        };

        let ctx_row: Option<(String, Option<String>, String)> = conn
            .query_row(
                "SELECT messages_json, usage_json, totals_json
                 FROM thread_context WHERE thread_id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(read_err)?;

        let has_rows = saw_item_row || ctx_row.is_some();
        let (messages, usage, totals) = match ctx_row {
            Some((m_raw, u_raw, t_raw)) => {
                let messages = if strict {
                    serde_json::from_str::<Vec<Message>>(&m_raw).map_err(json_err)?
                } else {
                    serde_json::from_str::<Vec<Message>>(&m_raw).unwrap_or_default()
                };
                let usage = match u_raw {
                    Some(s) if strict => {
                        Some(serde_json::from_str::<TurnUsage>(&s).map_err(json_err)?)
                    }
                    Some(s) => serde_json::from_str::<TurnUsage>(&s).ok(),
                    None => None,
                };
                let totals = if strict {
                    serde_json::from_str::<UsageTotals>(&t_raw).map_err(json_err)?
                } else {
                    serde_json::from_str::<UsageTotals>(&t_raw).unwrap_or_default()
                };
                (messages, usage, totals)
            }
            None => (Vec::new(), None, UsageTotals::default()),
        };

        let turn_timings = Self::read_turn_timings_on(conn, thread_id)?;

        Ok(DbFullThread {
            items,
            messages,
            usage,
            totals,
            has_rows,
            turn_timings,
        })
    }

    /// Test-only observation over a **read-only** connection.
    ///
    /// The integration harness polls these in tight loops (every 20 ms) while a
    /// live writer is appending. Going through [`ThreadDb::open_conn`] would
    /// re-run the `PRAGMA journal_mode = WAL` + `CREATE TABLE` batch on every
    /// iteration, turning a passive observation into a stream of write
    /// transactions that contend with the very writer it is waiting for — and,
    /// at suite scale, starving unrelated timing-sensitive tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn observe_item_count(&self, thread_id: &str) -> io::Result<usize> {
        let Some(conn) = open_read_only(&self.path)? else {
            return Ok(0);
        };
        Self::count_items(&conn, thread_id).map_err(ReadError::into_io)
    }

    /// See [`ThreadDb::observe_item_count`]. Loose decode, like `load_full(.., false)`.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn observe_full(&self, thread_id: &str) -> io::Result<Option<DbFullThread>> {
        let Some(conn) = open_read_only(&self.path)? else {
            return Ok(None);
        };
        Self::load_full_from(&conn, thread_id, false)
            .map(Some)
            .map_err(ReadError::into_io)
    }

    pub(super) fn contains_item_id(&self, thread_id: &str, target_id: &str) -> io::Result<bool> {
        Ok(self
            .with_read_conn(
                |conn| Ok(Self::find_anchor_seq(conn, thread_id, target_id)?.is_some()),
            )?
            .unwrap_or(false))
    }

    /// Read one item by `(thread_id, item_id)`, for `thread/readItem`.
    ///
    /// Served off `idx_thread_items_item_id`, so it stays O(log N) instead of
    /// deserialising the whole history the way [`ThreadDb::load_full`] does.
    /// A corrupt row surfaces as `InvalidData` rather than `Ok(None)`: the
    /// caller asked for *that* item specifically, so "unreadable" must not be
    /// silently reported as "absent".
    pub(super) fn read_item_by_id(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> io::Result<Option<Item>> {
        Ok(self
            .with_read_conn(|conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT item_json FROM thread_items
                         WHERE thread_id = ?1 AND item_id = ?2
                         ORDER BY seq ASC LIMIT 1",
                    )
                    .map_err(read_err)?;
                let mut rows = stmt
                    .query_map(params![thread_id, item_id], |r| r.get::<_, String>(0))
                    .map_err(read_err)?;
                let Some(raw) = rows.next() else {
                    return Ok(None);
                };
                let raw = raw.map_err(read_err)?;
                serde_json::from_str::<Item>(&raw)
                    .map(Some)
                    .map_err(|e| ReadError::from(json_err(e)))
            })?
            .flatten())
    }

    pub(super) fn has_thread_data(&self, thread_id: &str) -> io::Result<bool> {
        Ok(self
            .with_read_conn(|conn| has_thread_data_on(conn, thread_id))?
            .unwrap_or(false))
    }

    pub(super) fn delete_thread(&self, thread_id: &str) -> io::Result<bool> {
        if !self.exists() {
            return Ok(false);
        }
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let n1 = tx
            .execute(
                "DELETE FROM thread_items WHERE thread_id = ?1",
                params![thread_id],
            )
            .map_err(db_err)?;
        let n2 = tx
            .execute(
                "DELETE FROM thread_context WHERE thread_id = ?1",
                params![thread_id],
            )
            .map_err(db_err)?;
        let n3 = tx
            .execute(
                "DELETE FROM thread_turn_timings WHERE thread_id = ?1",
                params![thread_id],
            )
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(n1 > 0 || n2 > 0 || n3 > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::{ContentBlock, Role};

    fn user_item(i: usize) -> Item {
        Item::UserMessage {
            id: format!("item-{i}"),
            text: format!("msg-{i}"),
            attachments: vec![],
            images: vec![],
            links: Vec::new(),
            quotes: Vec::new(),
        }
    }

    fn turn_with(items: Vec<Item>, msg_text: &str, in_tok: u32) -> TurnLine {
        TurnLine::Turn {
            items,
            usage: Some(TurnUsage {
                model: "test-model".into(),
                input_tokens: in_tok,
                output_tokens: 10,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                prompt_total_tokens: None,
            }),
            usage_total: None,
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text(msg_text.into())],
            }],
            turn_id: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }
    }

    #[test]
    fn append_tail_before_after_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));

        db.append_turn(
            "t1",
            &turn_with((0..5).map(user_item).collect(), "turn1", 100),
        )
        .unwrap();
        db.append_turn(
            "t1",
            &turn_with((5..10).map(user_item).collect(), "turn2", 200),
        )
        .unwrap();

        let tail = db.read_tail("t1", 3).unwrap();
        assert_eq!(tail.items.len(), 3);
        assert_eq!(item_id(&tail.items[0]), Some("item-7"));
        assert_eq!(item_id(&tail.items[2]), Some("item-9"));
        assert!(tail.has_older);
        assert_eq!(tail.total_count, 10);
        assert_eq!(tail.totals.input_tokens, 300);
        assert_eq!(tail.usage.as_ref().unwrap().input_tokens, 200);

        let p1 = db.read_before("t1", "item-7", 4).unwrap();
        assert_eq!(p1.items.len(), 4);
        assert_eq!(item_id(&p1.items[0]), Some("item-3"));
        assert_eq!(item_id(&p1.items[3]), Some("item-6"));
        assert!(p1.has_older);

        let p2 = db.read_before("t1", "item-3", 4).unwrap();
        assert_eq!(p2.items.len(), 3);
        assert_eq!(item_id(&p2.items[0]), Some("item-0"));
        assert!(!p2.has_older);

        let missing = db.read_before("t1", "no-such-id", 4).unwrap();
        assert!(missing.anchor_missing);
        assert!(missing.items.is_empty());

        let after = db.read_after("t1", "item-7", Some(3)).unwrap();
        assert_eq!(after.items.len(), 2);
        assert_eq!(item_id(&after.items[0]), Some("item-8"));
        assert!(!after.has_older);

        let after_missing = db.read_after("t1", "gone", Some(2)).unwrap();
        assert_eq!(after_missing.items.len(), 2);
        assert_eq!(item_id(&after_missing.items[0]), Some("item-8"));
        assert!(after_missing.has_older);

        assert!(db.contains_item_id("t1", "item-4").unwrap());
        assert!(!db.contains_item_id("t1", "nope").unwrap());

        // Latest-only context: only turn2's messages survive.
        let full = db.load_full("t1", true).unwrap();
        assert_eq!(full.items.len(), 10);
        assert_eq!(full.messages.len(), 1);
        assert!(matches!(
            &full.messages[0].content[0],
            ContentBlock::Text(text) if text == "turn2"
        ));
        // Context snapshot is latest-only: usage follows the last turn, totals sum all.
        assert!(full.has_rows);
        assert_eq!(full.usage.as_ref().unwrap().input_tokens, 200);
        assert_eq!(full.totals.input_tokens, 300);

        // A thread nobody ever wrote has no rows at all.
        let empty = db.load_full("never-written", true).unwrap();
        assert!(!empty.has_rows);
        assert!(empty.items.is_empty() && empty.messages.is_empty());

        assert!(db.delete_thread("t1").unwrap());
        assert!(!db.has_thread_data("t1").unwrap());
    }

    /// A fresh store has no DB file yet, so `load_full` takes its `!self.exists()`
    /// early return rather than the `ctx_row == None` branch that
    /// `append_tail_before_after_and_delete` exercises once the file exists.
    #[test]
    fn load_full_on_a_store_without_a_db_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));
        assert!(!db.exists(), "no DB file has been created yet");
        let full = db.load_full("never-written", true).unwrap();
        assert!(full.items.is_empty());
        assert!(full.messages.is_empty());
        assert!(full.usage.is_none());
        assert!(!full.has_rows);
        assert_eq!(full.totals.input_tokens, 0);
    }

    #[test]
    fn migrate_if_empty_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));
        let items: Vec<Item> = (0..3).map(user_item).collect();
        let totals = UsageTotals::default();
        assert!(
            db.migrate_if_empty("t1", &items, &[], None, &totals)
                .unwrap()
        );
        assert!(
            !db.migrate_if_empty("t1", &items, &[], None, &totals)
                .unwrap()
        );
        assert_eq!(db.read_all_items("t1").unwrap().total_count, 3);
    }

    #[test]
    fn read_methods_do_not_create_db_file() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("threads.db");
        let db = ThreadDb::new(db_path.clone());

        assert!(!db.has_thread_data("t1").unwrap());
        assert!(db.read_tail("t1", 10).unwrap().items.is_empty());
        assert!(db.read_before("t1", "item-0", 10).unwrap().items.is_empty());
        assert!(
            db.read_after("t1", "item-0", Some(10))
                .unwrap()
                .items
                .is_empty()
        );
        assert!(db.read_all_items("t1").unwrap().items.is_empty());
        assert!(db.read_page_meta("t1").unwrap().items.is_empty());
        let full = db.load_full("t1", true).unwrap();
        assert!(full.items.is_empty());
        assert!(full.messages.is_empty());
        assert!(!full.has_rows);
        assert!(!db.contains_item_id("t1", "item-0").unwrap());
        assert!(db.read_item_by_id("t1", "item-0").unwrap().is_none());
        assert!(db.read_turn_timings("t1").unwrap().is_empty());
        assert!(
            !db_path.exists(),
            "the read path must never create threads.db"
        );
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = db_path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar = PathBuf::from(sidecar);
            assert!(
                !sidecar.exists(),
                "the read path must not create {}",
                sidecar.display()
            );
        }
    }

    #[test]
    fn read_sees_concurrent_wal_write_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));

        db.append_turn("t1", &turn_with(vec![user_item(0)], "turn1", 100))
            .unwrap();
        let tail = db.read_tail("t1", 10).unwrap();
        assert_eq!(tail.total_count, 1);
        assert_eq!(item_id(&tail.items[0]), Some("item-0"));
        let full = db.load_full("t1", true).unwrap();
        assert_eq!(full.items.len(), 1);
        assert!(matches!(
            &full.messages[0].content[0],
            ContentBlock::Text(text) if text == "turn1"
        ));

        db.append_turn("t1", &turn_with(vec![user_item(1)], "turn2", 200))
            .unwrap();
        let tail = db.read_tail("t1", 10).unwrap();
        assert_eq!(tail.total_count, 2);
        assert_eq!(item_id(&tail.items[1]), Some("item-1"));
        let full = db.load_full("t1", true).unwrap();
        assert_eq!(full.items.len(), 2);
        assert!(matches!(
            &full.messages[0].content[0],
            ContentBlock::Text(text) if text == "turn2"
        ));
    }

    /// A `threads.db` that exists but has no schema yet (a stray 0-byte file)
    /// must read as "no data" rather than erroring or being silently created.
    #[test]
    fn read_methods_treat_an_empty_db_file_as_no_data() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("threads.db");
        std::fs::write(&db_path, b"").unwrap();
        let db = ThreadDb::new(db_path);

        assert!(!db.has_thread_data("t1").unwrap());
        assert!(db.read_tail("t1", 10).unwrap().items.is_empty());
        assert!(db.read_before("t1", "item-0", 10).unwrap().anchor_missing);
        assert!(
            db.read_after("t1", "item-0", Some(10))
                .unwrap()
                .items
                .is_empty()
        );
        assert!(db.read_all_items("t1").unwrap().items.is_empty());
        assert!(db.read_page_meta("t1").unwrap().items.is_empty());
        assert!(!db.load_full("t1", true).unwrap().has_rows);
        assert!(!db.contains_item_id("t1", "item-0").unwrap());
        assert!(db.read_item_by_id("t1", "item-0").unwrap().is_none());
        assert!(db.read_turn_timings("t1").unwrap().is_empty());
    }

    #[test]
    fn schema_init_recovers_if_db_removed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("threads.db");
        let db = ThreadDb::new(db_path.clone());

        db.append_turn("t1", &turn_with(vec![user_item(0)], "turn1", 100))
            .unwrap();

        std::fs::remove_file(&db_path).unwrap();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = db_path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar = PathBuf::from(sidecar);
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).unwrap();
            }
        }

        db.append_turn("t1", &turn_with(vec![user_item(1)], "turn2", 200))
            .unwrap();
        let full = db.load_full("t1", true).unwrap();
        assert!(full.has_rows);
        assert_eq!(full.items.len(), 1);
        assert_eq!(item_id(&full.items[0]), Some("item-1"));
    }

    /// Concurrent first write connections on a fresh database must serialize
    /// the one-time schema init: the marker check, the open and the DDL batch
    /// have to be one critical section, otherwise every racing thread sees
    /// `already_init == false` and re-runs the full batch.
    #[test]
    fn concurrent_open_conn_initializes_schema_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = std::sync::Arc::new(ThreadDb::new(dir.path().join("threads.db")));
        let threads = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let db = std::sync::Arc::clone(&db);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    db.open_conn().map(|_| ())
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .unwrap()
                .expect("concurrent open must succeed");
        }

        let runs = DDL_INIT_RUNS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&db.path)
            .copied()
            .unwrap_or(0);
        assert_eq!(runs, 1, "the full DDL batch must run once per database");

        // The initialized schema is usable for writes and reads.
        db.append_turn("t1", &turn_with(vec![user_item(0)], "turn1", 100))
            .unwrap();
        assert_eq!(db.read_tail("t1", 10).unwrap().total_count, 1);
    }
}
