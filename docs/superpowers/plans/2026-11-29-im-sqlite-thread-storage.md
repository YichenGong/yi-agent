# IM-Style SQLite Thread Storage & Bounded Mobile Paging Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate mobile conversation load timeouts by replacing O(N) `.jsonl` full-file deserialization with an IM-style SQLite `threads.db` (separating indexed `thread_items` from latest-only `thread_context`) with lazy migration, and bounding mobile `thread/readItems` calls to 10 initial / 20 older items.

**Architecture:** Each workspace's `<workdir>/.yi-agent/threads/` gains a WAL-mode `threads.db` with two tables (`thread_items` keyed by `(thread_id, seq)` plus an index on `(thread_id, item_id)`, and `thread_context` storing only the latest `messages`, `usage`, and `totals`). Legacy `<thread_id>.jsonl` files are lazily migrated inside a single SQLite transaction on first access and atomically renamed to `<thread_id>.jsonl.migrated`. `thread/readItems` calls a new `ThreadStore::read_items_page` that queries `thread_items` directly without touching `messages_json`, and the mobile frontend uses dedicated `REMOTE_HISTORY_LIMITS` (`10` initial, `20` page) across all cold-open, paging, running-catchup, and foreground-refresh paths.

**Tech Stack:** Rust (`yi-agent-app-server`, `rusqlite 0.41.1` with `bundled` feature already present in workspace), TypeScript / React (`desktop/src/`), Vitest (`npm test`), Cargo / Nextest (`just ci`).

## Global Constraints

- Do NOT modify `.meta.json` or `.partial.json` file formats or lifecycles.
- Do NOT change `DEFAULT_LIMITS` (`initialSize: 60, pageSize: 200, maxMounted: 400, buffer: 20`) in `desktop/src/lib/transcriptWindow.ts`; desktop (stdio local) behavior must remain unchanged.
- Do NOT introduce new third-party crates beyond `rusqlite = { version = "0.41.1", features = ["bundled", "fallible_uint"] }` (matching `yi-agent-store/Cargo.toml`).
- Do NOT break backward compatibility on `thread/readItems` wire contract (no new required fields).
- Do NOT break `restore_for_driver` strict validation semantics for either unmigrated `.jsonl` or migrated SQLite threads.
- All code commits must pass `cargo fmt --all` and relevant crate tests; final verification must pass `just ci` in `yi-agent-rs/` and `npm test` in `desktop/`.

---

## File Map

- **Create** `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`: Encapsulates SQLite connection setup (WAL, `synchronous = NORMAL`, `busy_timeout = 5000`), schema creation (`thread_items`, `thread_context`), CRUD queries (`append_turn`, `read_items_page`, `load_all`, `contains_item_id`, `has_thread_data`, `delete_thread`, `truncate_thread`, `migrate_from_turns`), and unit tests.
- **Modify** `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`: Add `rusqlite = { version = "0.41.1", features = ["bundled", "fallible_uint"] }`.
- **Modify** `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`: Register `pub(crate) mod thread_db;`.
- **Modify** `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`: Wire `ThreadStore` to `thread_db::ThreadDb`, implement lazy migration (`ensure_migrated`), expose `ReadItemsQuery`, `ReadItemsPage`, and `read_items_page`, and update `append_turn`, `load`, `load_for_activation`, `contains_item_id`, `promote_partial`, `truncate`, `delete`, `log_exists`, `exists`, `fork_thread`, `restore_for_driver`.
- **Modify** `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`: Switch `"thread/readItems"` handler from `load_store.load(&load_tid)` + `slice_read_items` to `load_store.read_items_page(&load_tid, query)`.
- **Modify** `desktop/src/lib/remoteHistory.ts`: Export `REMOTE_HISTORY_LIMITS = { initialSize: 10, pageSize: 20 } as const`.
- **Modify** `desktop/src/App.tsx`: Use `REMOTE_HISTORY_LIMITS` in cold-open, `loadOlderItems`, `anchorMissing` reload, `catchingUp || silentTopUp`, and `onSlotAlive` foreground catch-up, updating pagination state when tail fallback occurs.
- **Modify** `desktop/src/App.test.tsx`: Update/add assertions for `limit: 10` cold-open, `limit: 20` load-older, and bounded `limit: 10` on running/silent catch-up and foreground refresh.

---

