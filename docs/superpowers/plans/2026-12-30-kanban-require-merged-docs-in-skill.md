# 看板入队前要求 spec/plan 先合入 main（回滚 runner 自动同步）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 回滚 `24a4e09df` 在 `yi-agent-kanban-runner` 中自动同步未跟踪 spec/plan 到卡片 worktree 的过度设计，改为在内置 `superpowers-kanban` skill 中明确要求入队（`add`/`promote`）前先将 spec 与 plan 合入 `main`，并补充技能集成测试。

**Architecture:** 分两步完成：先用 `git revert --no-commit 24a4e09df` 干净还原 runner 与旧 PM 记录；再更新 `yi-agent-skills` 内置的 `superpowers-kanban/SKILL.md` 文案并在 `yi-agent-skills` 集成测试中断言该前置约束。不改动 CLI 校验契约。

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-skills`), `cargo nextest`, `just ci`

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交；所有改动在卡片隔离 worktree 内完成并提交。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By`。
- 禁止修改、暂存或删除主检出中现有的未跟踪 spec/plan 文件。
- 完成后在 `yi-agent-rs/` 下跑通 `cargo fmt --all`、`just ci-fast` 与 `just ci`。
- 同步更新 `docs/project-management/superpowers-kanban.md` 与 `docs/project-management/README.md` 计数（仅用 `[x]`/`[ ]`/`[-]`，禁用 `[~]`）。

---

### Task 1: 回滚 `24a4e09df`（移除 runner 自动同步未跟踪文档逻辑）

**Files:**
- Revert changes in:
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/worktree.rs`
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/launch.rs`
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`
  - `docs/project-management/superpowers-kanban.md`
  - `docs/project-management/README.md`

**Interfaces:**
- Consumes: git history commit `24a4e09df`
- Produces: clean `yi-agent-kanban-runner` without `sync_card_docs_into_worktree` / `worktree_relative_doc_path`

- [ ] **Step 1: Revert commit `24a4e09df` without auto-committing**

Run:
```bash
git revert --no-commit 24a4e09df
```
Expected: exit 0，上述 7 个文件干净回退，无冲突。

- [ ] **Step 2: 确认过度设计符号已彻底移除**

Run:
```bash
grep -rn "sync_card_docs_into_worktree\|worktree_relative_doc_path" yi-agent-rs/crates/yi-agent-kanban-runner/src/ || echo "clean"
```
Expected: 输出 `clean`（无匹配）。

- [ ] **Step 3: 运行 `yi-agent-kanban-runner` 单 crate 测试验证回滚后全绿**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner
```
Expected: 全部测试通过（exit 0，约 419 passed）。

- [ ] **Step 4: 提交回滚**

Run:
```bash
git commit -m "revert(kanban): remove automatic untracked doc sync from runner"
```
Expected: exit 0，干净提交。

---

### Task 2: 在 `superpowers-kanban` skill 中明确要求入队前先合入 `main` 并补测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md:32-40,95-105,160-175,210-224`
- Test: `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs`
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `yi_agent_skills::install_system_skills(&Path) -> Result<()>`（已在 `tests/integration.rs` 第 7 行导入）
- Produces: 更新后的内置 `superpowers-kanban/SKILL.md` 及对应集成测试断言

- [ ] **Step 1: 先在 `yi-agent-skills/tests/integration.rs` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs` 末尾新增测试函数（复用文件顶部已导入的 `fs`、`TempDir` 与 `install_system_skills`）：

```rust
#[test]
fn superpowers_kanban_skill_requires_merged_spec_and_plan_before_enqueue() {
    let tmp = TempDir::new().unwrap();
    let system_root = tmp.path().join(".system");
    install_system_skills(&system_root).unwrap();
    let content = fs::read_to_string(system_root.join("superpowers-kanban/SKILL.md")).unwrap();
    assert!(
        content.contains("git cat-file -e main:"),
        "superpowers-kanban SKILL.md should document verifying spec/plan are merged into main"
    );
    assert!(
        content.contains("合入 `main`"),
        "superpowers-kanban SKILL.md should require merging spec/plan into main before enqueue"
    );
}
```

- [ ] **Step 2: 运行新增测试确认其先失败（Red）**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-skills -E 'test(superpowers_kanban_skill_requires_merged_spec_and_plan_before_enqueue)'
```
Expected: FAIL，提示 `SKILL.md` 尚未包含 `git cat-file -e main:`。

