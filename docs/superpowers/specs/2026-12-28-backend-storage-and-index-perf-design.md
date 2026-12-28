# 后端存储连接复用、工作区反向索引与回合落盘合并设计

- **日期**：2026-12-28
- **状态**：Proposed（待实施）
- **范围**：`yi-agent-rs/crates/yi-agent-app-server`（`thread_db.rs`、`thread_store/`、`workspace_index.rs`、`server/thread_index.rs`、`server/turn/start.rs`、`server/turn/persist.rs`）
- **前置依赖**：无（独立卡片，不修改 `assembly.rs` / `runtime_binding.rs` / `turn_driver.rs`）
- **非目标**：不改变 SQLite 表结构（`thread_items` / `thread_context` / `thread_turn_timings`）、不改变 `.meta.json` 或 `workspaces.json` 磁盘格式、不改变外部 JSON-RPC 协议。

---

## 1. 背景与根因

桌面端打开旧会话慢、冷启动 `initialize` 恢复慢、长会话每回合落盘开销高，经源码审计定位到 5 处高确定性存储与索引瓶颈：

1. **SQLite 每次操作重开连接并重跑 PRAGMA + DDL**（`thread_db.rs:299-335`）：
   - `ThreadDb` 仅存 `path: PathBuf`，不复用连接。所有 10 个生产读方法（`read_tail`、`read_before`、`read_after`、`read_all_items`、`read_page_meta`、`load_full`、`contains_item_id`、`read_item_by_id`、`has_thread_data` 等）与所有写方法一律调用 `open_conn()`，每次都 `Connection::open` + 3 条 `PRAGMA` + 4 条 `CREATE TABLE/INDEX IF NOT EXISTS`。
   - `open_read_only`（`thread_db.rs:54-94`）已经实现但仅用于测试辅助和 `lead_index.rs`，常规读路径全部走写连接，既重跑 DDL 又与 writer 争用锁。
2. **冷会话定位 `find_thread_dir` 为 O(workspaces) × 开库**（`server/thread_index.rs:742-748`）：
   - `find_thread_dir` 遍历 `workspaces.list()`，对每个目录新建 `ThreadStore::new(d).exists(thread_id)`，命中失败时再穿透到 `db().has_thread_data(id)`（重新打开 SQLite + PRAGMA/DDL）。
   - 被冷 `thread/resume`、`thread/readItems`、`thread/delete` 以及 `initialize` 的最多 20 条 `resumeHints` 高频触发。
3. **`WorkspaceIndex` 无内存缓存，每次读盘解析**（`workspace_index.rs:33-62, 123-143`）：
   - `list()` / `picker_list()` 每次同步 `read_to_string` + `serde_json::from_str`。
4. **新建会话 `thread/start` 调全量 `load` 只为确认新 ID 不存在**（`server/turn/start.rs:209`）：
   - 对新生成的 UUID 调用 `thread_store.load(&thread_id)`，触发 `thread_known` → `db().has_thread_data` → 打开 SQLite 并跑完 PRAGMA/DDL 仅为了得到 `None`。
5. **回合收尾连续 3 次独立 meta 读改写 + fsync**（`server/turn/persist.rs:201-230`）：
   - 成功路径依次调 `set_last_item_id`、`touch`、`mark_turn_completed`，每次各自持 `meta_lock` 读 JSON → 解析 → 序列化 → 临时文件写入 → `sync_all()` → 原子替换。

---

## 2. 目标与架构设计

### 2.1 `ThreadDb`：按路径进程内连接池 + 只读读路径（`src/thread_db.rs`）

