# 看板入队前要求 spec/plan 先合入 main（回滚 runner 自动同步）设计文档

## 背景与问题

在看板启动实现卡片时，`yi-agent-kanban-runner` 会执行 `git worktree add <path> -b kanban/<slug>` 创建独立 worktree。该命令只检出 `HEAD` 中已跟踪的文件，不会带入主检出中未跟踪（untracked）的文档。

此前 commit `24a4e09df`（合入提交 `66fb3956d`）试图在 `yi-agent-kanban-runner` 中通过 `sync_card_docs_into_worktree` 把主检出里的未跟踪 spec/plan 文件自动复制到卡片 worktree，并在启动/恢复 prompt 中做路径归一。

这种做法属于 **overdesign（过度设计）**：

1. **违反正确的上游工作流契约**：spec 与 plan 本身就是版本化的设计产物，理应先通过正常分支/worktree 流程提交并合入 `main`，再投入看板排队开发。
2. **引入不必要的隐式状态拷贝与边界维护成本**：在 runner 中额外维护未跟踪文件的拷贝、绝不覆盖判定、路径越界防护与符号链接归一，把本应由 git 保证的一致性变成了运行时补丁。

## 目标与非目标

### 目标

1. **彻底回滚 `24a4e09df`**：移除 `yi-agent-kanban-runner` 中自动拷贝未跟踪 spec/plan 文件及路径归一的全部实现与测试，恢复其简洁职责。
2. **在 `superpowers-kanban` skill 中明确前置约束**：要求在调用 `yi-agent kanban add` 或 `yi-agent kanban promote` 前，`<spec>` 与 `<plan>` 必须已经提交并合入 `main`（无未提交改动），并给出可执行的 `git` 校验命令与未合入时的处理指引。
3. **补充集成测试守住 skill 契约**：在 `yi-agent-skills` 集成测试中校验内置 `superpowers-kanban/SKILL.md` 包含入队前合入 `main` 的校验约束。

### 非目标

- 不在 `yi-agent kanban add` / `promote` CLI 中新增强耦合 git 仓库状态的硬拦截（保持 CLI 只校验文件成对存在、兼容非 git 测试夹具与现有契约）。
- 不修改主检出中已存在的任何未跟踪 spec/plan 文件，也不干扰正在运行的看板卡片。

## 设计方案

### 1. 回滚 `24a4e09df`

使用 `git revert --no-commit 24a4e09df` 回退以下文件的全部改动：

- `yi-agent-rs/crates/yi-agent-kanban-runner/src/worktree.rs`
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/launch.rs`
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`
- `docs/project-management/superpowers-kanban.md`
- `docs/project-management/README.md`

### 2. 更新内置 `superpowers-kanban` skill

编辑 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`（宿主启动时自动同步到 `~/.yi-agent/skills/.system/superpowers-kanban/SKILL.md`）：

1. **`## 前提：正式入队要 spec 和 plan；没写就先预排队`**
   - 明确说明：正式入队（`add`）或预排队提升（`promote`）不仅要求两份文件存在，还要求它们**已经提交并合入 `main`**，因为看板通过 `git worktree add` 从 `HEAD` 建卡片 worktree，主检出中未跟踪或未合入的文档不会出现在卡片 worktree 内。
2. **`## 命令全景（唯一动作面）`**
   - `add` 的「何时用」更新为：`两份文件已存在且已合入 main`。
   - `promote` 的「何时用」更新为：`文件补齐并已合入 main 后`。
3. **`### 1. 确认两份文件`**（扩展为确认存在且已合入 `main`）
   - 给出校验命令：
     ```bash
     test -f <spec> && test -f <plan> \
       && git cat-file -e main:<spec> && git cat-file -e main:<plan> \
       && git diff --quiet main -- <spec> <plan> \
       && echo ok
     ```
   - 明确处理动作：若任一文件未跟踪、有未提交修改或仅停留在其他分支而未合入 `main`，**不要**先投递到看板；应先按仓库分支/worktree 规范将 spec 与 plan 提交并合入 `main`（纯文档提交可免跑代码测试），再执行 `add` / `promote`。
4. **`### 2a. 预排队（spec/plan 还没写）`**
   - `promote` 段落中明确「落盘并合入 `main` 后，再提升为正式排队卡」。

### 3. 集成测试与进度维护

- 在 `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs` 新增断言，验证释放出的 `superpowers-kanban/SKILL.md` 包含 `git cat-file -e main:` 校验指令。
- 在 `docs/project-management/superpowers-kanban.md` 登记本条完成项，并同步更新 `docs/project-management/README.md` 计数（`68 / 72` → `69 / 73`）。

## 验收标准

1. `yi-agent-kanban-runner` 中不再包含 `sync_card_docs_into_worktree`、`worktree_relative_doc_path` 及相关测试。
2. `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md` 明确要求 `add`/`promote` 前 spec 与 plan 必须已合入 `main`，并给出 `git cat-file -e main:<spec>` 校验命令。
3. `just test-crate yi-agent-kanban-runner`、`just test-crate yi-agent-skills` 与 `just ci` 全部通过。
