# Live Preview Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 2026-12-15 Live Preview 全面代码审查发现的全部 12 项问题（P0 × 3、P1 × 5、P2 × 4），恢复 CSP CI 绿灯、消除 Turn/Checkout 并发写竞态与防丢代码漏洞、实现可靠的 dev server URL 增量探测、加固符号链接与 Bash 基线边界、隔离同步磁盘 I/O，并统一前后端 URL/刷新/清理行为。

**Architecture:** 后端修复聚焦于 `yi-agent-app-server`（`preview_snapshot.rs`、`preview_urls.rs`、`rpc/preview.rs`、`rpc/turn.rs`、`rpc/flags.rs`、`rpc/process.rs`、`rpc/thread/lifecycle/delete.rs`、`server/watchers.rs`、`server/driver/turn_driver.rs`、`thread_store/mod.rs`、`session.rs`），不污染 `yi-agent-tools`；桌面端聚焦于 `desktop/src-tauri/tests/main_window_csp.rs` 与 `desktop/src`（`lib/preview.ts`、`lib/previewBus.ts`、`hooks/usePreviewState.ts`、`hooks/useNotificationRouter.ts`、`components/LivePreviewPanel.tsx`、`App.tsx`）。

**Tech Stack:** Rust (`tokio`, `serde`, `anyhow`, `tempfile`), Tauri v2, TypeScript / React / Vitest (`@testing-library/react`).

## Global Constraints

- 零新增第三方依赖（不修改 `Cargo.toml` 依赖列表，不新增 npm 包）。
- 协议向后兼容：不破坏既有 `preview/*` 成功响应形状；新增 `Manifest` 字段均加 `#[serde(default)]`。
- 开关关闭零磁盘副作用：当 `live_preview` 关闭且会话无历史 `manifest.json` 时，绝不创建 `preview-snapshots/<thread_id>` 目录。
- 所有改动必须在本卡片的独立 worktree / 分支内完成；提交前执行 `cd yi-agent-rs && cargo fmt --all`，最终收尾前验证 `just ci` 全绿（含 `main_window_csp` 与前端 `vitest`）。

---

### Task 1: 修复 Tauri 主窗口 CSP 安全回归测试（P0 #1）

**Files:**
- Modify: `desktop/src-tauri/tests/main_window_csp.rs:55-145`

**Interfaces:**
- Consumes: `desktop/src-tauri/tauri.conf.json` 中的 `app.security.csp` 字符串（含 `frame-src http://localhost:* http://127.0.0.1:*;`）。
- Produces: 通过的 `main_window_csp` 回归测试，严格约束仅 `frame-src` 允许本机 HTTP loopback 端口通配。

- [ ] **Step 1: 运行现状测试确认失败点**

Run: `cd desktop/src-tauri && cargo test --test main_window_csp`
Expected: FAIL — `the_main_window_has_a_policy_at_all` 与 `the_main_window_embeds_nothing` 两条失败。

- [ ] **Step 2: 更新 `desktop/src-tauri/tests/main_window_csp.rs`**

修改 `the_main_window_has_a_policy_at_all` 与 `the_main_window_embeds_nothing`（重命名为 `the_main_window_only_embeds_loopback_http`）：

```rust
#[test]
fn the_main_window_has_a_policy_at_all() {
    let csp = configured_csp();
    assert!(
        !csp.trim().is_empty(),
        "`csp` is null/empty again; the main window \
         would both run without a policy"
    );
    let map = directives(&csp);
    for (directive, sources) in &map {
        for source in sources {
            if !source.contains('*') {
                continue;
            }
            let allowed_loopback_port_wildcard = directive == "frame-src"
                && matches!(
                    source.as_str(),
                    "http://localhost:*" | "http://127.0.0.1:*"
                );
            assert!(
                allowed_loopback_port_wildcard,
                "unexpected wildcard source `{source}` in directive `{directive}`: {csp}"
            );
        }
    }
}

#[test]
fn the_main_window_only_embeds_loopback_http() {
    let map = directives(&configured_csp());
    let mut frame_sources = map
        .get("frame-src")
        .cloned()
        .expect("frame-src must be declared");
    frame_sources.sort();
    assert_eq!(
        frame_sources,
        vec![
            "http://127.0.0.1:*".to_string(),
            "http://localhost:*".to_string(),
        ],
        "frame-src must only allow local HTTP dev servers"
    );
    assert!(
        allows(&map, "frame-ancestors", "'none'"),
        "the main window must not be framed by anyone"
    );
}
```