**核心设计**：
- 在 `thread_db.rs` 内部引入轻量级、按 canonical `PathBuf` 索引的写连接初始化标记与连接复用机制：
  1. **Schema 初始化一次标记**：进程内维护 `INITIALIZED_DBS: LazyLock<Mutex<HashSet<PathBuf>>>`（按 canonical 或原始 path 记录）。当某个 `threads.db` 已经在本进程内执行过 `PRAGMA journal_mode = WAL` 与 4 条 `CREATE TABLE/INDEX IF NOT EXISTS` 且文件仍存在时，后续 `open_conn()` 仅设置 per-connection 的 `PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;`（不重复跑 `journal_mode = WAL` 和 4 条 DDL）。若 `threads.db` 被外部删除或重建（检测 `path.exists()` 为 false），自动从 `INITIALIZED_DBS` 移除并完整重跑 DDL。
  2. **读方法全部切换至只读连接**：
     - `read_tail`、`read_before`、`read_after`、`read_all_items`、`read_page_meta`、`load_full`、`contains_item_id`、`read_item_by_id`、`has_thread_data`、`read_turn_timings` 统一通过 `open_read_only(&self.path)` 获取只读连接。
     - 当 `open_read_only` 返回 `Ok(None)`（数据库文件尚不存在）时，直接返回空结果（`DbPageResult::empty()` / `DbFullThread::empty()` / `false` / `None` / `vec![]`），**绝不在读路径上创建空数据库文件或执行 DDL**。
     - **容错不变量**：若 `threads.db` 文件存在但尚未建表（如极罕见空文件或刚创建未初始化，查询返回 `no such table`），捕获该错误并按无数据返回（`false` / 空页 / `DbFullThread::empty()`），确保与既有行为 100% 等价。
  3. **只读连接安全细节**：
     - 复用 `open_read_only` 时，注意在并发写场景下不要对活跃 WAL 库错误加 `?immutable=1`：`open_read_only` 现有逻辑仅在无 `-wal` 且无 `-shm` 旁文件时加 `?immutable=1`。为避免“读连接打开瞬间尚无 `-wal`，下一微秒 writer 新建 `-wal` 导致读连接看不到新写入”，在生产读路径增加 `open_read_only_live(path: &Path) -> io::Result<Option<Connection>>`：使用 `OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX` + `busy_timeout(5000)`，**不加 `?immutable=1`**（保留原 `open_read_only` 给只读观察测试及已有调用方使用，或统一去掉 `?immutable=1` 若测试全部通过）。
  4. **单次 `load_full` / `readItems` 复用同一条连接**：
     - `thread_store/turns.rs` 中的分页查询（如 `contains_item_id` + `read_after`/`read_before` + `read_page_meta`）若共用一个只读 `Connection`，可在 `ThreadDb` 上提供 `with_read_conn` 辅助或在各查询中共享已打开的 `Connection`，把单次 `thread/readItems` 的开库次数从 2-3 次降为 1 次。

### 2.2 `WorkspaceIndex`：基于 mtime+len 的内存缓存（`src/workspace_index.rs`）

**核心设计**：
- 在 `WorkspaceIndex` 中新增缓存字段：
  ```rust
  struct CachedWorkspaces {
      stamp: Option<FileStamp>, // (SystemTime mtime, u64 len)
      file: WorkspacesFile,
  }
  pub struct WorkspaceIndex {
      path: PathBuf,
      lock: Mutex<()>,
      cache: RwLock<Option<CachedWorkspaces>>,
  }
  ```
- **读路径（`read(&self)`）**：
  1. 对 `self.path` 做一次轻量 `std::fs::metadata(&self.path)` 获取 `FileStamp`（文件不存在时 `stamp = None`）。
  2. 先拿 `cache.read()`：若缓存命中且 `cached.stamp == current_stamp`，直接 `cached.file.clone()` 返回，零文件读取、零 JSON 解析。
  3. 缓存未命中或外部修改导致 `stamp` 变化：走磁盘读取与 JSON 解析（保留损坏文件重命名 `.bak` 的既有容错语义），更新 `cache.write()`。
- **写路径（`add` / `remove` / `remove_many` / `link` / `unlink`）**：
  - 持 `self.lock` 完成 `write_atomic` 后，立即用新的 `FileStamp`（重新 `metadata`）与刚写入的 `WorkspacesFile` 更新 `cache.write()`，保证同进程后续 `list()` 立即可见且无需重读磁盘。
