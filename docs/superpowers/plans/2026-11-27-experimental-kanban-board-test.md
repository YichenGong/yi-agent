# 看板状态流转冒烟测试 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用一张产物极小的卡片，完整重放一遍 superpowers 看板的状态流转（排队 → 启动 → 跑完 → 等验收），确认每一步都按预期写入。

**Architecture:** 只新增两个文件：一页说明文档和一个自检脚本。脚本读仓库的目录事实并打印分支、HEAD，用来证明「卡片 worktree 里的检出是干净可用的」。不新增任何依赖、不接入构建、不改现有代码，因此对 `just ci` 零影响。

**Tech Stack:** Bash（脚本）、Markdown（文档）。无编译步骤。

## Global Constraints

- 设计依据：`docs/superpowers/specs/2026-11-27-experimental-kanban-board-test-design.md`，冲突处以 spec 为准。
- **只允许新增文件**：`docs/experimental/kanban-smoke-probe.md` 与 `scripts/kanban-smoke-probe.sh`。不得修改任何既有文件。
- 脚本必须只用 POSIX 常见工具（`git`、`printf`、`test`），不依赖 `jq`、`node`、`cargo`。
- 脚本必须**只读**：不写文件、不改 git 状态、不联网。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`（本计划无 Rust 改动，跑一次确认无副作用即可）。
- 本计划全程不跑 `just ci`：改动不含代码、测试与构建配置。若已误改其它文件，立即停下并回报。

## File Structure

**新建**

| 文件 | 职责 |
|---|---|
| `docs/experimental/kanban-smoke-probe.md` | 一页说明：这张卡验证什么、产物是什么、怎么判读。 |
| `scripts/kanban-smoke-probe.sh` | 只读自检：断言关键目录存在，打印当前分支与 HEAD 短哈希。 |

**修改**

无。

---

### Task 1: 写说明文档

**Files:**
- Create: `docs/experimental/kanban-smoke-probe.md`

**Interfaces:**
- Consumes: 无
- Produces: 一个 markdown 文件，供 Task 3 的脚本断言存在

- [ ] **Step 1: 创建目录并写文件**

内容如下（可原样写入）：

```markdown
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
```

- [ ] **Step 2: 确认文件存在**

```bash
test -f docs/experimental/kanban-smoke-probe.md && echo ok
```

期望输出：`ok`

---

### Task 2: 写只读自检脚本

**Files:**
- Create: `scripts/kanban-smoke-probe.sh`

**Interfaces:**
- Consumes: Task 1 的文档路径（只断言存在，不读取内容）
- Produces: 退出码 0 表示通过，非 0 表示有断言失败并打印失败项

- [ ] **Step 1: 创建脚本**

内容如下：

```bash
#!/usr/bin/env bash
# 看板冒烟探针：只读自检，不修改任何文件。
# 退出码 0 表示全部断言通过。
set -u

fail=0

check_dir() {
  if [ -d "$1" ]; then
    printf 'ok   dir  %s\n' "$1"
  else
    printf 'FAIL dir  %s\n' "$1"
    fail=1
  fi
}

check_file() {
  if [ -f "$1" ]; then
    printf 'ok   file %s\n' "$1"
  else
    printf 'FAIL file %s\n' "$1"
    fail=1
  fi
}

check_dir "docs/superpowers/specs"
check_dir "docs/superpowers/plans"
check_file "docs/experimental/kanban-smoke-probe.md"
check_file "scripts/kanban-smoke-probe.sh"

printf 'branch %s\n' "$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
printf 'head   %s\n' "$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

if [ "$fail" -ne 0 ]; then
  printf 'probe: FAILED\n'
  exit 1
fi

printf 'probe: ok\n'
exit 0
```

- [ ] **Step 2: 赋予可执行权限并运行**

```bash
chmod +x scripts/kanban-smoke-probe.sh
bash scripts/kanban-smoke-probe.sh; echo "exit=$?"
```

期望输出：若干行 `ok ...`，两行 `branch` / `head`，一行 `probe: ok`，
最后一行 `exit=0`。

---

### Task 3: 验证与回报

**Files:**
- Modify: 无

**Interfaces:**
- Consumes: Task 1、Task 2 的产物
- Produces: 看板上该卡进入 `awaiting_merge`

- [ ] **Step 1: 确认工作树只新增了这两个文件**

```bash
git status --porcelain
```

期望：只有 `?? docs/experimental/kanban-smoke-probe.md` 与
`?? scripts/kanban-smoke-probe.sh` 两行。出现其它行说明改到了不该改的文件，
停下回报，不要提交。

- [ ] **Step 2: 提交**

```bash
git add docs/experimental/kanban-smoke-probe.md scripts/kanban-smoke-probe.sh
git commit -m "docs: 新增看板状态流转冒烟探针"
```

- [ ] **Step 3: 把卡标记为等验收**

```bash
superpowers-kanban state --self awaiting_merge --detail "冒烟探针产物已就绪，等待确认"
```

若 `--self` 报 `SUPERPOWERS_KANBAN_CARD` 缺失，说明当前不在卡片会话里，
此时**不要**猜卡片 id，直接把情况写进回报正文。

---

## Self-Review

- **Spec 覆盖**：spec 第 3 节的两个产物分别对应 Task 1 与 Task 2；第 4 节判据 2、3
  由 Task 2 的脚本覆盖；判据 4 由 Task 3 Step 3 覆盖。
- **占位符扫描**：无 TBD / TODO / 省略号代码，脚本为完整实现。
- **类型一致性**：脚本函数 `check_dir` / `check_file` 定义与调用一致；无跨任务接口。