- [ ] **Step 3: 运行测试确认通过**

Run: `cd desktop/src-tauri && cargo test --test main_window_csp`
Expected: PASS — 7 passed, 0 failed。

- [ ] **Step 4: Commit**

```bash
git add desktop/src-tauri/tests/main_window_csp.rs
git commit -m "test(desktop): align main_window_csp guard with loopback frame-src"
```

---

### Task 2: 加固 `preview_snapshot.rs`（符号链接越界、Bash 超预算基线、`touch` 误判、相对路径显示与 `ensure_live_head` 返回值）（P1 #5, P1 #6, P2 #9, P0 #3 基础）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs`

**Interfaces:**
- Consumes: `PreviewSnapshotStore`、`Manifest`、`WorkspaceScanner`、`WorkspaceDiff`、`record_step_with_hints`。
- Produces:
  - `PreviewSnapshotStore::ensure_live_head(&self) -> anyhow::Result<bool>`（无 `manifest.json` 时零副作用返回 `Ok(false)`；原本在 LIVE 返回 `Ok(false)`；从历史快照还原返回 `Ok(true)`）。
  - `PreviewSnapshotStore::display_rel_path(&self, path: &Path) -> String`。
  - `PreviewSnapshotStore::resolve(&self, rel_path: &Path) -> anyhow::Result<PathBuf>` 拒绝指向工作区外的符号链接（含目标自身为 symlink 与父目录穿越 symlink）。
  - `Manifest.baseline_unavailable: BTreeSet<String>`（`#[serde(default)]`）：超预算首次修改文件不写入改后内容为基线，回放时跳过该文件不动。
  - `WorkspaceScanner` 对未预缓存但 `len <= 1_048_576` 的文件计算 64 位 FNV-1a 内容哈希，消除 `touch` 仅改 mtime 时的误判。

- [ ] **Step 1: 在 `preview_snapshot.rs` 的 `#[cfg(test)] mod tests` 新增 5 条失败测试**

添加如下测试：
1. `symlink_escaping_workspace_is_rejected_by_resolve_and_capture`：在工作区创建指向工作区外临时文件的 symlink，断言 `capture_baseline_if_needed` 与 `record_step` 返回 `Err`，且工作区外文件内容未进入快照目录。
2. `display_rel_path_normalizes_absolute_path_inside_workspace`：传入 `workspace_root.join("src/App.tsx")`，断言返回 `"src/App.tsx"`。
3. `ensure_live_head_returns_false_without_creating_dir_when_no_manifest`：新建 store 未录制任何步骤，调用 `ensure_live_head()` 返回 `Ok(false)`，且 `store.root` 目录不存在；录制 1 步并 `checkout(Some(1))` 后再调 `ensure_live_head()` 返回 `Ok(true)`；再次调用返回 `Ok(false)`。
4. `unprecached_modified_file_does_not_corrupt_baseline`：构造超过 `PRECACHE_MAX_FILES`（如 205 个文件）或 >256KB 的文件，scan 后模拟 bash 修改第 205 个文件，调用 `record_step_with_hints`，断言 `manifest.baseline_unavailable` 包含该文件、`baseline/` 下没有改后内容、且 `checkout(Some(1))` 不破坏该文件。
5. `unprecached_mtime_only_touch_is_filtered_by_content_hash`：构造 >200 文件使某文件未进预缓存（大小 <= 1MB），扫描后仅修改其 mtime（重写相同内容），二次扫描断言 `diff.modified` 不包含该文件。