- **外部修改一致性**：因为每次读前做一次廉价 `stat` 比对 `(mtime, len)`（且若测试同毫秒内外部覆写文件长度不同也会失效），外部 CLI 或测试直接改写 `workspaces.json` 仍能被立刻感知；同时为了兼容测试中同秒同长度覆写，若 `stat` 的 `mtime` 精度在当前 FS 不足或测试直接写文件，可在 `WorkspaceIndex::invalidate_cache()` 提供显式失效入口（并在 `write()` 后刷新）。

### 2.3 冷会话反向索引：`thread_id -> PathBuf` 内存缓存（`src/server/thread_index.rs`）

**核心设计**：
- 在 `server/thread_index.rs` 新增进程级并发安全反向索引：
  ```rust
  static THREAD_DIR_INDEX: LazyLock<RwLock<HashMap<String, PathBuf>>> = ...;
  ```
- **查询流程 `find_thread_dir(workspaces: &WorkspaceIndex, thread_id: &str) -> Option<PathBuf>`**：
  1. **快路径 O(1)**：读 `THREAD_DIR_INDEX.get(thread_id)`。若命中 `dir`，做一次廉价存在校验 `ThreadStore::new(&dir).meta_exists(thread_id)`（仅 `stat` `.meta.json`，**不打开 SQLite**；若 `.meta.json` 不存在再兜底 `exists(thread_id)`）。命中则直接返回 `Some(dir)`。若已失效（会话被删或迁走），从索引中摘除并走慢路径。
  2. **慢路径（冷未命中）**：
     - 先遍历所有 `workspaces.list()`，**第一遍只做廉价文件 `stat`**（检查 `<d>/.yi-agent/threads/<id>.meta.json` 或 `<id>.jsonl` 是否存在，绝不打开 SQLite）。
     - 仅当第一遍全部未命中时，才做第二遍回退检查 `ThreadStore::new(d).db().has_thread_data(thread_id)`（走 2.1 的只读连接，文件不存在直接跳过）。
     - 一旦找到 `dir`，写入 `THREAD_DIR_INDEX.insert(thread_id.to_string(), dir.clone())`。
- **索引维护钩子**：
  - `register_thread_dir(thread_id: &str, dir: &Path)`：在 `thread/start` 创建成功、`thread/listAll` 扫描到各工作区会话、`thread/resume` 加载成功时顺手写入索引，让**重启后首次 `listAll` 就把全量冷会话预热进反向索引**，后续打开任意旧会话都是 O(1) 命中。
  - `unregister_thread_dir(thread_id: &str)`：在 `thread/delete` 删除成功后移除。
- **容量保护**：当索引条数超过上限（如 50,000 条）时清空重建，防止长期运行内存无限增长。

### 2.4 `thread/start` 跳过多余全量 `load`（`src/server/turn/start.rs`）

- 将 `start.rs:209`：
  ```rust
  let already_persisted = thread_store.load(&thread_id).ok().flatten().is_some();
  ```
  替换为轻量元数据存在检查：
  ```rust
  let already_persisted = thread_store.meta_exists(&thread_id);
  ```
  - 新增 `ThreadStore::meta_exists(&self, id: &str) -> bool`：`valid_id(id) && self.meta_path(id).exists()`（单次 `stat`，零 SQLite 打开、零 JSON 读取）。
  - 语义验证：原注释明确写明此处只是防止覆盖已落盘的 lead meta（`role` 字段）；lead meta 必然以 `<id>.meta.json` 形式存在，因此 `meta_exists` 与原意 100% 等价且彻底避免对新 UUID 开库。

### 2.5 回合收尾合并 3 次 meta 写入为单次原子写入（`src/thread_store/meta.rs` & `src/server/turn/persist.rs`）

- 在 `ThreadStore`（`src/thread_store/meta.rs`）新增合并方法：
  ```rust
  pub struct TurnFinishMeta<'a> {
      pub last_item_id: Option<&'a str>,
      pub title_hint: Option<&'a str>,
      pub completed_at: Option<i64>,
  }

  pub struct TurnFinishMetaResult {
      pub title_written: bool,
      pub completed_at_advanced: Option<i64>,
  }

  pub fn record_turn_finished(
      &self,
      id: &str,
      update: TurnFinishMeta<'_>,
  ) -> io::Result<TurnFinishMetaResult>
  ```