### Task 1: Add `rusqlite` dependency and implement `thread_db.rs` SQLite backend

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`

**Interfaces:**
- Consumes: `crate::protocol::Item`, `crate::thread_store::{TurnLine, TurnUsage, UsageTotals}`, `yi_agent_core::Message`, `crate::server::item_id`
- Produces:
  - `pub(crate) struct ThreadDb` with `open(path: &Path) -> io::Result<Self>`
  - `pub(crate) struct DbPageResult { pub items: Vec<Item>, pub has_older: bool, pub total_count: usize, pub anchor_missing: bool, pub usage: Option<TurnUsage>, pub totals: UsageTotals }`
  - `pub(crate) struct DbFullThread { pub items: Vec<Item>, pub messages: Vec<Message>, pub usage: Option<TurnUsage>, pub totals: UsageTotals, pub has_rows: bool }`
  - Methods on `ThreadDb`:
    - `append_turn(&self, thread_id: &str, turn: &TurnLine) -> io::Result<()>`
    - `migrate_if_empty(&self, thread_id: &str, items: &[Item], messages: &[Message], usage: Option<&TurnUsage>, totals: &UsageTotals) -> io::Result<bool>`
    - `read_tail(&self, thread_id: &str, limit: usize) -> io::Result<DbPageResult>`
    - `read_before(&self, thread_id: &str, before_item_id: &str, limit: usize) -> io::Result<DbPageResult>`
    - `read_after(&self, thread_id: &str, after_item_id: &str, fallback_limit: Option<usize>) -> io::Result<DbPageResult>`
    - `read_all_items(&self, thread_id: &str) -> io::Result<DbPageResult>`
    - `load_full(&self, thread_id: &str, strict: bool) -> io::Result<DbFullThread>`
    - `contains_item_id(&self, thread_id: &str, item_id: &str) -> io::Result<bool>`
    - `has_thread_data(&self, thread_id: &str) -> io::Result<bool>`
    - `delete_thread(&self, thread_id: &str) -> io::Result<bool>`

- [ ] **Step 1: Add `rusqlite` to `yi-agent-app-server/Cargo.toml` and declare `mod thread_db` in `src/lib.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml` under `[dependencies]`, add:

```toml
# IM 式会话消息存储（threads.db），与 `yi-agent-store` 复用同一版本与特性集。
rusqlite = { version = "0.41.1", features = ["bundled", "fallible_uint"] }
```

In `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`, add:

```rust
pub(crate) mod thread_db;
```

- [ ] **Step 2: Create `thread_db.rs` with schema, PRAGMAs, and unit tests first (TDD)**

Create `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` containing the structs, `open` + schema initialization, stub/full methods, and comprehensive unit tests:

```rust
//! SQLite-backed IM message & context store (`<threads_dir>/threads.db`).
//!
//! Separates display `thread_items` (indexed by `(thread_id, seq)` and
//! `(thread_id, item_id)`) from latest-only LLM `thread_context` (`messages_json`),
//! so paginated reads never deserialize conversation context snapshots.