- [ ] **Step 2: 运行新增测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_snapshot::tests`
Expected: FAIL（编译失败或断言失败）。

- [ ] **Step 3: 实现 5 项加固逻辑**

在 `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs` 中：

1. **符号链接校验（`resolve`）**：
   在 `resolve` 词法归一得到 `relative` 后，补充校验函数 `ensure_no_escaping_symlink(&self.workspace_root, &relative)`：
   - 用 `fs::canonicalize(&self.workspace_root)` 获取 `canonical_root`（若 workspace 尚不存在则直接 `Ok(())`）。
   - 对 `target = self.workspace_root.join(&relative)`：
     - 若 `fs::symlink_metadata(&target)` 存在且 `meta.file_type().is_symlink()`：必须 `fs::canonicalize(&target)` 成功且 `starts_with(&canonical_root)`，否则 `bail!("符号链接 {} 越出 workspace", target.display())`。
   - 从 `target` 向上找第一个存在的祖先目录 `ancestor`：
     - `let canon = fs::canonicalize(ancestor)?;`
     - 若 `!canon.starts_with(&canonical_root)`，`bail!("路径祖先 {} 经符号链接越出 workspace", ancestor.display())`。

2. **`display_rel_path`**：
   ```rust
   pub(crate) fn display_rel_path(&self, path: &Path) -> String {
       match self.resolve(path) {
           Ok(rel) => path_to_wire(&rel),
           Err(_) => path.to_string_lossy().into_owned(),
       }
   }
   ```

3. **`ensure_live_head(&self) -> anyhow::Result<bool>`**：
   - 先检查 `!self.manifest_path().exists()`：直接 `return Ok(false)`（不建目录、不写文件）。
   - 持锁读 manifest：若 `manifest.checkout_step.is_none()` 返回 `Ok(false)`；否则执行还原 LIVE 逻辑并返回 `Ok(true)`。

4. **`Manifest.baseline_unavailable` 与 `WorkspaceDiff` 区分**：
   - 在 `Manifest` 新增：
     ```rust
     #[serde(default)]
     baseline_unavailable: BTreeSet<String>,
     ```
   - `record_step_with_hints` 中，当某文件在 `modified`（非新创建）且 `hints` 中不含该文件、且 `manifest.baseline_exists` 尚未记录该文件时：
     - **不**调用 `capture_baseline_locked`（因为此时磁盘已是改后内容）；
     - 将 `wire` 插入 `manifest.baseline_unavailable`。
   - `checkout_step_locked` 还原某个 `wire` 时，若该步及之前无快照覆盖且 `manifest.baseline_unavailable.contains(&wire)`，则 `continue` 跳过，不删也不覆写。

5. **FNV-1a 64-bit 内容哈希防 `touch` 误判**：
   - 在 `FileMeta` 新增 `content_hash: Option<u64>`。
   - 扫描文件时若未预缓存且 `len <= 1_048_576`（1 MiB），读取并计算 64-bit FNV-1a（`offset = 0xcbf29ce484222325`, `prime = 0x100000001b3`）。
   - `diff` 比对时，若 `prev.len == curr.len && prev.mtime != curr.mtime` 且两边 `content_hash` 均为 `Some(h1) == Some(h2)`，则视为未修改，不加入 `modified`。

- [ ] **Step 4: 运行测试确认全绿**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_snapshot::tests`
Expected: PASS（全部旧测试 + 5 条新测试通过）。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs
git commit -m "fix(preview): guard symlinks, unprecached bash baselines, and live head restore"
```

---

### Task 3: 加固后端 RPC、Turn 护栏、异步 I/O 隔离与会话删除清理（P0 #2, P0 #3, P1 #7, P2 #9, P2 #10）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:1380-1445`