- [ ] **Step 3: 更新 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`**

按以下 4 处精准更新：

1. `## 前提：正式入队要 spec 和 plan；没写就先预排队`（约第 32–39 行）：
   将「正式入队（`add`）要求两份文件**都已经存在**。」改为：
   > 正式入队（`add`）或预排队提升（`promote`）要求两份文件**都已经存在，且已提交并合入 `main`**。看板启动卡片时会执行 `git worktree add` 从 `HEAD` 建独立 worktree，主检出中未跟踪或未合入 `main` 的 spec/plan 不会出现在卡片 worktree 里，会导致会话报错无法读取。

2. `## 命令全景（唯一动作面）` 表格（约第 99、101 行）：
   - `add` 行「何时用」改为：`两份文件已存在且已合入 main`
   - `promote` 行「何时用」改为：`文件补齐并已合入 main 后`

3. `### 1. 确认两份文件`（约第 160–170 行）：
   标题改为 `### 1. 确认两份文件已存在且已合入 main`，内容更新为：
   ```markdown
   `<spec>` 和 `<plan>` 是**文件路径**，不是内容。动手前先确认两者都真实存在、**已提交并合入 `main`**，且主检出中没有对它们的未提交改动：

   ```bash
   test -f <spec> && test -f <plan> \
     && git cat-file -e main:<spec> && git cat-file -e main:<plan> \
     && git diff --quiet main -- <spec> <plan> \
     && echo ok
   ```

   - 缺失任一份就停下来问用户，不要猜路径、不要新建占位文件。
   - 两份必须是不同文件（同一份 spec+plan 不成对）。
   - 若文件仅以未跟踪状态停留在主检出、或仅提交在其他分支尚未合入 `main`，**不要**先投入看板；先按仓库的分支/worktree 规范将 spec 与 plan 提交并合入 `main`（或提示用户先合入），再执行 `add` / `promote`。
   ```

4. `### 2a. 预排队（spec/plan 还没写）`（约第 212 行）：
   将「之后设计写完、`<spec>` 与 `<plan>` 落盘，再提升为正式排队卡：」改为：
   > 之后设计写完、`<spec>` 与 `<plan>` 落盘并**合入 `main`**，再提升为正式排队卡：

- [ ] **Step 4: 重新运行 `yi-agent-skills` 测试确认通过（Green）**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-skills
```
Expected: 全部测试通过（含新增测试，exit 0）。

- [ ] **Step 5: 更新项目进度文档**

1. 在 `docs/project-management/superpowers-kanban.md` 末尾新增已完成项：
   ```markdown
   - [x] **入队前要求 spec/plan 先合入 `main`（回滚 runner 自动同步）** — 回滚 `24a4e09df` 在 `yi-agent-kanban-runner` 中拷贝未跟踪文档的过度设计；在 `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md` 的前提、命令表、§1 与 §2a 明确要求 `add`/`promote` 前 `<spec>` 与 `<plan>` 必须已提交并合入 `main`，并给出 `git cat-file -e main:<spec>` 校验命令。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-skills -E 'test(superpowers_kanban_skill_requires_merged_spec_and_plan_before_enqueue)'` 及 `just test-crate yi-agent-kanban-runner`
   ```
2. 在 `docs/project-management/README.md` 将 `superpowers-kanban` 行计数从 `68 / 72` 更新为 `69 / 73`，并在该行详情链接末尾补挂本 spec 与 plan 链接。

- [ ] **Step 6: 提交 skill 与进度文档改动**

Run:
```bash
git add yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md \
        yi-agent-rs/crates/yi-agent-skills/tests/integration.rs \
        docs/project-management/superpowers-kanban.md \
        docs/project-management/README.md
git commit -m "docs(skills): require spec/plan merged into main before kanban enqueue"
```
Expected: exit 0。

---

### Task 3: 全量格式与 CI 验证

**Files:**
- Verify only (no new functional edits expected)

**Interfaces:**
- Consumes: Task 1 & Task 2 commits
- Produces: passing `just ci` evidence

- [ ] **Step 1: 格式化并运行快速门禁**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: exit 0，无格式差异、无 clippy 警告、受影响测试全绿。

- [ ] **Step 2: 运行完整 `just ci`**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: 输出 `CI passed`，exit 0。