use std::io;
use std::path::{Path, PathBuf};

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
        let mut raw_desc = Vec::new();
        for row in rows {
            raw_desc.push(row.map_err(db_err)?);
        }
        let has_older = raw_desc.len() > limit;
        if has_older {
            raw_desc.truncate(limit);
        }
        raw_desc.reverse();
        let mut items = Vec::with_capacity(raw_desc.len());
        for raw in raw_desc {
            match serde_json::from_str::<Item>(&raw) {
                Ok(it) => items.push(it),
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }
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
        let mut raw_desc = Vec::new();
        for row in rows {
            raw_desc.push(row.map_err(db_err)?);
        }
        let has_older = raw_desc.len() > limit;
        if has_older {
            raw_desc.truncate(limit);
        }
        raw_desc.reverse();
        let mut items = Vec::with_capacity(raw_desc.len());
        for raw in raw_desc {
            match serde_json::from_str::<Item>(&raw) {
                Ok(it) => items.push(it),
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }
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
        let mut items = Vec::new();
        for row in rows {
            let raw = row.map_err(db_err)?;
            match serde_json::from_str::<Item>(&raw) {
                Ok(it) => items.push(it),
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }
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
        let mut items = Vec::new();
        for row in rows {
            let raw = row.map_err(db_err)?;
            match serde_json::from_str::<Item>(&raw) {
                Ok(it) => items.push(it),
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }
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
        let mut items = Vec::new();
        let mut saw_item_row = false;
        for row in rows {
            saw_item_row = true;
            let raw = row.map_err(db_err)?;
            match serde_json::from_str::<Item>(&raw) {
                Ok(it) => items.push(it),
                Err(e) if strict => return Err(json_err(e)),
                Err(e) => eprintln!("[app-server] skipping corrupt db item ({thread_id}): {e}"),
            }
        }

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
                    Some(s) if strict => Some(serde_json::from_str::<TurnUsage>(&s).map_err(json_err)?),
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
                content: vec![ContentBlock::Text {
                    text: msg_text.into(),
                }],
            }],
        }
    }

    #[test]
    fn append_tail_before_after_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));

        db.append_turn("t1", &turn_with((0..5).map(user_item).collect(), "turn1", 100))
            .unwrap();
        db.append_turn("t1", &turn_with((5..10).map(user_item).collect(), "turn2", 200))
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
            ContentBlock::Text { text } if text == "turn2"
        ));

        assert!(db.delete_thread("t1").unwrap());
        assert!(!db.has_thread_data("t1").unwrap());
    }

    #[test]
    fn migrate_if_empty_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = ThreadDb::new(dir.path().join("threads.db"));
        let items: Vec<Item> = (0..3).map(user_item).collect();
        let totals = UsageTotals::default();
        assert!(db.migrate_if_empty("t1", &items, &[], None, &totals).unwrap());
        assert!(!db.migrate_if_empty("t1", &items, &[], None, &totals).unwrap());
        assert_eq!(db.read_all_items("t1").unwrap().total_count, 3);
    }
}
```

- [ ] **Step 3: Run `thread_db` unit tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_db::tests`
Expected: PASS (2 tests pass).

- [ ] **Step 4: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/Cargo.toml yi-agent-rs/crates/yi-agent-app-server/src/lib.rs yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs
git commit -m "feat(app-server): add SQLite ThreadDb backend for IM-style item paging"
```

---

### Task 2: Integrate `ThreadDb` and lazy migration into `ThreadStore`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`

**Interfaces:**
- Consumes: `crate::thread_db::{ThreadDb, DbPageResult, DbFullThread}`
- Produces:
  - `pub struct ReadItemsQuery { pub after: Option<String>, pub before: Option<String>, pub limit: Option<usize> }`
  - `pub struct ReadItemsPage { pub items: Vec<Item>, pub has_older: bool, pub oldest_item_id: Option<String>, pub total_count: usize, pub anchor_missing: bool, pub usage: Option<TurnUsage>, pub totals: UsageTotals }`
  - `pub fn ThreadStore::read_items_page(&self, id: &str, query: &ReadItemsQuery) -> io::Result<Option<ReadItemsPage>>`
  - Existing `ThreadStore` methods (`append_turn`, `load`, `load_for_activation`, `contains_item_id`, `promote_partial`, `truncate`, `delete`, `log_exists`, `exists`, `fork_thread`, `restore_for_driver`) transparently backed by SQLite + lazy migration.

- [ ] **Step 1: Add failing tests in `thread_store.rs` for lazy migration and `read_items_page`**

Add tests in `thread_store.rs`'s `#[cfg(test)] mod tests`:
1. `lazy_migration_moves_legacy_jsonl_to_sqlite_and_renames`: writes a raw `<tid>.jsonl` with 2 turns (plus 1 corrupt line) and `<tid>.meta.json`, calls `store.read_items_page(tid, &ReadItemsQuery { after: None, before: None, limit: Some(2) })`, asserts:
   - returns latest 2 items, `has_older == true`, `oldest_item_id` matches;
   - `<tid>.jsonl` no longer exists, `<tid>.jsonl.migrated` exists;
   - `store.load(tid)` returns all items and only the second turn's `messages` (latest-only context);
   - `store.contains_item_id(tid, ...)` returns `true` for migrated item and `false` for unknown item.
2. `read_items_page_merges_uncommitted_partial_and_respects_limit`: appends 5 items via `append_turn`, writes `.partial.json` with 2 uncommitted items, calls `read_items_page` with `limit: Some(3)`, asserts the 3 returned items are `[item-4, partial-0, partial-1]`, `has_older == true`, `total_count == 7`.
3. `read_items_page_before_partial_anchor_bridges_into_sqlite`: with same setup, calls `read_items_page` with `before: Some("partial-1")` and `limit: Some(3)`, asserts `[item-3, item-4, partial-0]` and `has_older == true`.
4. `restore_for_driver_works_after_sqlite_migration`: creates thread, appends turn, calls `restore_for_driver`, asserts `Ok(Some(...))` with items and messages; after `truncate`, `restore_for_driver` rejects meta-only thread with `InvalidData`.

