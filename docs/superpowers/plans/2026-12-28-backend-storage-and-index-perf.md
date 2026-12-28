# 后端存储连接复用、工作区反向索引与回合落盘合并实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除 `yi-agent-app-server` 读路径每次重开 SQLite + 重跑 PRAGMA/DDL、冷会话 O(workspaces) 定位、无缓存 `workspaces.json`、`thread/start` 多余全量 `load` 以及回合收尾 3 次独立 meta fsync 的性能瓶颈。

**Architecture:** 在 `thread_db.rs` 中将全部生产读方法切到无 `?immutable=1` 的只读连接并记录进程级 schema 初始化标记；在 `workspace_index.rs` 中增加基于 `(mtime, len)` 的 `RwLock` 内存缓存；在 `server/thread_index.rs` 中维护进程级 `thread_id -> PathBuf` 反向索引并在 `listAll`/`start`/`resume`/`delete` 同步维护；在 `thread_store/meta.rs` 中提供单次原子写合并接口 `record_turn_finished` 供 `server/turn/persist.rs` 调用。

**Tech Stack:** Rust (`rusqlite`, `std::sync::{LazyLock, Mutex, RwLock}`), Tokio, `just` / `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-28-backend-storage-and-index-perf-design.md`

---

## Global Constraints

- 所有工作必须在独立 git worktree 中进行，严禁在 `main` 上直接修改。
- 不修改 SQLite 表结构、`.meta.json` 或 `workspaces.json` 的磁盘 JSON 形状，不修改外部 JSON-RPC 协议。
- 读路径（`read_*`、`load_full`、`has_thread_data`、`find_thread_dir`、`meta_exists`）在目标数据库不存在时**绝不创建空的 `threads.db`**。
- 任务完成后必须在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci-fast` 全绿；合并前后按 `CLAUDE.md` 跑 `just ci`。

---

## Task 1: `ThreadDb` 只读连接读路径与一次性 Schema 初始化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`

- [x] **Step 1: 写失败单测（验证读路径不建空库、WAL 即时可见、删库后重建表）**
  在 `thread_db.rs` 的 `mod tests`（L994+）新增三个测试：
  - `read_methods_do_not_create_db_file`：对空临时目录的 `ThreadDb` 依次调用 `has_thread_data`、`read_tail`、`read_before`、`read_after`、`read_all_items`、`read_page_meta`、`load_full`、`contains_item_id`、`read_item_by_id`，断言返回空/`false`/`None` 且 `!db_path.exists()`。
  - `read_sees_concurrent_wal_write_immediately`：连续 `append_turn` 两次，每次紧接 `read_tail` 与 `load_full`，断言立即可见新 turn（验证无 `?immutable=1` 导致读旧快照）。
  - `schema_init_recovers_if_db_removed`：`append_turn` 写入一次使路径进入 `INITIALIZED_DBS`，然后删除 `threads.db`（及 `-wal`/`-shm`），再次 `append_turn` 并 `load_full`，断言自动重建表并写入成功。

- [x] **Step 2: 运行单测确认基线失败**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(read_methods_do_not_create_db_file)'`
  Expected: FAIL（当前 `open_conn()` 会创建空的 `threads.db`）。

- [x] **Step 3: 实现 `INITIALIZED_DBS`、`open_read_only_live` 与读方法迁移**
  在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`：
  1. 添加进程级 `static INITIALIZED_DBS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));`。
  2. 修改 `open_conn(&self)`（L299-335）：
     - 先检查 `let already_init = self.path.exists() && INITIALIZED_DBS.lock().unwrap_or_else(|e| e.into_inner()).contains(&self.path);`。
     - 打开连接后，若 `already_init` 为真，仅执行 `PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;`；否则执行完整 `WAL + synchronous + busy_timeout + 4 条 CREATE TABLE/INDEX IF NOT EXISTS`，成功后插入 `INITIALIZED_DBS`。
     - 若 `!self.path.exists()`，从 `INITIALIZED_DBS` 移除该路径再完整初始化。
  3. 新增 `fn open_read_only_live(path: &Path) -> io::Result<Option<Connection>>`：
     - 若 `!path.exists()` 直接返回 `Ok(None)`。
     - 以 `OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX` 打开并设置 `busy_timeout(Duration::from_millis(5000))`，**不拼 `?immutable=1`**。
  4. 新增辅助 `fn is_no_such_table(err: &rusqlite::Error) -> bool`（检查 `SqliteFailure` 错误信息包含 `"no such table"`），供极罕见空文件容错返回空结果。
  5. 将 10 个只读方法（`read_tail`, `read_before`, `read_after`, `read_all_items`, `read_page_meta`, `load_full`, `contains_item_id`, `read_item_by_id`, `has_thread_data`, `read_turn_timings`）全部改为通过 `open_read_only_live(&self.path)` 获取连接；遇到 `Ok(None)` 或 `no such table` 时直接返回空结果。
  6. 保持 `DbPageResult::empty()` 辅助方法（若不存在则新增）与 `DbFullThread::empty()`。

- [x] **Step 4: 运行 `thread_db` 全量测试验证通过**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_db::)'`
  Expected: PASS。

