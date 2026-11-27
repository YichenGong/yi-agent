# 看板冒烟探针

这是一次性实验产物，用于验证 superpowers 看板的状态流转是否完整。

- 设计依据：`docs/superpowers/specs/2026-11-27-experimental-kanban-board-test-design.md`
- 自检脚本：`scripts/kanban-smoke-probe.sh`
- 期望寿命：一次实验，结束后由用户决定 `archive` 或 `purge`

## 判读

1. 卡片从 `Queued` 走到 `AwaitingMerge`，说明 daemon 认领、会话启动、
   模型回报三步都正常。
2. 脚本退出码为 0，说明卡片 worktree 的检出可用。
3. 用户确认合并后卡片进入 `MergeQueued`，最终 `Done`。