**Interfaces:**
- Consumes: Task 2 的 `PreviewSnapshotStore::ensure_live_head() -> Result<bool>` 与 `display_rel_path(&Path) -> String`。
- Produces:
  - `ThreadStore::purge_preview_store(&self, thread_id: &str, storage_root: &Path)`
  - `ThreadStore::cached_preview_stores(&self) -> Vec<Arc<PreviewSnapshotStore>>`
  - `rpc::preview::checkout` 新增参数 `turn_running: bool`（或封装校验），`turn_running && step.is_some()` 时返回 `RpcError::invalid_params("cannot rewind preview while a turn is running")`；所有磁盘 I/O 经 `tokio::task::spawn_blocking` 执行。
  - `rpc/turn.rs` 在 `turn/start` 前无条件（不受 `preview_enabled()` 门控）经 `spawn_blocking` 调用 `ensure_live_head()`。
  - `rpc/flags.rs` 在 `flags/set` 关闭 `live_preview` 时遍历 `state.workspaces` 中所有已缓存 `preview_stores` 经 `spawn_blocking` 调用 `ensure_live_head()`。
  - `turn_driver.rs` 中 `write`/`edit` 的 `capture_baseline_if_needed` 与 `record_step` 改走 `spawn_blocking`，且 `summary` 使用 `display_rel_path`。
  - `rpc/thread/lifecycle/delete.rs` 删除会话成功后清理快照目录与缓存。

- [ ] **Step 1: 为新行为编写失败测试**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs` 的 `#[cfg(test)] mod tests` 新增：
   - `checkout_rejects_rewind_while_turn_is_running_but_allows_live`：调用 `checkout(..., /*turn_running=*/ true, &json!({ "step": 1 }))` 断言返回 `invalid_params`；`step: null` 断言成功。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`（或现有测试模块）新增：
   - `purge_preview_store_removes_cache_and_snapshot_dir`：创建快照落盘后调用 `purge_preview_store`，断言 `<storage_root>/preview-snapshots/<thread_id>` 已被删除且缓存不再持有旧实例。
3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 中确认或新增：
   - `write` 传入工作区绝对路径时，`PreviewSnapshotAdded` 中的 `summary` 包含相对路径（如 `更新 src/a.txt`）而非绝对路径前缀。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server rpc::preview::tests`
Expected: FAIL。

- [ ] **Step 3: 逐文件实现**

1. `thread_store/mod.rs`：
   - 新增 `cached_preview_stores(&self) -> Vec<Arc<PreviewSnapshotStore>>`。
   - 新增 `purge_preview_store(&self, thread_id: &str, storage_root: &Path)`：先从 `self.preview_stores` 移除，再若 `storage_root.join("preview-snapshots").join(thread_id)` 存在则 `fs::remove_dir_all`（失败打 `tracing::warn!`）。
2. `rpc/preview.rs`：
   - `checkout` 增加 `turn_running: bool` 参数：
     ```rust
     if turn_running && step.is_some() {
         return Err(RpcError::invalid_params(
             "cannot rewind preview while a turn is running",
         ));
     }
     ```
   - `handle()` 计算 `let turn_running = state.threads.get(&thread_id).is_some_and(|s| s.active_turn_id.is_some());`，并将 `timeline` / `checkout` / `set_step_skipped` 包装到 `tokio::task::spawn_blocking(move || ...)` 中（`JoinError` 映射为 `RpcError::internal`）。
3. `rpc/turn.rs`：
   - 移除 `if store.preview_enabled()` 外层判断，改为直接获取 `let preview_store = store.preview_store(thread_id, &storage_root);` 并在 `tokio::task::spawn_blocking(move || preview_store.ensure_live_head()).await` 中执行（无 manifest 时零副作用 no-op）。
4. `rpc/flags.rs`：
   - 在 `"flags/set"` 成功响应后（或响应前），若 `name == "live_preview" && !enabled`，收集 `state.workspaces` 中所有 `ThreadStore` 的 `cached_preview_stores()`，丢进 `tokio::task::spawn_blocking` 逐个调用 `ensure_live_head()`（单条失败记 `tracing::warn!`）。