- [x] **Step 5: Commit Task 1**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs
  git commit -m "perf(app-server): use read-only connections and one-time DDL init in ThreadDb"
  ```

---

## Task 2: `WorkspaceIndex` 内存缓存（mtime + len 校验）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs`

- [x] **Step 1: 写单测验证缓存命中与外部覆写自动失效**
  在 `workspace_index.rs` 的 `mod tests` 新增：
  - `list_hits_memory_cache_and_refreshes_on_external_write`：通过 `WorkspaceIndex::add` 写入目录 → `list()` 命中缓存 → 直接用 `std::fs::write` 写入新 JSON（不同内容/长度）→ 再次 `list()` 立即返回外部新内容；再删除文件 → `list()` 返回空列表。

- [x] **Step 2: 在 `WorkspaceIndex` 实现 `RwLock<Option<CachedWorkspaces>>`**
  在 `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs`：
  1. 定义 `#[derive(Clone, Copy, PartialEq, Eq)] struct FileStamp { mtime: Option<SystemTime>, len: u64 }` 及 `fn file_stamp(path: &Path) -> Option<FileStamp>`。
  2. 在 `WorkspaceIndex` 增加 `cache: std::sync::RwLock<Option<(Option<FileStamp>, WorkspacesFile)>>`（`new` 中初始化为 `RwLock::new(None)`）。
  3. 改造 `read(&self) -> WorkspacesFile`：
     - 先算 `let stamp = file_stamp(&self.path);`。
     - 读锁命中且 `cached_stamp == stamp` 时直接 `return cached_file.clone();`。
     - 未命中时执行既有文件读取、解析与损坏 `.bak` 容错，计算最新 `file_stamp(&self.path)` 后写回 `self.cache`。
  4. 改造 `write(&self, file: &WorkspacesFile) -> std::io::Result<()>`：
     - `write_atomic` 成功后立即以 `(file_stamp(&self.path), file.clone())` 更新 `self.cache`。

- [x] **Step 3: 运行 `workspace_index` 全部测试验证通过**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(workspace_index::)'`
  Expected: PASS（原有 21 个 + 新增测试全部通过）。

- [x] **Step 4: Commit Task 2**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs
  git commit -m "perf(app-server): cache workspaces.json in memory with file stamp validation"
  ```

---

## Task 3: 冷会话反向索引 `THREAD_DIR_INDEX` 与两阶段探测

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`

- [x] **Step 1: 新增 `ThreadStore::meta_exists` 与 `has_fast_files`**
  在 `thread_store/mod.rs`（L295 附近）添加：
  - `pub fn meta_exists(&self, id: &str) -> bool { valid_id(id) && self.meta_path(id).exists() }`
  - `pub(crate) fn exists_without_db(&self, id: &str) -> bool { valid_id(id) && (self.meta_path(id).exists() || self.log_path(id).exists()) }`

- [x] **Step 2: 写失败单测（验证反向索引命中、删除失效、两阶段不误建 DB）**
  在 `server/thread_index.rs` 的测试模块（或 `tests`）新增：
  - `find_thread_dir_caches_hit_and_invalidates_after_delete`：在 3 个临时 workspace 中建 1 个会话，首次 `find_thread_dir` 命中后验证另外 2 个目录未生成 `threads.db`；删除会话并调 `unregister_thread_dir` 后，再次 `find_thread_dir` 返回 `None`。