- [ ] **Step 2: Run new tests to verify they fail to compile / fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lazy_migration_moves_legacy_jsonl`
Expected: FAIL (`read_items_page` not found).

- [ ] **Step 3: Implement `ThreadDb` wiring, `ensure_migrated`, and `read_items_page` in `thread_store.rs`**

Key implementation details in `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`:
1. Add fields to `ThreadStore`:
   ```rust
   pub struct ThreadStore {
       root: PathBuf,
       meta_lock: std::sync::Mutex<()>,
       migrate_lock: std::sync::Mutex<()>,
       migrated_checked: std::sync::Mutex<std::collections::HashSet<String>>,
   }
   ```
   Helper `fn db(&self) -> crate::thread_db::ThreadDb { crate::thread_db::ThreadDb::new(self.root.join("threads.db")) }`.
   Helper `fn migrated_log_path(&self, id: &str) -> PathBuf { self.root.join(format!("{id}.jsonl.migrated")) }`.

2. Implement `fn ensure_migrated(&self, id: &str) -> io::Result<()>`:
   - Fast path: lock `migrated_checked`; if `contains(id)` return `Ok(())`.
   - Slow path: lock `migrate_lock`; re-check `migrated_checked`.
   - Check `let log = self.log_path(id);`:
     - If `!log.exists()`: insert `id` into `migrated_checked`, return `Ok(())`.
     - If `log.exists()`: call `self.read_log(id)` to stream/parse legacy `.jsonl` (skipping corrupt lines as before), call `self.db().migrate_if_empty(id, &items, &messages, usage.as_ref(), &totals)?`, then `match std::fs::rename(&log, self.migrated_log_path(id)) { Ok(()) => {} Err(e) if e.kind() == io::ErrorKind::NotFound => {} Err(e) => return Err(e) }`, insert `id` into `migrated_checked`, return `Ok(())`.

3. Update `append_turn(&self, id: &str, turn: &TurnLine) -> io::Result<()>`:
   - Validate `id`, `ensure_migrated(id)?`, then `self.db().append_turn(id, turn)`.

4. Update `load_with_meta_policy`:
   - Existence check: `if !self.meta_path(id).exists() && !self.log_path(id).exists() && !self.db().has_thread_data(id)? { return Ok(None); }`.
   - Call `self.ensure_migrated(id)?`.
   - Load `let full = self.db().load_full(id, false)?;` and reuse the existing `.partial.json` merge logic verbatim.

5. Implement `pub fn read_items_page(&self, id: &str, query: &ReadItemsQuery) -> io::Result<Option<ReadItemsPage>>`:
   - Validate `id`.
   - Existence check: `if !self.meta_path(id).exists() && !self.log_path(id).exists() && !self.db().has_thread_data(id)? { return Ok(None); }`.
   - `self.ensure_migrated(id)?`.
   - Read optional `.partial.json`: check if uncommitted by checking `partial.items.first().and_then(item_id)` via `self.db().contains_item_id(id, first)?` (O(log N), no full log scan).
   - Clamp `limit` with `MAX_READ_ITEMS_LIMIT = 500` and `DEFAULT_BEFORE_PAGE_LIMIT = 200` (constants moved or shared cleanly).
   - Dispatch the 4 modes:
     - `after`: if `db.contains_item_id(id, aid)?`, fetch `db.read_after` + append uncommitted partial; else if uncommitted partial contains `aid`, slice partial after `aid`; else fallback to tail (`limit`) or all.
     - `before`: if `db.contains_item_id(id, bid)?`, fetch `db.read_before(id, bid, page_limit)`; else if uncommitted partial contains `bid` at `p_idx`, take `partial[..p_idx]` and if fewer than `page_limit`, prepend `db.read_tail(id, page_limit - take_from_partial)`; else return `anchor_missing: true`.
     - `limit` only: if uncommitted partial has `p_len >= page_limit`, slice last `page_limit` of partial and set `has_older = (p_len > page_limit) || db_total > 0`; else fetch `db.read_tail(id, page_limit - p_len)` and append partial.
     - none: `db.read_all_items(id)` + append uncommitted partial.
   - Fold uncommitted partial's `usage` / `usage_total` into `usage` / `totals`, compute `oldest_item_id = items.first().and_then(item_id).map(str::to_string)` and `total_count = db_total + uncommitted_partial_len`.

6. Update `contains_item_id`, `promote_partial`, `log_exists`, `exists`, `truncate`, `delete`, and `restore_for_driver`:
   - `contains_item_id`: `ensure_migrated(id)?`, check `self.db().contains_item_id(id, item_id)?`, fallback to `read_partial`.
   - `promote_partial`: `ensure_migrated(id)?`, check committed via `self.db().contains_item_id(id, first)?` instead of `read_log`, then `append_turn` + `clear_partial`.
   - `log_exists`: `valid_id(id) && (self.log_path(id).exists() || self.db().has_thread_data(id).unwrap_or(false))`.
   - `exists`: `self.meta_path(id).exists() || self.log_exists(id)`.
   - `truncate`: hold `meta_lock`, `self.db().delete_thread(id)?`, remove `.jsonl` and `.jsonl.migrated` if present, `clear_partial(id)`, return whether any existed.
   - `delete`: hold `meta_lock`, `self.db().delete_thread(id)?`, remove `.meta.json`, `.jsonl`, `.jsonl.migrated`, `.partial.json`, remove `id` from `migrated_checked`, return whether any existed.
   - `restore_for_driver`: if `log_path(id).exists()` keep the existing strict `.jsonl` parser untouched; if `!log_path(id).exists()`, read `self.db().load_full(id, true)?` (strict JSON parsing), set `has_log = full.has_rows`, then run the identical partial promotion & validation checks (`!has_log && items.is_empty()` ⇒ reject meta-only; `!items.is_empty() && messages.is_empty()` ⇒ reject missing messages).

- [ ] **Step 4: Run all `thread_store` tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_store`
Expected: PASS (all existing + 4 new tests green).

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs
git commit -m "feat(app-server): back ThreadStore with SQLite, lazy migration, and read_items_page"
```

---

### Task 3: Wire `thread/readItems` RPC to `ThreadStore::read_items_page`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`