5. `rpc/thread/lifecycle/delete.rs`：
   - 在 `Ok(DeleteOutcome::Deleted { .. })` 分支，获取 `storage_root = crate::server::instance_home_dir()`，在 `tokio::task::spawn_blocking(move || store.purge_preview_store(&tid, &storage_root)).await` 清理快照与缓存。
6. `server/driver/turn_driver.rs`：
   - `write`/`edit` 的 `ToolCallStart`：把 `capture_baseline_if_needed` 放进 `tokio::task::spawn_blocking`。
   - `write`/`edit` 的 `ToolCallEnd`：在 `tokio::task::spawn_blocking` 中同时计算 `let display = preview_store.display_rel_path(&rel);`、构建 `summary = preview_summary_for(&display)` 并执行 `preview_store.record_step(...)`。

- [ ] **Step 4: 运行后端测试验证**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview`
Expected: PASS（含 `rpc::preview::tests`、`server::tests::turn` 等全部通过）。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(preview): block rewind during active turn, offload I/O, and purge on delete"
```

---

### Task 4: 加固 `preview_urls.rs` 与 Dev Server URL 增量探测缓存（P1 #4, P2 #12 后端）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs:218-256`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs:16-100`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs`（或构造 `ThreadSession` / 启动 `watch_processes` 的调用点）

**Interfaces:**
- Consumes: `yi_agent_tools::ProcessManager::read(selector, Some(cursor), max_bytes)` 返回的 `ProcessReadResult { stdout, stderr, next_cursor, .. }`。
- Produces:
  - `preview_urls::extract_local_urls(text: &str) -> Vec<String>`：剥除句尾 `.`/`;`/`:`/`!`/`?`；端口必须满足 `1..=65535`；支持 `http://[::1]:<port>` 并归一化为 `http://localhost:<port>`。
  - `preview_urls::merge_detected_urls(existing: &mut Vec<String>, newly_found: Vec<String>) -> bool`：合并去重（最新在前），返回是否发现了新 URL。
  - `ThreadSession.detected_urls: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>`。
  - `watch_processes` 处理 `ProcessEvent::Output` 增量读取并更新 `detected_urls`，**仅发现新 URL 时**发出 `Notification::ProcessUpdated { thread_id, process_id, state: "running" }`。
  - `rpc/process.rs` 的 `process/list` 合并缓存与当前尾部输出。

- [ ] **Step 1: 为 `preview_urls.rs` 与 `watch_processes` 编写失败测试**

1. 在 `preview_urls.rs` 的 `tests` 新增：
   - `strips_trailing_sentence_punctuation`：`"Server ready at http://localhost:5173/."` 与 `"see http://127.0.0.1:3000;"` 均提取出干净 URL。
   - `rejects_zero_and_overflow_ports`：`http://localhost:0` 与 `http://localhost:99999` 均被忽略。
   - `normalizes_ipv6_loopback_to_localhost`：`http://[::1]:5173/app` 提取为 `http://localhost:5173/app`。
   - `merge_detected_urls_reports_new_and_preserves_latest_first`：验证合并去重与返回值。
2. 在 `rpc/process.rs` 的 `tests` 新增：
   - `merges_cached_urls_even_when_tail_output_lost_banner`：验证当尾部输出不含 URL 但缓存里有启动横幅 URL 时，`detected_urls` 依然保留。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_urls`
Expected: FAIL。

- [ ] **Step 3: 实现 `preview_urls.rs`、增量 watcher 与 `process/list` 合并**

1. `preview_urls.rs`：
   - 截取 `url` 后循环去除句尾标点：`let url = url.trim_end_matches(|c: char| matches!(c, '.' | ';' | ':' | '!' | '?'));`。
   - 解析 `host_port`：支持 `[::1]:<port>` 与 `localhost`/`127.0.0.1`/`0.0.0.0`：
     - `let (host, port) = if let Some(rest) = host_port.strip_prefix("[::1]:") { ("[::1]", rest) } else { host_port.split_once(':')? };`
     - `let valid_port = port.parse::<u16>().is_ok_and(|p| p > 0);`
     - `host == "0.0.0.0"` 或 `host == "[::1]"` 统一替换为 `http://localhost:`。
   - 新增 `pub fn merge_detected_urls(existing: &mut Vec<String>, newly_found: Vec<String>) -> bool`。
