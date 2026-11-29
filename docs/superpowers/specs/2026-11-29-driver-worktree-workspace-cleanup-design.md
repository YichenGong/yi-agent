# 驱动 Worktree 索引清理与侧栏硬拦截设计

日期：2026-11-29

## 1. 背景与问题

看板卡片会话创建时，工作目录为插件划出的隔离 worktree（`<project>/.worktrees/kanban/<slug>` 或 `<project>/.worktrees/kanban-merge/<slug>`）。`thread/start` 会把会话 `cwd` 写入全局索引 `~/.yi-agent/workspaces.json`，以便 `thread/listAll`、`store_lookup`、`collect_pinned` 发现冷会话。

当前存在两层缺陷，导致已被删除的看板 worktree 重新以顶层文件夹的形式占满侧栏：

1. **读路径漏网（直接触发点）**：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` 的 `build_list_all_response` 虽然写了 `is_driver_worktree` 抑制逻辑，但它位于 `let Some(metas) = metas else { continue; };` 之后。一旦看板 worktree 在卡片合并、归档或删除后从磁盘消失，`scan_workspace_metas` 返回 `(dir, None)`，`build_list_all_response` 先把 `dir` 推入 `order`（标记 `exists: false`），随即早退跳过 `is_driver_worktree` 抑制。于是每个被删掉的看板 worktree 都变成一个 `<slug> (missing)` 顶层目录组出现在侧栏。
2. **索引缺少回收（深层膨胀）**：`workspaces.json` 只有写入（`start.rs`），在 worktree 被回收（`thread/delete` 的 `worktree_reclaim::remove`，或看板合并、git CLI、人工删除）时从未把对应的 driver worktree 条目从 `workspaces.json` 移除。索引随卡片数量无限膨胀，每次 `thread/listAll` 和 `collect_pinned` 都要重复 `stat` 与驱逐几十条死路径。

## 2. 目标与非目标

### 目标
- 驱动 worktree（`driver_worktree::is_driver_worktree(path)` 为真）在任何状态下（存在、已删除、读取失败、含幽灵组长）都**永不**作为顶层目录组出现在 `thread/listAll` 响应中。
- `thread/delete` 成功删除 driver worktree 时，立即从 `workspaces.json` 移除该路径。
- `thread/listAll` 扫描到已不存在于磁盘上的 driver worktree 条目时，自动批量从 `workspaces.json` 清理，覆盖外部删除与历史残留。

### 非目标
- 不改变 `thread/start` 写入活跃 driver worktree 到 `workspaces.json` 的机制，也不让 `workspace/add` 拒绝 driver worktree（保持冷会话发现、置顶收集和现有集成测试零破坏）。
- 不改变普通用户目录（`!is_driver_worktree`）的失效语义：用户自己的目录从磁盘消失后，仍作为 `exists: false` 顶层组保留在侧栏和 `workspaces.json` 中，由用户自行移除。
- 不改动 `workspace/list`（已通过 `picker_list()` 过滤 driver worktree）与前端组件。

## 3. 设计方案

### 3.1 `WorkspaceIndex::remove_many`（`workspace_index.rs`）

新增批量移除接口：

```rust
pub fn remove_many(&self, paths: &[String]) -> std::io::Result<usize>
```

语义与不变量：
- 入参为空时直接返回 `Ok(0)`，不加锁、不读盘、不写盘。
- 在进程内 `Mutex` 保护下只读一次 `workspaces.json`，用 `HashSet<&str>` 匹配并从 `file.dirs` 中 `retain` 移除命中的条目。
- **仅当移除数量 `> 0` 时**才执行一次原子写盘（`self.write(&file)`），无匹配时返回 `Ok(0)` 且不触碰磁盘。
- 返回本次实际移除的条目数。

### 3.2 读路径硬拦截与惰性自愈（`rpc/thread/content/list_all.rs`）

修改 `build_list_all_response` 的主循环，按 `is_driver_worktree` 分流：

1. 先计算 `let driver_worktree = crate::driver_worktree::is_driver_worktree(Path::new(&dir));`。
2. **当 `driver_worktree == true`**：
   - **永不**将 `dir` 加入 `order` / `seen` / `exists_of`。
   - 若 `metas` 为 `Some(metas)`：只把其中 `m.driver_project.is_some()` 的驱动会话折入 `target = m.driver_project` 对应的项目组（与既有折叠逻辑一致，忽略 `driver_project.is_none()` 的幽灵组长或其他条目）。
   - 若 `metas` 为 `None`：
     - 仅当 `!Path::new(&dir).is_dir()`（确认目录已不存在于磁盘，而非短暂 IO/权限抖动）时，将 `dir` 记入 `stale_driver_worktrees: Vec<String>`；
     - 无论如何直接 `continue`，绝不产出顶层组。
3. **当 `driver_worktree == false`**（普通用户目录）：
   - 保持既有逻辑不变：加入 `order`/`seen`/`exists_of`；`metas == None` 时留空组（`exists: false` 或读错误降级）；`metas == Some(metas)` 时保留 `own`（若 `!own.is_empty() || metas.is_empty()`）并将驱动会话折入 `driver_project`。
4. **循环结束后、`collect_pinned(workspaces)` 之前**：
   - 若 `!stale_driver_worktrees.is_empty()`，调用 `workspaces.remove_many(&stale_driver_worktrees)`；
   - 写盘失败只记一行 `eprintln!("[app-server] failed to prune stale driver worktrees: {e}")`，不阻断 `thread/listAll` 正常返回；
   - 放在 `collect_pinned` 之前可让随后的 `collect_pinned` 立即少扫这批死目录。

### 3.3 删除会话时的即时回收（`rpc/thread/lifecycle/delete.rs`）

在 `thread/delete` 处，当 `worktree_reclaim::remove(path, Path::new(project), force)` 返回 `Ok(())` 时：
- 仅在 `crate::driver_worktree::is_driver_worktree(path)` 为真时（防御性保护，正常情况下 `reclaim` 已校验），调用 `state.workspaces.remove(path)`；
- 移除失败只记 `eprintln!("[app-server] failed to prune removed worktree {} from workspace index: {e}", path.display())`，不阻断 `thread/delete` 响应，也不影响既有空成功体形状；
- 当 `worktree_reclaim::remove` 返回 `Err(_)` 或判定为 `Keep` / `None` 时，不修改 `workspaces.json`。

说明：`worktree_reclaim::decide` 构造的 `path` 已经过 `canonicalize()`，与 `start.rs` 写入 `workspaces.json` 的键完全同口径；且即使 `path` 已被删除，传入已规范化的 `path` 仍与索引里的字符串精确匹配。

## 4. 边界情况与错误处理

- **目录存在但 `list_dir` 报 IO/权限错误**：`Path::new(&dir).is_dir()` 仍为 `true`，不会把 `dir` 塞进 `stale_driver_worktrees`，防止瞬时权限问题误删活跃卡片的索引记录；同时因为 `driver_worktree == true` 已拦截，也不会冒出顶层组。
- **并发 `thread/listAll` 与 `thread/start`**：`WorkspaceIndex` 的读-改-写受进程内 `Mutex` 串行化，且使用临时文件 + `rename` 原子替换；`remove_many` 只删 `stale_driver_worktrees` 中的精确路径，不会误伤并发新加的其他 worktree。
- **用户自己的 `.worktrees/<branch>`**：`driver_worktree::is_driver_worktree` 只精确匹配 `.worktrees/kanban` 与 `.worktrees/kanban-merge`，不会影响用户手工创建的 worktree。
- **合并 worktree（`.worktrees/kanban-merge/<slug>`）**：同样命中 `is_driver_worktree`，享有相同的硬拦截与自愈清理。

## 5. 测试计划

1. **单元测试（`workspace_index.rs`）**：
   - `remove_many_prunes_matching_entries_and_returns_count`：批量移除多条匹配路径、保留其他路径、返回准确计数。
   - `remove_many_noop_when_nothing_matches`：空切片或无匹配项时不创建/改写文件，返回 `0`。
2. **集成测试（`server/tests/thread_index.rs`）**：
   - `list_all_hides_and_prunes_missing_driver_worktrees_but_keeps_missing_user_dirs`：
     - 在索引中同时登记：有效主项目、已从磁盘删除的 `.worktrees/kanban/<slug>`、已从磁盘删除的 `.worktrees/kanban-merge/<slug>`、已从磁盘删除的普通用户目录、磁盘上仍存在的活跃看板 worktree（含卡片会话）。
     - 调用 `thread/listAll`：
       - 两个已删驱动 worktree 均不出现在 `groups` 中，且已从 `workspaces.json` 清除；
       - 已删普通用户目录仍以 `exists: false` 出现在 `groups` 中，且保留在 `workspaces.json`；
       - 活跃看板 worktree 不顶层成组、仍保留在 `workspaces.json` 中，且其卡片会话照常折进主项目组。
   - `thread_delete_prunes_reclaimed_driver_worktree_from_workspace_index`：
     - 创建真实 git 项目与干净已并入的看板 worktree，写入卡片会话 meta，将项目与 worktree 加入索引；
     - 调用 `thread/delete` 回收该会话与 worktree；
     - 断言 worktree 目录已删除，且该路径已同步从 `workspaces.json` 移除（主项目仍保留）。

## 6. 验收标准

- `yi-agent-rs` 下 `cargo fmt --all` 无 diff；
- `just test-crate yi-agent-app-server` 与 `just ci` 全绿。