**Interfaces:**
- Consumes: `ThreadStore::read_items_page`, `crate::thread_store::ReadItemsQuery`
- Produces: Identical JSON-RPC response shape for `"thread/readItems"` (`items`, `usage`, `totals`, `hasOlder`, `oldestItemId`, `totalCount`, optional `anchorMissing`).

- [ ] **Step 1: Replace `load_store.load(&load_tid)` + `slice_read_items` in `"thread/readItems"` arm**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`:

```rust
let query = crate::thread_store::ReadItemsQuery {
    after,
    before,
    limit,
};
let load_store = Arc::clone(&store);
let load_tid = thread_id.clone();
let page = match tokio::task::spawn_blocking(move || {
    load_store.read_items_page(&load_tid, &query)
})
.await
{
    Ok(Ok(Some(p))) => p,
    Ok(Ok(None)) => {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::unknown_thread(&thread_id)),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    Ok(Err(e)) => {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::internal(e.to_string())),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    Err(join_err) => {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::internal(join_err.to_string())),
        )
        .await?;
        return Ok(Flow::Continue);
    }
};
let mut result = json!({
    "items": page.items,
    "usage": page.usage,
    "totals": page.totals,
    "hasOlder": page.has_older,
    "oldestItemId": page.oldest_item_id,
    "totalCount": page.total_count,
});
if page.anchor_missing {
    result["anchorMissing"] = json!(true);
}
write_response(state.hub, state.client, ok_response(id, result)).await?;
```

Remove the now-unused in-memory `slice_read_items` helper (and migrate/adapt `read_items_tests` in `content/mod.rs` to test `ThreadStore::read_items_page` directly or via RPC).

- [ ] **Step 2: Run full `yi-agent-app-server` test suite**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server`
Expected: PASS (all unit and integration tests pass).

- [ ] **Step 3: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs
git commit -m "feat(app-server): serve thread/readItems via SQLite read_items_page"
```

---

### Task 4: Bound mobile `thread/readItems` calls to 10 initial / 20 page items

**Files:**
- Modify: `desktop/src/lib/remoteHistory.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ReadItemsResponse`, `derivePaginationFromRead` in `desktop/src/lib/remoteHistory.ts`
- Produces: `export const REMOTE_HISTORY_LIMITS = { initialSize: 10, pageSize: 20 } as const;`

- [ ] **Step 1: Add `REMOTE_HISTORY_LIMITS` to `desktop/src/lib/remoteHistory.ts`**

```ts
/**
 * Mobile/remote client paging bounds.
 *
 * Kept separate from `DEFAULT_LIMITS` (60/200) which governs desktop's local
 * virtualized transcript window. Remote clients pull a small tail first so
 * opening a thread over the relay completes in milliseconds.
 */