2. `session.rs`：
   - 在 `ThreadSession` 增加 `pub detected_urls: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>`（在所有构造点初始化为 `Arc::new(std::sync::Mutex::new(HashMap::new()))`）。
3. `server/watchers.rs`：
   - `watch_processes` 增加参数 `detected_urls: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>`。
   - 在循环内维护 `cursors: HashMap<String, u64>`。
   - 收到 `ProcessEvent::Output { process_id }`：
     - 取 `let cursor = cursors.get(&process_id).copied().unwrap_or(0);`
     - 调用 `manager.read(ProcessSelector::Id(process_id.clone()), Some(cursor), 64 * 1024).await`；成功则更新 `cursors.insert(process_id.clone(), res.next_cursor)`，提取 `newly_found = extract_local_urls(&format!("{}\n{}", res.stdout, res.stderr))`。
     - 若 `!newly_found.is_empty()`，加锁调用 `merge_detected_urls`；仅返回 `true` 时发 `Notification::ProcessUpdated { thread_id, process_id, state: "running" }`。
   - 收到 `Exited` / `Killed` 时执行 `cursors.remove(&process_id)`。
4. `rpc/process.rs`：
   - `process/list` 从 `session.detected_urls` 读出该进程的缓存 URL，与 `extract_local_urls(&combined)` 合并后挂到 `detected_urls` 字段。

- [ ] **Step 4: 运行测试验证**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server preview_urls && cargo test -p yi-agent-app-server rpc::process::tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/preview_urls.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/session.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/
git commit -m "fix(preview): detect dev server URLs incrementally and harden URL parser"
```

---

### Task 5: 加固前端纯逻辑 `preview.ts` 与 `useNotificationRouter.ts` 类型守卫（P2 #11, P2 #12 前端）

**Files:**
- Modify: `desktop/src/lib/preview.ts`
- Modify: `desktop/src/lib/preview.test.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts:35-45`

**Interfaces:**
- Consumes: `desktop/src/lib/preview.ts` 现有导出。
- Produces:
  - `validatePreviewUrl(raw: string): PreviewUrlResult`：要求有效端口（`1..=65535`），返回主机名小写的规范化 URL。
  - `buildIframeSrc(baseUrl: string, reloadNonce: number): string`：`reloadNonce <= 0` 原样返回；`> 0` 附加或覆盖 `_yi_reload=<reloadNonce>` 查询参数。
  - `isPreviewStep(v: unknown)`：严格校验 `files` 所有元素均为 `string`，且 `turn_id` 为 `string | null | undefined`。

- [ ] **Step 1: 在 `desktop/src/lib/preview.test.ts` 新增失败测试**

添加测试覆盖：
1. `validatePreviewUrl` 拒绝无端口的 `http://localhost`、`localhost`、`http://127.0.0.1`（返回 `{ ok: false, reason: "invalid_url" }`）。
2. `validatePreviewUrl` 规范化大小写主机名：`http://LOCALHOST:5173/App` → `http://localhost:5173/App`（保持路径大小写不变）。
3. `buildIframeSrc("http://localhost:5173/", 0)` 返回 `"http://localhost:5173/"`。
4. `buildIframeSrc("http://localhost:5173/game?level=2#top", 3)` 返回 `"http://localhost:5173/game?level=2&_yi_reload=3#top"`；再次传 `4` 时替换而不是重复追加 `_yi_reload`。