- [x] **Step 3: 实现 `THREAD_DIR_INDEX` 与维护钩子**
  1. 在 `server/thread_index.rs`：
     - 新增 `static THREAD_DIR_INDEX: LazyLock<RwLock<HashMap<String, PathBuf>>>`（上限 50_000 条，超限 clear）。
     - 新增 `pub(crate) fn register_thread_dir(thread_id: &str, dir: &Path)` 与 `pub(crate) fn unregister_thread_dir(thread_id: &str)`。
     - 改造 `find_thread_dir`（L742-748）：
       - 快路径：查 `THREAD_DIR_INDEX`，命中后用 `ThreadStore::new(&dir).exists_without_db(thread_id) || ThreadStore::new(&dir).exists(thread_id)` 校验有效即返回；失效则摘除。
       - 慢路径第 1 遍：遍历 `workspaces.list()` 仅查 `exists_without_db(thread_id)`（纯 `stat`，零 SQLite）。
       - 慢路径第 2 遍（仅第 1 遍全未命中时）：遍历查 `ThreadStore::new(&d).exists(thread_id)`。
       - 命中后调用 `register_thread_dir(thread_id, &dir)`。
  2. 接入维护钩子：
     - `server/turn/start.rs`：`thread_store.create(&meta)` 成功后调 `crate::server::thread_index::register_thread_dir(&thread_id, Path::new(cwd))`。
     - `rpc/thread/content/list_all.rs`：扫描每个 workspace 的 `metas` 时批量 `register_thread_dir(&m.id, &dir)`（一次写锁或逐条插入，仅在键不存在或路径变化时取写锁）。
     - `rpc/thread/lifecycle/resume.rs`：成功定位/加载后 `register_thread_dir`。
     - `rpc/thread/lifecycle/delete.rs`：成功删除后 `unregister_thread_dir`。

- [x] **Step 4: 运行测试验证**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(find_thread_dir)'`
  Expected: PASS。

- [x] **Step 5: Commit Task 3**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/
  git commit -m "perf(app-server): add in-memory thread_id to workspace reverse index"
  ```

---

## Task 4: `thread/start` 跳过多余 `load` & 回合收尾合并 3 次 meta 写入

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/meta.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`

- [x] **Step 1: 写失败单测**
  在 `thread_store/tests.rs` 新增：
  - `meta_exists_does_not_open_or_create_sqlite`：对新 UUID 调 `store.meta_exists("new-id")` 返回 `false` 且 `!store.root().join("threads.db").exists()`。
  - `record_turn_finished_merges_last_item_touch_and_completion_in_one_write`：创建会话后调用 `record_turn_finished`，断言 `last_item_id`、`title`、`updated_at`、`last_completed_at` 一次性落盘；再次调用验证已有标题不被覆盖、较小 `completed_at` 不回退、已删除会话返回 `Ok(default)` 且不复活 `.meta.json`。

- [x] **Step 2: 替换 `start.rs:209` 并实现 `record_turn_finished`**
  1. 在 `server/turn/start.rs:209` 将 `thread_store.load(&thread_id).ok().flatten().is_some()` 替换为 `thread_store.meta_exists(&thread_id)`。
  2. 在 `thread_store/meta.rs` 定义 `TurnFinishMeta<'a>`、`TurnFinishMetaResult` 与 `ThreadStore::record_turn_finished(&self, id: &str, update: TurnFinishMeta<'_>) -> io::Result<TurnFinishMetaResult>`（在 `thread_store/mod.rs` re-export），通过单次 `update_meta_with` 完成 `last_item_id`、`touch`、`mark_turn_completed` 三段逻辑。
  3. 在 `server/turn/persist.rs:200-232` 合并 `set_last_item_id` / `touch` / `mark_turn_completed` 为单次 `store.record_turn_finished(...)` 调用，保留既有错误日志与 `title_written` / `completed_at` 行为。

- [x] **Step 3: 运行 crate 测试与本地快速门禁**
  Run: `cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server && just ci-fast`
  Expected: 全绿，零告警。

- [x] **Step 4: Commit Task 4**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/
  git commit -m "perf(app-server): skip redundant load on thread/start and coalesce turn-finish meta writes"
  ```
