//! SQLite-backed IM message & context store (`<threads_dir>/threads.db`).
//!
//! Separates display `thread_items` (indexed by `(thread_id, seq)` and
//! `(thread_id, item_id)`) from latest-only LLM `thread_context` (`messages_json`),
//! so paginated reads never deserialize conversation context snapshots.
//!
use std::io;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};
use yi_agent_core::Message;

use crate::protocol::Item;
use crate::server::item_id;
use crate::thread_store::{TurnLine, TurnUsage, UsageTotals};

#[derive(Debug)]
pub(crate) struct DbPageResult {
    pub items: Vec<Item>,
    pub has_older: bool,
    pub total_count: usize,
    pub anchor_missing: bool,
    pub usage: Option<TurnUsage>,
    pub totals: UsageTotals,
}

#[derive(Debug)]
pub(crate) struct DbFullThread {
    pub items: Vec<Item>,
    pub messages: Vec<Message>,
    pub usage: Option<TurnUsage>,
    pub totals: UsageTotals,
    pub has_rows: bool,
}

pub(crate) struct ThreadDb {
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
) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for row in rows {
        let raw = row.map_err(db_err)?;
        match serde_json::from_str::<Item>(&raw) {
            Ok(it) => items.push(it),
            Err(e) if strict => return Err(json_err(e)),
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
) -> io::Result<(Vec<Item>, bool)> {
    let mut raw_desc: Vec<String> = Vec::new();
    for row in rows {
        raw_desc.push(row.map_err(db_err)?);
    }
    let has_older = raw_desc.len() > limit;
    if has_older {
        raw_desc.truncate(limit);
    }
    raw_desc.reverse();
    let items = decode_items(raw_desc.into_iter().map(Ok), thread_id, false)?;
    Ok((items, has_older))
}

impl ThreadDb {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn exists(&self) -> bool {
        self.path.exists()
    }

    fn open_conn(&self) -> io::Result<Connection> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&self.path).map_err(db_err)?;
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
             );",
        )
        .map_err(db_err)?;
        Ok(conn)
    }

    pub(crate) fn append_turn(&self, thread_id: &str, turn: &TurnLine) -> io::Result<()> {
        let mut conn = self.open_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let TurnLine::Turn {
            items,
            usage,
            usage_total,
            messages,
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

        tx.commit().map_err(db_err)
    }

    /// Idempotent migration write: inserts legacy turns only if this thread
    /// has no rows in `thread_items` and `thread_context` yet.
    pub(crate) fn migrate_if_empty(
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
    ) -> io::Result<(Option<TurnUsage>, UsageTotals)> {
        let row: Option<(Option<String>, String)> = conn
            .query_row(
                "SELECT usage_json, totals_json FROM thread_context WHERE thread_id = ?1",
                params![thread_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((u_raw, t_raw)) => {
                let usage = u_raw.and_then(|s| serde_json::from_str::<TurnUsage>(&s).ok());
                let totals = serde_json::from_str::<UsageTotals>(&t_raw).unwrap_or_default();
                Ok((usage, totals))
            }
            None => Ok((None, UsageTotals::default())),
        }
    }

    fn count_items(conn: &Connection, thread_id: &str) -> io::Result<usize> {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM thread_items WHERE thread_id = ?1",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(count.max(0) as usize)
    }

    fn find_anchor_seq(
        conn: &Connection,
        thread_id: &str,
        target_id: &str,
    ) -> io::Result<Option<i64>> {
        conn.query_row(
            "SELECT seq FROM thread_items
             WHERE thread_id = ?1 AND item_id = ?2
             ORDER BY seq ASC LIMIT 1",
            params![thread_id, target_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)
    }

    pub(crate) fn read_tail(&self, thread_id: &str, limit: usize) -> io::Result<DbPageResult> {
        let conn = self.open_conn()?;
        let (usage, totals) = Self::read_usage_and_totals(&conn, thread_id)?;
        let total_count = Self::count_items(&conn, thread_id)?;
        let fetch = (limit as i64).saturating_add(1);
        let mut stmt = conn
            .prepare_cached(
                "SELECT item_json FROM thread_items
                 WHERE thread_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id, fetch], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let (items, has_older) = decode_desc_page(rows, thread_id, limit)?;
        Ok(DbPageResult {
            items,
            has_older,
            total_count,
            anchor_missing: false,
            usage,
            totals,
        })
    }

    pub(crate) fn read_before(
        &self,
        thread_id: &str,
        before_item_id: &str,
        limit: usize,
    ) -> io::Result<DbPageResult> {
        let conn = self.open_conn()?;
        let (usage, totals) = Self::read_usage_and_totals(&conn, thread_id)?;
        let total_count = Self::count_items(&conn, thread_id)?;
        let Some(anchor_seq) = Self::find_anchor_seq(&conn, thread_id, before_item_id)? else {
            return Ok(DbPageResult {
                items: Vec::new(),
                has_older: false,
                total_count,
                anchor_missing: true,
                usage,
                totals,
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
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id, anchor_seq, fetch], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_err)?;
        let (items, has_older) = decode_desc_page(rows, thread_id, limit)?;
        Ok(DbPageResult {
            items,
            has_older,
            total_count,
            anchor_missing: false,
            usage,
            totals,
        })
    }

    pub(crate) fn read_after(
        &self,
        thread_id: &str,
        after_item_id: &str,
        fallback_limit: Option<usize>,
    ) -> io::Result<DbPageResult> {
        let conn = self.open_conn()?;
        let Some(anchor_seq) = Self::find_anchor_seq(&conn, thread_id, after_item_id)? else {
            return match fallback_limit {
                Some(l) => self.read_tail(thread_id, l),
                None => self.read_all_items(thread_id),
            };
        };
        let (usage, totals) = Self::read_usage_and_totals(&conn, thread_id)?;
        let total_count = Self::count_items(&conn, thread_id)?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT item_json FROM thread_items
                 WHERE thread_id = ?1 AND seq > ?2
                 ORDER BY seq ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id, anchor_seq], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let items = decode_items(rows, thread_id, false)?;
        Ok(DbPageResult {
            items,
            has_older: false,
            total_count,
            anchor_missing: false,
            usage,
            totals,
        })
    }

    pub(crate) fn read_all_items(&self, thread_id: &str) -> io::Result<DbPageResult> {
        let conn = self.open_conn()?;
        let (usage, totals) = Self::read_usage_and_totals(&conn, thread_id)?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT item_json FROM thread_items
                 WHERE thread_id = ?1
                 ORDER BY seq ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![thread_id], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let items = decode_items(rows, thread_id, false)?;
        let total_count = items.len();
        Ok(DbPageResult {
            items,
            has_older: false,
            total_count,
            anchor_missing: false,
            usage,
            totals,
        })
    }

    /// Usage/totals plus the row count, with no items decoded.
    ///
    /// `read_items_page` needs the scalar context columns and `COUNT(*)` for its
    /// bookkeeping even on branches whose items come entirely from the
    /// uncommitted partial or not at all. Reading them without touching
    /// `item_json` (let alone `messages_json`) keeps those branches cheap.
    pub(crate) fn read_page_meta(&self, thread_id: &str) -> io::Result<DbPageResult> {
        let conn = self.open_conn()?;
        let (usage, totals) = Self::read_usage_and_totals(&conn, thread_id)?;
        let total_count = Self::count_items(&conn, thread_id)?;
        Ok(DbPageResult {
            items: Vec::new(),
            has_older: false,
            total_count,
            anchor_missing: false,
            usage,
            totals,
        })
    }

    pub(crate) fn load_full(&self, thread_id: &str, strict: bool) -> io::Result<DbFullThread> {
        if !self.exists() {
            return Ok(DbFullThread {
                items: Vec::new(),
                messages: Vec::new(),
                usage: None,
                totals: UsageTotals::default(),
                has_rows: false,
            });
        }
        let conn = self.open_conn()?;
        let (saw_item_row, items) = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT item_json FROM thread_items
                     WHERE thread_id = ?1
                     ORDER BY seq ASC",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![thread_id], |r| r.get::<_, String>(0))
                .map_err(db_err)?;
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
            .map_err(db_err)?;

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

        Ok(DbFullThread {
            items,
            messages,
            usage,
            totals,
            has_rows,
        })
    }

    pub(crate) fn contains_item_id(&self, thread_id: &str, target_id: &str) -> io::Result<bool> {
        if !self.exists() {
            return Ok(false);
        }
        let conn = self.open_conn()?;
        Ok(Self::find_anchor_seq(&conn, thread_id, target_id)?.is_some())
    }

    pub(crate) fn has_thread_data(&self, thread_id: &str) -> io::Result<bool> {
        if !self.exists() {
            return Ok(false);
        }
        let conn = self.open_conn()?;
        let has_items: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_items WHERE thread_id = ?1 LIMIT 1)",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if has_items {
            return Ok(true);
        }
        let has_ctx: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_context WHERE thread_id = ?1 LIMIT 1)",
                params![thread_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(has_ctx)
    }

    pub(crate) fn delete_thread(&self, thread_id: &str) -> io::Result<bool> {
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
        tx.commit().map_err(db_err)?;
        Ok(n1 > 0 || n2 > 0)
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
}