- [ ] **Step 2: 运行 vitest 确认失败**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: FAIL。

- [ ] **Step 3: 实现 `preview.ts` 与 `useNotificationRouter.ts` 改动**

1. `desktop/src/lib/preview.ts`：
   - 在 `validatePreviewUrl` 中检查端口：
     ```ts
     const portNum = Number(parsed.port);
     if (parsed.port === "" || !Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
       return { ok: false, reason: "invalid_url" };
     }
     ```
   - 返回规范化 URL（利用 `parsed.href`，或 `http://${parsed.hostname}:${parsed.port}${parsed.pathname}${parsed.search}${parsed.hash}`，保证主机小写且与 `new URL` 解析完全一致；若原 `preview.test.ts` 中有期望保留 `http://localhost:5173` 无尾斜杠的断言，需检查并保持一致）。
   - 新增导出函数：
     ```ts
     export function buildIframeSrc(baseUrl: string, reloadNonce: number): string {
       if (reloadNonce <= 0) return baseUrl;
       try {
         const u = new URL(baseUrl);
         u.searchParams.set("_yi_reload", String(reloadNonce));
         return u.toString();
       } catch {
         return baseUrl;
       }
     }
     ```
2. `desktop/src/hooks/useNotificationRouter.ts:35-45`：
   ```ts
   function isPreviewStep(v: unknown): v is PreviewStep {
     if (typeof v !== "object" || v === null) return false;
     const s = v as Record<string, unknown>;
     return (
       typeof s.step === "number" &&
       (s.turn_id === null || s.turn_id === undefined || typeof s.turn_id === "string") &&
       typeof s.timestamp_ms === "number" &&
       Array.isArray(s.files) &&
       s.files.every((f) => typeof f === "string") &&
       typeof s.summary === "string" &&
       typeof s.skipped === "boolean"
     );
   }
   ```

