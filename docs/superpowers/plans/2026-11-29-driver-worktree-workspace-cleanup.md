# 驱动 Worktree 索引清理与侧栏硬拦截 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 防止已删除或读取失败的驱动 worktree（`.worktrees/kanban/*`、`.worktrees/kanban-merge/*`）以顶层目录组出现在 `thread/listAll` 侧栏中，并在 `thread/delete` 回收 worktree 及 `thread/listAll` 扫到失效驱动 worktree 时自动清理 `workspaces.json`。

**Architecture:** 在 `WorkspaceIndex` 新增批量原子移除原语 `remove_many`；在 `rpc/thread/content/list_all.rs` 的 `build_list_all_response` 中将 `is_driver_worktree` 判定提前到 `order.push` 与 `metas == None` 早退之前，使驱动 worktree 永不顶层成组，并收集磁盘已消失的驱动 worktree 在 `collect_pinned` 之前批量清理；在 `rpc/thread/lifecycle/delete.rs` 中当 `worktree_reclaim::remove` 成功时立即从 `workspaces` 摘除对应路径。

**Tech Stack:** Rust (`yi-agent-app-server` crate), `tokio`, `serde_json`, `tempfile`, `git`.

## Global Constraints

- 仅修改 `yi-agent-rs/crates/yi-agent-app-server/`，不改动 `workspace/list`（已走 `picker_list`）、`thread/start`、`workspace/add` 与前端代码。
- 普通用户目录（`!is_driver_worktree`）从磁盘删除后仍必须以 `exists: false` 顶层组保留在 `thread/listAll` 与 `workspaces.json` 中。
- 磁盘上仍存在的活跃驱动 worktree 必须保留在 `workspaces.json` 中，其卡片会话照常折进 `driver_project` 对应的项目组。
- 目录仍存在但 `list_dir` 失败的驱动 worktree 不得从 `workspaces.json` 删除，且不得产出顶层组。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`、`just test-crate yi-agent-app-server` 与 `just ci`。
- Commit message 不写 `Co-Authored-By` 行，使用 conventional commits 风格。

---

## File Structure

- Modify `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs`
  - 新增 `WorkspaceIndex::remove_many(&self, paths: &[String]) -> std::io::Result<usize>` 与两个单元测试。
- Modify `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
  - 重构 `build_list_all_response` 循环：对 `is_driver_worktree` 提前分流拦截，并在扫描结束后、`collect_pinned` 之前调用 `workspaces.remove_many(&stale_driver_worktrees)`。
- Modify `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
  - `worktree_reclaim::remove` 成功且命中 `is_driver_worktree(path)` 时立即调用 `state.workspaces.remove(path)`。
- Modify `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs`
  - 给 `Harness` 增加 `workspaces_path(&self) -> PathBuf` 测试辅助方法，供集成测试直接读取 `workspaces.json` 验证索引清理结果。
- Modify `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`
  - 新增 `thread/listAll` 与 `thread/delete` 两条端到端集成测试。

---

### Task 1: 为 `WorkspaceIndex` 新增批量移除方法 `remove_many`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs:91-100`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs:287-306`

**Interfaces:**
- Consumes: `WorkspaceIndex::read(&self)`, `WorkspaceIndex::write(&self, &WorkspacesFile)`, `self.lock`
- Produces:
  - `pub fn WorkspaceIndex::remove_many(&self, paths: &[String]) -> std::io::Result<usize>`

- [ ] **Step 1: Write the failing unit tests in `workspace_index.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs` 的 `remove_missing_is_ok` 测试之后追加：

```rust
    #[test]
    fn remove_many_prunes_matching_entries_and_returns_count() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        idx.add(Path::new("/tmp/b")).unwrap();
        idx.add(Path::new("/tmp/c")).unwrap();

        let removed = idx
            .remove_many(&["/tmp/a".to_string(), "/tmp/c".to_string(), "/tmp/nope".to_string()])
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(idx.list(), vec!["/tmp/b".to_string()]);
    }

    #[test]
    fn remove_many_noop_when_nothing_matches() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        let idx = WorkspaceIndex::new(path.clone());

        // 空切片与无匹配时均不写盘。
        assert_eq!(idx.remove_many(&[]).unwrap(), 0);
        assert!(!path.exists(), "empty remove_many must not create the file");

        assert_eq!(idx.remove_many(&["/tmp/nope".to_string()]).unwrap(), 0);
        assert!(!path.exists(), "unmatched remove_many must not write the file");
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(remove_many_)'
```
Expected: FAIL with compile error `no method named 'remove_many' found for struct 'WorkspaceIndex'`.

- [ ] **Step 3: Implement `WorkspaceIndex::remove_many`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs` 的 `remove(&self, path: &Path)` 方法之后新增：

