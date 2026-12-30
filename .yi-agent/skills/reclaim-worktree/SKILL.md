---
name: reclaim-worktree
description: Use when reclaiming merged git worktrees to free disk (回收 worktree / 清理已合入的 worktree / 磁盘满了 / .worktrees 占用过大 / 合并后清理分支与 worktree).
---

# 回收已合入的 worktree

## 不可妥协的四道闸

一个 worktree 只有在下面四条**同时**成立时才能删。少一条就保留，并在汇报里写明原因。

1. **已合入**：`git merge-base --is-ancestor <branch> main` 退出码 0。
   嵌套子 worktree 的 `sdd/*`、`feat/*` 分支常常显示 unmerged，实际是 squash 进 main 的：
   用 patch-id 比对再判断：
   ```bash
   git show <commit> | git patch-id --stable   # 与 main 最近提交逐一比对
   cat .yi-agent/superpowers-kanban/merge.lock.holder  # 空/无此文件 = 锁空闲
   ```
2. **工作区干净**：`git -C <path> status --porcelain` 为空。
   若只有未跟踪文件，先 `diff -q <file> <main 同名文件>` 确认完全一致，`rm` 掉这些副本后再删 worktree。
   有真实修改（`M`）或内容与 main 不同 → 保留，不要用 `--force`。
3. **无活跃卡片**：只读 `.yi-agent/superpowers-kanban/board.json`，该 worktree 对应的卡片状态必须是 `done` 或无卡片。
   `running` / `merge_queued` → 保留。**不要修改或 archive 卡片**：回收只删磁盘，卡片留在看板上。
4. **无占用**：`merge.lock.holder` 的 `card_id` 不指向它；`lsof -d cwd -Fn` 里没有 cwd 落在该目录的进程；
   `ps -ax -o pid,command | grep <worktree 名>` 无命中（注意 `sh -c ... /tmp/*-merge-ci.log` 这类 CI 等待脚本）。

已知要保留的：`.worktrees/win-par-t8`（有唯一未跟踪文件 `transport.rs`）；
`.worktrees/desktop` 不是 git worktree，忽略它；`.worktrees/kanban-delivery-impl` 之类的异常残留单独处理。

## 流程

```bash
# 1. 扫描（只读）：大小 / 合入 / 脏 / 卡片状态 / 锁 / 进程
bash .yi-agent/skills/reclaim-worktree/scripts/scan-worktrees.sh
```

2. **先删大项**（>1G 的用后台进程删，`git worktree remove` 一个 20–70G 的目录要几十秒到两分钟，普通 bash 容易超时）：
   ```bash
   git worktree remove .worktrees/kanban/<dir>
   ```
   `git worktree remove` 删父目录会连它嵌套的子 worktree 目录一起删掉——前提是子分支都已确认合入（见闸 1）。
3. **清元数据**：`git worktree prune -v`（顺带清掉已失效的嵌套子 worktree 元数据）。
4. **删分支**：只删已合入且不再被任何 worktree 检出的分支。
   ```bash
   checked=$(git worktree list --porcelain | grep '^branch ' | sed 's|branch refs/heads/||')
   for b in $(git for-each-ref --merged=main --format='%(refname:short)' refs/heads | grep -v '^main$'); do
     echo "$checked" | grep -qx "$b" || git branch -d "$b"
   done
   ```
   未合入分支 `git branch -d` 会拒绝；**不要默认升级 `-D`**。若已用 patch-id 证明确实 squash 进 main，才能 `-D` 并在汇报里说明。
5. **汇报**：已回收哪些（带大小）、删了哪些分支、还剩哪些及原因、`.worktrees` 当前大小、磁盘可用空间。

## 等合并收尾（最容易翻车）

刚合入的 worktree 经常**不能立刻删**：

- 卡片还是 `running`、`merge.lock.holder` 还是它 → 等 `board.json` 里该卡片变成 `done` **并且** `holder.card_id` 换人（按完整 card_id 比较，别用前缀子串）。
- 合并后还挂着一个等 CI 的 `sh -c` 脚本（cwd 在 worktree 里）→ 等它退出。
- 轮询间隔 5–10s，别每秒狂刷；等不到下一轮再来，别在收尾前强删。

## 常见错误

| 做法 | 后果 |
|---|---|
| 看到 `git worktree list` 里有就全删 | 把 running/merge_queued 卡片的活工作区删了，无法恢复 |
| 用 `git branch -D` 清分支 | 未合入提交直接丢；只有 patch-id 证实已进 main 才可用 |
| 删除前不查 `lsof -d cwd` | 删掉正在编译/跑 CI 的 worktree，构建中途炸 |
| 对 `.worktrees` 全量 `du -sh` | 大目录会超时；用逐项 `du -sh .worktrees/kanban/*/` |
| 顺手 archive / 改卡片 | 用户明确要求：卡片保留在看板上 |
| 拿删 worktree 代替 target 清理 | 主仓库 `yi-agent-rs/target` 的缓存归 `just reclaim`，不是这个 skill |