- [ ] **Step 4: 运行 vitest 确认通过**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/preview.ts desktop/src/lib/preview.test.ts desktop/src/hooks/useNotificationRouter.ts
git commit -m "fix(desktop): harden preview URL validation, cache-buster src, and step guard"
```

---

### Task 6: 前端状态机同步 `turn/started`、远端槽位门控与无销毁刷新（P0 #2 前端, P1 #8, P2 #11 UI）

**Files:**
- Modify: `desktop/src/lib/previewBus.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/hooks/usePreviewState.ts`
- Modify: `desktop/src/components/LivePreviewPanel.tsx:360-380`
- Modify: `desktop/src/components/LivePreviewPanel.test.tsx`
- Modify: `desktop/src/App.tsx:1220-1265, 2890-2905`

**Interfaces:**
- Consumes: Task 5 的 `buildIframeSrc(baseUrl, reloadNonce)`。
- Produces:
  - `previewBus.ts` 新增 `onPreviewTurnStarted` / `notifyPreviewTurnStarted` / `resetPreviewTurnStartedListeners`。
  - `useNotificationRouter.ts` 在 `turn/started` 时广播 `notifyPreviewTurnStarted({ threadId })`。
  - `usePreviewState.ts` 收到本会话的 `turnStarted` 事件时立即停止自动播放并把 `checkoutStep` 归 `null`。
  - `LivePreviewPanel.tsx` 移除 `<iframe key={state.reloadNonce}>`，改用 `src={buildIframeSrc(liveUrl, state.reloadNonce)}`。
  - `App.tsx` 使用 `effectiveLivePreviewEnabled = livePreviewEnabled && !isRemoteClient() && activeSlot === LOCAL_SLOT`。

- [ ] **Step 1: 在 `desktop/src/components/LivePreviewPanel.test.tsx` 新增/更新失败测试**

添加测试：
1. `reloading_updates_iframe_src_without_remounting_dom_node`：渲染 `LivePreviewPanel`，记下 `const frameBefore = screen.getByTestId("preview-frame")`，将 `state.reloadNonce` 从 `0` 改为 `1` 重新渲染，断言 `screen.getByTestId("preview-frame") === frameBefore`（同一 DOM 节点未被销毁重建）且 `src` 包含 `_yi_reload=1`。
2. （如 `usePreviewState` 已有或新建 `desktop/src/hooks/usePreviewState.test.ts`）测试：当 `checkoutStep === 2` 且 `playing === true` 时触发 `notifyPreviewTurnStarted({ threadId })`，断言 `checkoutStep` 立刻变为 `null` 且 `playing` 变为 `false`。

- [ ] **Step 2: 运行 vitest 确认失败**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实施前端 5 处改动**

1. `desktop/src/lib/previewBus.ts`：
   - 新增 `PreviewTurnStartedEvent { threadId: string }`、`onPreviewTurnStarted`、`notifyPreviewTurnStarted`、`resetPreviewTurnStartedListeners`。
2. `desktop/src/hooks/useNotificationRouter.ts`：
   - 在收到 `turn/started` 通知时（不限于 `inferenceTelemetry` 分支，应在主 `switch` 或独立判断中），调用 `notifyPreviewTurnStarted({ threadId: n.params.thread_id })`。
3. `desktop/src/hooks/usePreviewState.ts`：
   - 在 `useEffect` 订阅 `onPreviewTurnStarted`：当 `enabled` 且 `event.threadId === threadIdRef.current` 时，执行 `setPlaying(false); checkoutRef.current = null; setCheckoutStep(null);`。
4. `desktop/src/components/LivePreviewPanel.tsx:367-373`：
   - 移除 `key={state.reloadNonce}`；将 `src={liveUrl}` 改为 `src={buildIframeSrc(liveUrl, state.reloadNonce)}`。
5. `desktop/src/App.tsx`：
   - 定义：
     ```ts
     const effectiveLivePreviewEnabled =
       livePreviewEnabled && !isRemoteClient() && activeSlot === LOCAL_SLOT;
     ```
   - 将 `usePreviewState({ ..., enabled: effectiveLivePreviewEnabled })`、`prevLivePreviewEnabledRef` 收拾 effect、以及 `ThreadDetailPanel` 的 `preview.enabled` 和 `preview.props` 条件全部替换为 `effectiveLivePreviewEnabled`。

- [ ] **Step 4: 运行前端测试与类型检查**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts src/components/LivePreviewPanel.test.tsx && npx tsc --noEmit`
Expected: PASS（无报错）。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/previewBus.ts \
        desktop/src/hooks/useNotificationRouter.ts \
        desktop/src/hooks/usePreviewState.ts \
        desktop/src/components/LivePreviewPanel.tsx \
        desktop/src/components/LivePreviewPanel.test.tsx \
        desktop/src/App.tsx
git commit -m "fix(desktop): reset replay on turn start, gate remote slots, and avoid iframe remount"
```

---

### Task 7: 全量格式化、进度文档与 CI 门禁验收

**Files:**
- Modify: `docs/project-management/` 下对应模块进度文件（如本次涉及模块项状态更新）

**Interfaces:**
- Consumes: Task 1–6 的全部提交。
- Produces: 格式化完整、`just ci` 与桌面端测试全绿的最终分支状态。

- [ ] **Step 1: 格式化 Rust 代码并运行 Tauri CSP + 前端全量测试**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && \
cd ../desktop/src-tauri && cargo test --test main_window_csp && \
cd .. && npx vitest run src/lib/preview.test.ts src/components/LivePreviewPanel.test.tsx && npx tsc --noEmit
```
Expected: 全部 PASS。

- [ ] **Step 2: 运行项目完整 CI 门禁**

Run: `cd yi-agent-rs && just ci`
Expected: 全部 24 道门禁 PASS。

- [ ] **Step 3: 如有格式化或文档更新则提交**

```bash
git status --short
# 若有变更则提交
git add -A && git commit -m "chore(preview): format and verify CI after hardening"
```