```rust
    /// 批量从索引移除已规范化的路径字符串；仅当确有条目被移除时才写盘。
    ///
    /// 返回本次实际移除的条目数。入参为空或无命中时不触碰磁盘，避免在
    /// `thread/listAll` 这类高频读路径上制造无意义的写盘。
    pub fn remove_many(&self, paths: &[String]) -> std::io::Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let targets: std::collections::HashSet<&str> = paths.iter().map(String::as_str).collect();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        let before = file.dirs.len();
        file.dirs.retain(|d| !targets.contains(d.as_str()));
        let removed = before - file.dirs.len();
        if removed == 0 {
            return Ok(0);
        }
        self.write(&file)?;
        Ok(removed)
    }
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(workspace_index::tests)'
```
Expected: PASS (all `workspace_index::tests` green).

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs
git commit -m "feat(app-server): add WorkspaceIndex::remove_many for batch pruning"
```

---

### Task 2: `thread/listAll` 硬拦截驱动 worktree 并惰性清理失效条目

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs:145-217`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs:593-615`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs:2200-2214`

**Interfaces:**
- Consumes: `WorkspaceIndex::remove_many(&self, &[String]) -> std::io::Result<usize>`, `crate::driver_worktree::is_driver_worktree(&Path) -> bool`
- Produces:
  - `Harness::workspaces_path(&self) -> PathBuf`（供 Task 2 与 Task 3 的集成测试读取 `workspaces.json`）
  - 更新后的 `build_list_all_response`：驱动 worktree 永不进入 `groups`，且已不存在于磁盘的驱动 worktree 在 `collect_pinned` 之前批量从 `workspaces.json` 移除。

- [ ] **Step 1: Add `Harness::workspaces_path` helper in `server/tests/mod.rs`**

检查 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs` 中 `impl Harness`（紧接 `struct Harness` 下方），添加一个只读方法返回测试隔离目录里的 `workspaces.json` 路径：

```rust
    pub(crate) fn workspaces_path(&self) -> PathBuf {
        self._index_dir.path().join("workspaces.json")
    }