- **实现细节**：
  - 在单次 `update_meta_with(id, |m| { ... })` 内完成原 `set_last_item_id`、`touch`、`mark_turn_completed` 三段逻辑：
    1. 若 `update.last_item_id` 为 `Some(last)` 且 `m.last_item_id.as_deref() != Some(last)`，更新 `m.last_item_id` 并标记 `dirty = true`。
    2. 若 `update.title_hint` 为 `Some(hint)`：设置 `m.updated_at = now_millis()`，若 `m.title.is_none()` 且非 lead 且 `hint` trim 非空则填充标题并记录 `title_written = true`，标记 `dirty = true`。
    3. 若 `update.completed_at` 为 `Some(at)` 且 `m.last_completed_at.is_none_or(|prev| at > prev)`：更新 `m.last_completed_at = Some(at)`，记录 `completed_at_advanced = Some(at)`，标记 `dirty = true`。
  - 仅在 `dirty == true` 时执行**唯一一次**序列化 + `write_atomic`（单次 `sync_all()`）。
  - 保留原有 `set_last_item_id`、`touch`、`mark_turn_completed` 三个公开方法供其他调用方与既有单元测试继续使用。
- **`server/turn/persist.rs:200-232`**：改调 `store.record_turn_finished(thread_id, TurnFinishMeta { ... })`，原有日志、事件通知与错误处理语义保持完全不变。

---

## 3. 边界条件与不变量

1. **读路径绝不创建数据库文件**：对尚无 `threads.db` 的工作区调用 `read_tail` / `load_full` / `has_thread_data` / `find_thread_dir`，返回空/false 且不产生空 `threads.db`。
2. **WAL 并发读可见性**：只读连接不使用 `?immutable=1`，保证 writer 刚提交的 turn 立刻对下一次 `read_tail` / `load_full` 可见。
3. **测试隔离**：进程级 `INITIALIZED_DBS` 与 `THREAD_DIR_INDEX` 在路径不存在时自动失效，不污染使用 `TempDir` 的并行单元测试。
4. **单调性与幂等性**：`record_turn_finished` 必须保持 `last_completed_at` 单调递增、不覆盖已有标题、不覆盖 lead 标题、对已删除会话静默 no-op（不复活 `.meta.json`）。

---

## 4. 验收与测试策略

所有新增单元测试放在 `yi-agent-app-server` 内，运行 `just test-crate yi-agent-app-server` 与 `just ci-fast` 验证：

1. **`thread_db.rs` 单测**：
   - `read_methods_do_not_create_db_file`：空目录调 `has_thread_data`/`read_tail`/`load_full` 后断言 `!db_path.exists()`。
   - `read_sees_concurrent_wal_write_immediately`：在 `append_turn` 后立刻用只读路径读出新 turn，验证 WAL 可见性。
   - `schema_init_skips_ddl_on_second_open_and_recovers_if_db_removed`：验证 `INITIALIZED_DBS` 命中后不重复建表，删除 DB 文件后再次写入能自动重建表。
2. **`workspace_index.rs` 单测**：
   - `list_hits_memory_cache_and_refreshes_on_external_write`：验证缓存命中与外部修改（文件长度/mtime 变更）后自动刷新。
3. **`server/thread_index.rs` 单测**：
   - `find_thread_dir_caches_hit_and_invalidates_after_delete`：验证反向索引 O(1) 命中与删除后失效；验证冷未命中优先 `.meta.json` 不创建多余 `threads.db`。
4. **`thread_store/tests.rs` 单测**：
   - `record_turn_finished_merges_last_item_touch_and_completion_in_one_write`：验证三项字段一次落盘、标题不覆盖、完成时间单调、已删会话不复活。
   - `meta_exists_does_not_open_or_create_sqlite`：验证 `meta_exists` 仅检查 `.meta.json`。
