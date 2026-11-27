# 看板状态流转冒烟测试（实验性）

日期：2026-11-27
状态：实验性 / 一次性
范围：**只用于验证 superpowers 看板的卡片状态流转**，不产出任何产品功能。

## 1. 目的

看板（`superpowers-kanban`）的状态机是「排队 → 启动 → 跑完 → 等验收 → 合并 →
完成」，而这条链路上每一步都由不同角色写入（daemon 写排队/启动，
模型写 `awaiting_merge` / `needs_you`，用户确认后写 `merge_queued`，合并轮写
`done`）。这条链路此前只在真实需求上被动验证过，没有一条可以反复重跑的
最小用例。

本 spec 定义一张**故意做得很小**的卡，用来在任意时刻重放一遍状态流转，
确认：

1. `add` 后卡以 `Queued` 出现，并被 daemon 在下一个 tick 认领；
2. 卡片会话在 `.worktrees/kanban/<card-id>` 里启动，工作树干净可编译；
3. 模型跑完计划后能把卡写成 `awaiting_merge`，而不是僵在 `running`；
4. 用户确认后 `merge-request` 能把卡排进合并队列并最终落到 `done`。

## 2. 非目标

- **不改任何生产代码、测试、构建配置。** 唯一允许的产物是新增文件。
- 不验证限流窗口、并发上限、日历配置的边界行为（那是 `quota.rs` 的职责）。
- 不验证合并冲突路径、冷恢复路径。
- 不追求覆盖率，不追求长期维护；这是一次性实验，用完即可 `archive` / `purge`。

## 3. 产物

改动只落在两个新增文件上，均在仓库内、不参与构建：

| 文件 | 内容 |
|---|---|
| `docs/experimental/kanban-smoke-probe.md` | 一页说明：这张卡是什么、产物是什么、怎么判读结果 |
| `scripts/kanban-smoke-probe.sh` | 一个自检脚本：断言仓库关键目录存在、打印分支与 HEAD |

两者都不被 `just ci`、`cargo test`、`npm build` 引用，因此合入 `main` 也不会
影响任何门禁。

## 4. 验收判据

全部以**可执行命令**或**看板实际状态**为准，不写主观描述：

| # | 判据 | 验证方式 |
|---|---|---|
| 1 | 卡片进入 `Queued` 并出现 workdir | `superpowers-kanban list`，行内有 `@ <worktree>` |
| 2 | 工作树里两个新文件都存在 | `test -f docs/experimental/kanban-smoke-probe.md && test -f scripts/kanban-smoke-probe.sh` |
| 3 | 自检脚本可执行且退出码为 0 | `bash scripts/kanban-smoke-probe.sh; echo $?` |
| 4 | 卡能被写成 `awaiting_merge` | `superpowers-kanban list` 显示 `AwaitingMerge` |
| 5 | 确认合并后进入合并队列 | `superpowers-kanban merge-request <id>` 打印 `queued` + `position` |
| 6 | 最终结算为 `done` | `superpowers-kanban list` 显示 `Done` |

## 5. 风险

- 卡片会被 daemon 真实启动一个会话并消耗一次模型调用。产物刻意限制在
  「新增两个小文件」，最坏情况也只是在看完板自动建的 worktree 里留下两个文件。
- 若 daemon 未运行或项目层开关被关，卡会停在 `pending` / `Queued`。这不是卡片的
  缺陷，按 `superpowers-kanban list` 的实际输出如实判读即可。