```

- [ ] **Step 2: Write the failing integration test in `server/tests/thread_index.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` 的 `workspace_list_hides_card_worktrees` 测试之后追加：

```rust
/// 已被删除的驱动 worktree（`.worktrees/kanban/*` 与 `.worktrees/kanban-merge/*`）
/// 绝不能以 `exists: false` 顶层目录组出现在 `thread/listAll` 里，且会在扫描时自动从
/// `workspaces.json` 清理；而普通用户目录即使已删除也必须照旧保留，活跃看板 worktree
/// 必须留在索引里并继续把卡片会话折进主项目组。
#[tokio::test(flavor = "multi_thread")]
async fn list_all_hides_and_prunes_missing_driver_worktrees_but_keeps_missing_user_dirs() {
    let dir = tempfile::TempDir::new().unwrap();
    let project = git_project(&dir.path().join("proj"));
    let live_wt = git_kanban_worktree(&project, "card-live");
    let gone_wt = git_kanban_worktree(&project, "card-gone");
    let gone_merge_wt = project.join(".worktrees/kanban-merge/card-merge-gone");
    std::fs::create_dir_all(&gone_merge_wt).unwrap();
    let gone_merge_wt = gone_merge_wt.canonicalize().unwrap();
    let gone_user_dir = dir.path().join("user-deleted");
    std::fs::create_dir_all(&gone_user_dir).unwrap();
    let gone_user_dir = gone_user_dir.canonicalize().unwrap();

    write_meta(
        &live_wt,
        "t-live-card",
        "看板 · card-live",
        Some(&project.to_string_lossy()),
        Some("card-live"),
    );

    let mut h = Harness::new();
    initialize(&mut h).await;
    let p = project.to_string_lossy().to_string();
    let live_w = live_wt.to_string_lossy().to_string();
    let gone_w = gone_wt.to_string_lossy().to_string();
    let gone_merge_w = gone_merge_wt.to_string_lossy().to_string();
    let gone_user_s = gone_user_dir.to_string_lossy().to_string();

    add_workspace(&mut h, 11, &p).await;
    add_workspace(&mut h, 12, &live_w).await;
    add_workspace(&mut h, 13, &gone_w).await;
    add_workspace(&mut h, 14, &gone_merge_w).await;
    add_workspace(&mut h, 15, &gone_user_s).await;

    // 模拟外部删除（如看板合并或人工移除 worktree / 目录）。
    crate::worktree_reclaim::remove(&gone_wt, &project, true).unwrap();
    std::fs::remove_dir_all(&gone_merge_wt).unwrap();
    std::fs::remove_dir_all(&gone_user_dir).unwrap();

    let all = list_all(&mut h).await;
    let groups = all["result"]["groups"].as_array().unwrap();

    // 1. 已删除的看板与合并 worktree 均不得出现在顶层 groups 中。
    assert!(
        !groups.iter().any(|g| g["workspace"] == gone_w.as_str()),
        "missing kanban worktree must not become a top-level group: {all}"
    );
    assert!(
        !groups
            .iter()
            .any(|g| g["workspace"] == gone_merge_w.as_str()),
        "missing kanban-merge worktree must not become a top-level group: {all}"
    );
    assert!(
        !groups.iter().any(|g| g["workspace"] == live_w.as_str()),
        "live kanban worktree must not become a top-level group: {all}"
    );

    // 2. 已删除的普通用户目录必须继续以 exists:false 呈现。
    let user_group = groups
        .iter()
        .find(|g| g["workspace"] == gone_user_s.as_str())
        .unwrap_or_else(|| panic!("missing user dir must stay visible in groups: {all}"));
    assert_eq!(user_group["exists"], serde_json::json!(false));

    // 3. 活跃卡片会话仍折进主项目组。
    let project_group = groups
        .iter()
        .find(|g| g["workspace"] == p.as_str())
        .unwrap_or_else(|| panic!("project group missing: {all}"));
    assert!(
        project_group["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["thread_id"] == serde_json::json!("t-live-card")),
        "live card session must still fold into project group: {all}"
    );

    // 4. workspaces.json 已自动清掉两个死掉的驱动 worktree，同时保留主项目、
    //    活跃驱动 worktree 与失效的普通用户目录。
    let raw = std::fs::read_to_string(h.workspaces_path()).unwrap();
    let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let dirs: Vec<&str> = file["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(!dirs.contains(&gone_w.as_str()), "stale kanban wt should be pruned: {file}");
    assert!(
        !dirs.contains(&gone_merge_w.as_str()),
        "stale kanban-merge wt should be pruned: {file}"
    );
    assert!(dirs.contains(&p.as_str()), "project must remain indexed: {file}");
    assert!(
        dirs.contains(&live_w.as_str()),
        "live kanban wt must remain indexed: {file}"
    );
    assert!(
        dirs.contains(&gone_user_s.as_str()),
        "missing user dir must remain indexed: {file}"
    );

    h.shutdown().await;
}
```

- [ ] **Step 3: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(list_all_hides_and_prunes_missing_driver_worktrees_but_keeps_missing_user_dirs)'
```
Expected: FAIL with `"missing kanban worktree must not become a top-level group"`.

- [ ] **Step 4: Implement hard interception and stale pruning in `list_all.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` 的 `build_list_all_response` 中，将扫描循环与 `collect_pinned` 之前的逻辑替换为：

```rust
    // 组顺序:先索引目录(保持最近在前),再追加索引外的新项目组。
    let mut order: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut exists_of: HashMap<String, bool> = HashMap::new();
    let mut plain: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    let mut cards: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    let mut stale_driver_worktrees: Vec<String> = Vec::new();

    for (dir, metas) in scan_workspace_metas(dirs, seed_lead) {
        // 驱动 worktree(`.worktrees/kanban*`)不是项目：无论目录是否存在、读取是否
        // 失败、里面是否躺着误落盘的幽灵组长，都**永不**顶层成组，也不贡献「自己的
        // 会话」。此前判定写在 `let Some(metas) = metas else { continue; }` 之后，
        // 导致 worktree 被删后早退跳过抑制，反而以 `exists: false` 顶层目录冒出来。
        let driver_worktree = crate::driver_worktree::is_driver_worktree(Path::new(&dir));
        if driver_worktree {
            let Some(metas) = metas else {
                // 仅当确认目录已从磁盘消失才回收索引；目录还在只是临时 IO/权限错误时
                // 不动索引，避免误删活跃卡片会话的发现入口。
                if !Path::new(&dir).is_dir() {
                    stale_driver_worktrees.push(dir);
                }
                continue;
            };
            // 驱动会话:归入 driver_project 指定的组(可为索引外的项目)。
            for m in metas.iter().filter(|m| m.driver_project.is_some()) {
                let target = m.driver_project.clone().unwrap();
                if seen.insert(target.clone()) {
                    order.push(target.clone());
                    exists_of.insert(target.clone(), Path::new(&target).is_dir());
                }
                exists_of
                    .entry(target.clone())
                    .or_insert_with(|| Path::new(&target).is_dir());
                cards.entry(target).or_default().push(summary(m));
            }
            continue;
        }

        if seen.insert(dir.clone()) {
            order.push(dir.clone());
            exists_of.insert(dir.clone(), Path::new(&dir).is_dir());
        }
        // `None` = 失效目录或读失败：普通用户目录照留（threads 空），与抽取前一致。
        let Some(metas) = metas else {
            continue;
        };
        let own: Vec<_> = metas
            .iter()
            .filter(|m| m.driver_project.is_none())
            .collect();
        // 该目录有「自己的」普通会话(或本就为空)才作为顶层组保留;
        // 否则只含驱动会话，归拢后被抑制。
        if !own.is_empty() || metas.is_empty() {
            for m in own {
                plain.entry(dir.clone()).or_default().push(summary(m));
            }
        } else {
            seen.remove(&dir);
            order.retain(|d| d != &dir);
        }
        // 驱动会话:归入 driver_project 指定的组(可为索引外的项目)。
        for m in metas.iter().filter(|m| m.driver_project.is_some()) {
            let target = m.driver_project.clone().unwrap();
            if seen.insert(target.clone()) {
                order.push(target.clone());
                exists_of.insert(target.clone(), Path::new(&target).is_dir());
            }
            exists_of
                .entry(target.clone())
                .or_insert_with(|| Path::new(&target).is_dir());
            cards.entry(target).or_default().push(summary(m));
        }
    }

    // 惰性自愈：把本次扫到的已消失驱动 worktree 一次性从 `workspaces.json` 摘除，
    // 放在 `collect_pinned` 之前让后续置顶收集立刻少扫这批死路径。失败只记日志，
    // 不阻断 `thread/listAll` 正常返回。
    if !stale_driver_worktrees.is_empty()
        && let Err(e) = workspaces.remove_many(&stale_driver_worktrees)
    {
        eprintln!("[app-server] failed to prune stale driver worktrees: {e}");
    }
```

- [ ] **Step 5: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(list_all_hides_and_prunes_missing_driver_worktrees_but_keeps_missing_user_dirs) | test(list_all_never_treats_a_card_worktree_as_a_project_with_a_lead) | test(workspace_list_hides_card_worktrees)'
```
Expected: PASS (all 3 tests green).

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "fix(app-server): never expose missing driver worktrees in listAll and prune stale entries"
```

---

### Task 3: `thread/delete` 回收驱动 worktree 后立即同步移除索引条目

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs:231-247`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: `WorkspaceIndex::remove(&self, &Path)`, `crate::driver_worktree::is_driver_worktree(&Path)`, `Harness::workspaces_path(&self)`
- Produces: `thread/delete` 在 `worktree_reclaim::remove` 成功时立即从 `workspaces.json` 移除该 driver worktree 路径。

- [ ] **Step 1: Write the failing integration test in `server/tests/thread_index.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` 刚添加的 `list_all_hides_and_prunes_missing_driver_worktrees_but_keeps_missing_user_dirs` 之后追加：

```rust
/// `thread/delete` 成功回收卡片 worktree 后，必须立即从 `workspaces.json` 移除该路径，
/// 不必等到下一次 `thread/listAll` 惰性清理。
#[tokio::test(flavor = "multi_thread")]
async fn thread_delete_prunes_reclaimed_driver_worktree_from_workspace_index() {
    let dir = tempfile::TempDir::new().unwrap();
    let project = git_project(&dir.path().join("proj"));
    let wt = git_kanban_worktree(&project, "card-reclaim");
    let p = project.to_string_lossy().to_string();
    let w = wt.to_string_lossy().to_string();

    write_meta(&wt, "t-card-reclaim", "看板 · card-reclaim", Some(&p), Some("card-reclaim"));

    let mut h = Harness::new();
    initialize(&mut h).await;
    add_workspace(&mut h, 11, &p).await;
    add_workspace(&mut h, 12, &w).await;

    // 干净且已并入的卡片 worktree：无须确认，直接删除会话并回收 worktree。
    let resp = rpc(
        &mut h,
        13,
        "thread/delete",
        serde_json::json!({ "threadId": "t-card-reclaim" }),
    )
    .await;
    assert_eq!(resp["result"], serde_json::json!({}), "unexpected delete resp: {resp}");
    assert!(!wt.exists(), "worktree directory should have been removed");

    // 无需调用 thread/listAll，`workspaces.json` 必须已经同步摘除该 worktree。
    let raw = std::fs::read_to_string(h.workspaces_path()).unwrap();
    let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let dirs: Vec<&str> = file["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        !dirs.contains(&w.as_str()),
        "reclaimed driver worktree must be removed from workspaces.json immediately: {file}"
    );
    assert!(
        dirs.contains(&p.as_str()),
        "project root must stay in workspaces.json: {file}"
    );

    h.shutdown().await;
}
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_delete_prunes_reclaimed_driver_worktree_from_workspace_index)'
```
Expected: FAIL with `"reclaimed driver worktree must be removed from workspaces.json immediately"`.

- [ ] **Step 3: Remove driver worktree from `state.workspaces` upon successful reclaim in `delete.rs`**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs:231-246`：

```rust
            let mut worktree_failure: Option<serde_json::Value> = None;
            if let (
                crate::worktree_reclaim::WorktreeReclaim::Delete { path }
                | crate::worktree_reclaim::WorktreeReclaim::DestructiveDelete { path, .. },
                Some(project),
            ) = (&reclaim, driver_project.as_deref())
            {
                match crate::worktree_reclaim::remove(path, Path::new(project), force) {
                    Ok(()) => {
                        // worktree 已从磁盘删掉：同步把它从全局目录索引摘除，
                        // 不再等下一次 `thread/listAll` 惰性清理。失败只记日志，
                        // 不影响会话删除成功态。
                        if crate::driver_worktree::is_driver_worktree(path)
                            && let Err(e) = state.workspaces.remove(path)
                        {
                            eprintln!(
                                "[app-server] failed to prune removed worktree {} from workspace index: {e}",
                                path.display()
                            );
                        }
                    }
                    Err(error) => {
                        eprintln!(
                            "[app-server] could not remove the worktree for {thread_id}: {error}"
                        );
                        worktree_failure = Some(json!({
                            "action": "remove",
                            "removed": false,
                            "path": path.to_string_lossy(),
                            "reason": error,
                        }));
                    }
                }
            }
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_delete_prunes_reclaimed_driver_worktree_from_workspace_index)'
```
Expected: PASS.

- [ ] **Step 5: Run crate test suite and full CI verification**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just test-crate yi-agent-app-server && just ci
```
Expected: all checks pass with exit code 0.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "fix(app-server): prune reclaimed driver worktree from workspace index on thread/delete"
```