export const REMOTE_HISTORY_LIMITS = {
  initialSize: 10,
  pageSize: 20,
} as const;
```

- [ ] **Step 2: Update the 4 remote `thread/readItems` call sites in `desktop/src/App.tsx`**

Import `REMOTE_HISTORY_LIMITS` from `./lib/remoteHistory`.

1. **Cold-open tail read** (`selectThread`, ~line 1946):
   ```ts
   const r = await tailClient.request<ReadItemsResponse>("thread/readItems", {
     threadId: id,
     limit: REMOTE_HISTORY_LIMITS.initialSize,
   });
   ```
2. **Load older & `anchorMissing` reload** (`loadOlderItems`, ~line 2290 & 2300):
   ```ts
   const r = await client.request<ReadItemsResponse>("thread/readItems", {
     threadId: id,
     beforeItemId: cursor,
     limit: REMOTE_HISTORY_LIMITS.pageSize,
   });
   // ...
   if (r.anchorMissing) {
     store.resetPagination(id);
     await readTailIntoView(id, v.session, REMOTE_HISTORY_LIMITS.initialSize);
     return;
   }
   ```
3. **Running / cache silent catch-up** (`selectThread`, ~line 1845):
   ```ts
   const r = await c0.request<ReadItemsResponse>(
     "thread/readItems",
     after
       ? { threadId: id, afterItemId: after, limit: REMOTE_HISTORY_LIMITS.initialSize }
       : { threadId: id, limit: REMOTE_HISTORY_LIMITS.initialSize },
   );
   ```
   After `v.session.upsertItems(r.items)`, when `!after || r.hasOlder === true`, update pagination:
   ```ts
   if (!after || r.hasOlder === true) {
     const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
     v.hasOlder = pg.hasOlder;
     v.oldestItemId = pg.oldestItemId;
   }
   ```
4. **Foreground wake silent catch-up** (`onSlotAlive`, ~line 3090):
   ```ts
   const params = isRemoteClient()
     ? after
       ? { threadId: id, afterItemId: after, limit: REMOTE_HISTORY_LIMITS.initialSize }
       : { threadId: id, limit: REMOTE_HISTORY_LIMITS.initialSize }
     : after
       ? { threadId: id, afterItemId: after }
       : { threadId: id };
   const r = await client.request<ReadItemsResponse>("thread/readItems", params);
   ```
   After `v.session.upsertItems(r.items)`, when `isRemoteClient() && (!after || r.hasOlder === true)`, update `v.hasOlder` and `v.oldestItemId` via `derivePaginationFromRead(r, v.session.firstServerItemId())`.

- [ ] **Step 3: Update and add tests in `desktop/src/App.test.tsx`**

1. Update existing stage-2 assertions that expected `limit: 60` / `limit: 200` on remote cold-open / load-older to expect `REMOTE_HISTORY_LIMITS.initialSize` (`10`) and `REMOTE_HISTORY_LIMITS.pageSize` (`20`).
2. Update/add assertions for remote running catch-up and foreground wake catch-up to verify `limit: 10` is always sent (both with and without `afterItemId`) and `hasOlder` / `oldestItemId` are populated when `after` is absent or server falls back to tail window.

- [ ] **Step 4: Run frontend test suite and typecheck**

Run: `cd desktop && npm test -- --run && npm run build`
Expected: PASS, zero TypeScript errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/remoteHistory.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(mobile): bound remote thread/readItems to 10 initial and 20 older items"
```

---

### Task 5: Full verification and project-management sync

**Files:**
- Modify: `docs/project-management/` (if applicable module doc tracks mobile/app-server storage)

- [ ] **Step 1: Run Rust formatting & full CI gate**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: All 24 gates pass (including `fmt-check`, `lint`, `test`, `build`, `msrv-check`, `audit`).

- [ ] **Step 2: Run frontend tests & production build**

Run: `cd desktop && npm test -- --run && npm run build`
Expected: All Vitest suites pass and `dist/` builds cleanly.

- [ ] **Step 3: Update project-management docs if needed and commit**

Check `docs/project-management/` for the relevant module file, record completed items with verifiable file:line evidence, and commit.
