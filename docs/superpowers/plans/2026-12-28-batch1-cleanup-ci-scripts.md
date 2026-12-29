# 第一批 Overdesign 清理（CI 与脚本门禁：W1 / W8 / W9）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 清理 CI 与脚本层的 3 项低风险 Overdesign 冗余：W1（删除 `.gitlab-ci.yml` 永久卡死的无 tag `ci-mr` job）、W8（`run-fast-checks.sh` 移出 7 项元自测，保留 12 项核心门禁）、W9（删除 4 个废弃研究脚本、清理残留 `__pycache__` 及活文件死引用）。

**Architecture:** 仅改动 CI YAML、shell 脚本与少量活文档；`justfile` 中被移出默认清单的 7 个 recipe 保留供手动调用；不触碰归档的历史 spec/plan/research 文档。

**Tech Stack:** GitLab CI YAML, Bash (`yi-agent-rs/scripts/`), `just`.

---

### Task 1: W1 — 删除 `.gitlab-ci.yml` 中的 `ci-mr` job

**Files:**
- Modify: `.gitlab-ci.yml`

- [ ] **Step 1: 删除 `ci-mr` job 定义与关联注释**
  - 编辑 `.gitlab-ci.yml`，删除 `ci-mr:` job 定义（约第 72–85 行）及约第 107–109 行提及 `ci-mr` 的注释。
  - 确认保留所有带 tag 的 release/nightly job 未受影响。

- [ ] **Step 2: 校验 YAML 合法性与无残留**
  - Run: `git grep -n 'ci-mr' .gitlab-ci.yml || true`
  - Run: `python3 -c 'import yaml; yaml.safe_load(open(".gitlab-ci.yml")); print("YAML OK")'`
  - Expected: `ci-mr` 无命中；输出 `YAML OK`（若本机无 PyYAML，则用 `ruby -ryaml -e 'YAML.load_file(".gitlab-ci.yml"); puts "YAML OK"'`）。

- [ ] **Step 3: 提交 Task 1**
  - Run: `git add .gitlab-ci.yml && git commit -m "ci: remove untagged ci-mr job that always stalls"`

---

### Task 2: W8 — 收缩 `run-fast-checks.sh` 默认门禁清单（19 -> 12）

**Files:**
- Modify: `yi-agent-rs/scripts/run-fast-checks.sh`
- Modify: `docs/project-management/ci-cd.md`

- [ ] **Step 1: 从 `DEFAULT_CHECKS` 移出 7 项元自测**
  - 编辑 `yi-agent-rs/scripts/run-fast-checks.sh`，从 `DEFAULT_CHECKS` 删除以下 7 项：
    - `release-targets-check-test`
    - `rebuild-install-check`
    - `nightly-workflow-check`
    - `reclaim-check`
    - `dep-gates-check`
    - `ci-fast-check`
    - `fast-checks-check`
  - 确认保留其余 12 项门禁，不删除 `yi-agent-rs/justfile` 中任何 recipe。

- [ ] **Step 2: 同步更新 `docs/project-management/ci-cd.md` 计数**
  - 编辑 `docs/project-management/ci-cd.md`（约第 207 行），将 `19` 项 / `19/19 passed` 更新为 `12` 项 / `12/12 passed`，并注明 7 项元自测保留为手动 `just` recipe。

- [ ] **Step 3: 运行 `fast-checks` 与脚本自测验证**
  - Run: `cd yi-agent-rs && bash scripts/test_run_fast_checks.sh && just fast-checks`
  - Expected: 自测全绿，`just fast-checks` 输出 `12/12 passed` 并退出码 0。

- [ ] **Step 4: 提交 Task 2**
  - Run: `git add yi-agent-rs/scripts/run-fast-checks.sh docs/project-management/ci-cd.md && git commit -m "chore(ci): trim 7 meta self-checks from default fast-checks"`

---

### Task 3: W9 — 删除废弃研究脚本、清理残留缓存与活文件死引用

**Files:**
- Delete: `scripts/bench_resume.py`
- Delete: `scripts/latency_profile.py`
- Delete: `scripts/prefill_accuracy.py`
- Delete: `scripts/verify/mcp-cache-ttl.sh`
- Remove untracked: `scripts/plugins/__pycache__/`
- Modify: `desktop/scripts/perf/open.mjs`
- Modify: `docs/project-management/yi-agent-mcp.md`

- [ ] **Step 1: 删除 4 个已跟踪废弃脚本与残留缓存目录**
  - Run:
    ```bash
    git rm scripts/bench_resume.py scripts/latency_profile.py scripts/prefill_accuracy.py scripts/verify/mcp-cache-ttl.sh
    rm -rf scripts/plugins/__pycache__
    rmdir scripts/verify 2>/dev/null || true
    rmdir scripts/plugins 2>/dev/null || true
    ```

- [ ] **Step 2: 清理活文件死引用**
  - 编辑 `desktop/scripts/perf/open.mjs`（约第 4 行），删除或更新对 `scripts/bench_resume.py` 的注释引用。
  - 编辑 `docs/project-management/yi-agent-mcp.md`（约第 71 行），将 `scripts/verify/mcp-cache-ttl.sh` 死引用替换为现役 `just test-crate yi-agent-mcp` 判据。

- [ ] **Step 3: 检查活代码与项目管理文档无死脚本引用**
  - Run: `git grep -n -E 'bench_resume\.py|latency_profile\.py|prefill_accuracy\.py|mcp-cache-ttl\.sh' desktop/ scripts/ yi-agent-rs/ docs/project-management/ || true`
  - Expected: 无任何命中。

- [ ] **Step 4: 提交 Task 3**
  - Run: `git add -A && git commit -m "chore: remove retired research scripts and stale references"`

---

### Task 4: 最终门禁验证

- [ ] **Step 1: 运行完整 CI 门禁**
  - Run: `cd yi-agent-rs && just ci-fast && just ci`
  - Expected: 全部门禁通过，工作区干净。
