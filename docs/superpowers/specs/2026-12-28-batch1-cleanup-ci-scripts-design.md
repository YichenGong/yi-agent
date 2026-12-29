# 第一批 Overdesign 清理（CI 与脚本门禁：W1 / W8 / W9）设计规格

## 1. 背景与目标

基于全仓 Overdesign 调研，CI 配置与仓库脚本存在三类低风险冗余：

1. **W1（`.gitlab-ci.yml` 永久卡死的 `ci-mr` job）**：`ci-mr` 没有 runner `tags`，而本项目没有可用的云端 Docker runner，导致每个 MR 流水线必然 `stuck_or_timeout_failure`。
2. **W8（`run-fast-checks.sh` 元自测膨胀）**：每次 `just ci` 并发执行 19 项只读门禁，其中 7 项属于检查脚本/CI 工具自身的元自测（如 `fast-checks-check` 测 `run-fast-checks.sh`、`ci-fast-check` 测 `ci-fast`），在日常代码改动中噪音大且增加门禁耗时。
3. **W9（废弃研究脚本与残留缓存）**：仓库根目录 `scripts/` 残留 4 个一次性性能/准确性/TTL 验证脚本（0 CI/justfile 引用），以及未跟踪的 `scripts/plugins/__pycache__/` 残留目录。

本规格目标是在不丢失核心质量门禁的前提下，清理死 CI job、收缩默认 fast-checks 清单，并移除废弃脚本与活文档中的死引用。

## 2. 非目标（Explicit Non-Goals）

- **不删除** `yi-agent-rs/justfile` 中这 7 个 recipe 的定义（`release-targets-check-test`、`rebuild-install-check`、`nightly-workflow-check`、`reclaim-check`、`dep-gates-check`、`ci-fast-check`、`fast-checks-check`）——它们降级为**按需手动运行**，改脚本本身时仍可随时 `just <recipe>` 复核。
- **不修改** `.gitlab-ci.yml` 中带 tag 的本机/Mac/Win runner release 或 nightly job。
- **不批量改写** `docs/superpowers/specs/`、`docs/superpowers/plans/`、`docs/research/` 中已归档的历史设计/调研文档（仅清理活代码与活项目管理文档中的死引用）。

---

## 3. 详细设计

### 3.1 W1：`.gitlab-ci.yml` 删除 `ci-mr`

- 删除 `.gitlab-ci.yml` 中 `ci-mr:` job 定义（约第 72–85 行）及其上方/下方关联注释（约第 107–109 行提及 `ci-mr` 的注释）。
- 确认剩余 YAML 语法合法，其他 job（release / build / tag 流水线）不受影响。

---

### 3.2 W8：收缩 `yi-agent-rs/scripts/run-fast-checks.sh`

1. **`yi-agent-rs/scripts/run-fast-checks.sh`**：
   - 从 `DEFAULT_CHECKS` 移出以下 7 项元自测/低频工具自测：
     - `release-targets-check-test`
     - `rebuild-install-check`
     - `nightly-workflow-check`
     - `reclaim-check`
     - `dep-gates-check`
     - `ci-fast-check`
     - `fast-checks-check`
   - 保留其余 12 项面向生产代码与发布契约的高价值只读门禁。
   - 保持 `FAST_CHECKS_LIST` 环境变量覆盖机制与输出格式不变（`test_run_fast_checks.sh` 继续全绿）。
2. **`docs/project-management/ci-cd.md`**：
   - 更新约第 207 行处关于 `just fast-checks` 的计数描述（从 `19` 项 / `19/19 passed` 更新为 `12` 项 / `12/12 passed`，并注明 7 项元自测保留为手动 `just` recipe）。

---

### 3.3 W9：清理废弃研究脚本与残留缓存

1. 删除以下 4 个已跟踪脚本文件：
   - `scripts/bench_resume.py`
   - `scripts/latency_profile.py`
   - `scripts/prefill_accuracy.py`
   - `scripts/verify/mcp-cache-ttl.sh`（若 `scripts/verify/` 变空，一并移除空目录）
2. 清理本地未跟踪残留目录（若存在）：
   - `scripts/plugins/__pycache__/`（若 `scripts/plugins/` 变空，一并移除空目录）。
3. 清理活代码与活文档中的死引用：
   - `desktop/scripts/perf/open.mjs`（约第 4 行注释中对 `scripts/bench_resume.py` 的引用）：删除或更新该注释。
   - `docs/project-management/yi-agent-mcp.md`（约第 71 行对 `scripts/verify/mcp-cache-ttl.sh` 的引用）：删除该脚本路径引用或改为现役 `just test-crate yi-agent-mcp` 验证判据。

---

## 4. 验收标准

1. `.gitlab-ci.yml` 中不再包含 `ci-mr`，且 YAML 解析通过（如 `python3 -c 'import yaml; yaml.safe_load(open(".gitlab-ci.yml"))'` 或同等校验）。
2. 在 `yi-agent-rs/` 下执行：
   - `just fast-checks` 输出 `12/12 passed` 并退出码 0。
   - `bash scripts/test_run_fast_checks.sh` 全绿。
   - `just ci-fast` 全绿；合并前与合并后 `just ci` 全绿。
3. 4 个废弃脚本文件已从 git 跟踪中移除，`scripts/plugins/__pycache__` 已清除，`desktop/scripts/perf/open.mjs` 与 `docs/project-management/yi-agent-mcp.md` 无死脚本引用。
