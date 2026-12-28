# 第二批清理 D：工程脚本与构建收敛（实现 Plan）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 统一 3 处重复的 git diff 路径收集脚本、对齐 GitHub/GitLab 双平台发布版本门禁、将 970 行 8 段内嵌 Python 的 `reclaim-target.sh` 收口为单一 `reclaim_target.py` + 薄 bash 入口，并为 `nightly.yml` 的裸 `cargo audit` 补全意图注释。

**Architecture:**
- 新增 `yi-agent-rs/scripts/lib-git-diff.sh` 供 `ci-fast.sh`、`dep-gates.sh`、`test-tiers.sh` 共用；
- 新增 `yi-agent-rs/scripts/check-tag-matches-cargo.sh` 供 `.github/workflows/release.yml` 与 `desktop/scripts/release-dmg.sh` 共用，并在 `release-dmg.sh` 补齐 `check-release-version.sh` 门禁；
- 将 `yi-agent-rs/scripts/reclaim-target.sh` 中的 8 段内嵌 Python 合并为标准库单文件 `yi-agent-rs/scripts/reclaim_target.py`，`reclaim-target.sh` 保留为薄入口以 100% 兼容 `just reclaim`、`auto-reclaim-main.sh` 与 628 行 `test_reclaim_target.sh`。

**Tech Stack:** Bash, Python 3 (stdlib only), GitHub Actions YAML, GitLab CI YAML.

**Spec:** `docs/superpowers/specs/2026-12-28-batch2-scripts-ci-convergence-design.md`

---

## Task 1: 抽取共享 `lib-git-diff.sh` 并统一三处 git diff 路径收集

**Files:**
- Create: `yi-agent-rs/scripts/lib-git-diff.sh`
- Modify: `yi-agent-rs/scripts/ci-fast.sh`
- Modify: `yi-agent-rs/scripts/dep-gates.sh`
- Modify: `yi-agent-rs/scripts/test-tiers.sh`
- Modify: `yi-agent-rs/scripts/test_test_tiers.sh`

- [ ] **Step 1: 编写 `yi-agent-rs/scripts/lib-git-diff.sh`**

实现 `yi_collect_changed_paths [--ref REF] [--include-untracked] [--main-fallback-head1]`：
- 若 `${FAKE_DIFF+x}` 为 `"x"`，原样 `printf '%s\n' "$FAKE_DIFF"` 并 `return 0`；
- 校验 `git rev-parse --is-inside-work-tree`，取 `toplevel="$(git rev-parse --show-toplevel)"`；
- 按 `--ref` > (`--main-fallback-head1` 且当前在 `main` 分支则 `HEAD~1`) > `merge-base main HEAD` > 无 ref 的顺序执行 `git -C "$toplevel" diff --name-only`；
- 开启 `--include-untracked` 时追加 `git -C "$toplevel" ls-files --others --exclude-standard`；
- 去除空行并 `sort -u` 输出。

- [ ] **Step 2: 接入 `ci-fast.sh`、`dep-gates.sh`、`test-tiers.sh`**

1. `ci-fast.sh`：`source "$SCRIPT_DIR/lib-git-diff.sh"`，删除本地 `collect_paths()`，改调 `yi_collect_changed_paths --ref "$SINCE" --include-untracked`。
2. `dep-gates.sh`：`SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"` 并 `source "$SCRIPT_DIR/lib-git-diff.sh"`，删除本地 `collect_changed_paths()`，改调 `yi_collect_changed_paths --include-untracked --main-fallback-head1`。
3. `test-tiers.sh`：`SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"` 并 `source "$SCRIPT_DIR/lib-git-diff.sh"`，`diff_paths()` 委托 `yi_collect_changed_paths --ref "${1:-}" --include-untracked`。

- [ ] **Step 3: 补充 untracked 测试并运行三套脚本自测**

在 `yi-agent-rs/scripts/test_test_tiers.sh` 补充一条在临时 git 仓库中新建未追踪文件（`untracked`）后 `test-tiers.sh affected` 能正确识别对应 crate 的回归用例，并运行：

```bash
bash yi-agent-rs/scripts/test_ci_fast.sh && \
bash yi-agent-rs/scripts/test_dep_gates.sh && \
bash yi-agent-rs/scripts/test_test_tiers.sh
```

Expected: 三套脚本自测全部 PASS。

---

## Task 2: 双平台发布检查对齐与 `nightly.yml` 注释留证

**Files:**
- Create: `yi-agent-rs/scripts/check-tag-matches-cargo.sh`
- Create: `yi-agent-rs/scripts/test_check_tag_matches_cargo.sh`
- Modify: `.github/workflows/release.yml`
- Modify: `desktop/scripts/release-dmg.sh`
- Modify: `.github/workflows/nightly.yml`
- Modify (如接入快速自测集): `yi-agent-rs/scripts/run-fast-checks.sh`

- [ ] **Step 1: 编写 `check-tag-matches-cargo.sh` 及自测 `test_check_tag_matches_cargo.sh`**

1. 创建 `yi-agent-rs/scripts/check-tag-matches-cargo.sh`（`chmod +x`）：
   - 校验参数 `<tag> [cargo-toml-path]`；
   - 校验 `<tag>` 符合 `^v[0-9]+\.[0-9]+\.[0-9]+$`；
   - 从 `Cargo.toml` 读取首个 `^version` 值（去除 `\r` 以兼容 Windows Git Bash）；
   - 校验 `v$CARGO_VERSION == $TAG`，失败打印明确诊断到 stderr 并 `exit 1`，成功在 stdout 输出 `$CARGO_VERSION`。
2. 创建 `yi-agent-rs/scripts/test_check_tag_matches_cargo.sh`（`chmod +x`）覆盖：匹配通过、版本不一致失败、非法 tag 格式失败、缺失文件失败。
3. 在 `yi-agent-rs/scripts/run-fast-checks.sh` 中登记 `test_check_tag_matches_cargo.sh`（若该脚本维护脚本测试清单）。

- [ ] **Step 2: 替换 `.github/workflows/release.yml` 与 `desktop/scripts/release-dmg.sh` 重复校验，并补齐 GitLab 二进制版本门禁**

1. `.github/workflows/release.yml`：
   - macOS job（约 `:158-165`）与 Windows job（约 `:490-496`）改为调用 `CARGO_VERSION="$(bash yi-agent-rs/scripts/check-tag-matches-cargo.sh "$TAG_VERSION")"`。
2. `desktop/scripts/release-dmg.sh`：
   - 原 `:45-57` 的 tag 格式与 `Cargo.toml` 比对改为 `VERSION="$(bash "$ROOT/yi-agent-rs/scripts/check-tag-matches-cargo.sh" "$TAG" "$ROOT/yi-agent-rs/Cargo.toml")"`;
   - 在 `APP_BUNDLE` 存在校验之后、签名与打 dmg 之前（约 `:108`），新增：
     ```bash
     log "校验 sidecar 自报版本"
     REPORTED_VERSION="$("$APP_BUNDLE/Contents/MacOS/yi-agent" --version | awk '{print $2}')"
     bash "$ROOT/yi-agent-rs/scripts/check-release-version.sh" "$VERSION" "$REPORTED_VERSION"
     ```

- [ ] **Step 3: 为 `.github/workflows/nightly.yml` 补全裸 `cargo audit` 意图注释**

在 `.github/workflows/nightly.yml:29-31` 的 `Audit` step 上方补充 2 行注释，说明此处刻意直接运行 `cargo audit` 而非 `scripts/audit-deps.sh`，以云端严格失败兜底本地 CI 的网络降级策略。

- [ ] **Step 4: 运行发布与夜间工作流自测**

```bash
bash yi-agent-rs/scripts/test_check_tag_matches_cargo.sh && \
bash yi-agent-rs/scripts/test_release_version_gate.sh && \
bash yi-agent-rs/scripts/test_release_workflow_env.sh && \
bash scripts/test_nightly_workflow.sh
```

Expected: 全部 PASS。

---

## Task 3: 将 `reclaim-target.sh` 收口为 `reclaim_target.py` + 薄 bash 入口

**Files:**
- Create: `yi-agent-rs/scripts/reclaim_target.py`
- Modify: `yi-agent-rs/scripts/reclaim-target.sh`

- [ ] **Step 1: 通读原 `yi-agent-rs/scripts/reclaim-target.sh` 与 `test_reclaim_target.sh` 确认完整契约**

逐项核对 CLI 选项、help 输出、并发锁（`.cargo-lock`）探测、D1–D6 全部 6 项清理规则、`--min-age`、`--max-age-days`、`--prune-units`、`--auto`、`--include-worktrees`、`--target`、`--force`、stdout 报告字段与退出码。

- [ ] **Step 2: 编写标准库单文件 `yi-agent-rs/scripts/reclaim_target.py`**

将原 8 段内嵌 Python 合并为结构清晰、带函数划分的单文件模块（仅依赖 Python 3 标准库），单进程完成全部扫描与清理，不产生子进程启动开销。

- [ ] **Step 3: 将 `yi-agent-rs/scripts/reclaim-target.sh` 精简为薄包装脚本（<= 40 行）**

保留可执行权限与帮助头注释，`exec python3 "$SCRIPT_DIR/reclaim_target.py" "$@"`（若无 `python3` 输出明确错误并 `exit 1`）。

- [ ] **Step 4: 运行 628 行完整黑盒自测与 `auto-reclaim-main.sh` 冒烟验证**

```bash
bash yi-agent-rs/scripts/test_reclaim_target.sh
bash yi-agent-rs/scripts/reclaim-target.sh --help
```

Expected: `test_reclaim_target.sh` 全部用例零修改 PASS，`--help` 输出清晰且退出码 0。

---

## Task 4: 全量门禁验收

- [ ] **Step 1: 运行完整快速检查与 `just ci`**

```bash
cd yi-agent-rs && just ci
```

Expected: `just ci` 全绿（含 `reclaim-check`、`test-tiers`、`ci-fast-check`、`dep-gates-check`、`fast-checks`、`audit-deps-check`）。

- [ ] **Step 2: 检查脚本权限与行数收敛**

确认所有新增 `.sh` 脚本具备 `+x` 权限，`reclaim-target.sh` 行数 <= 40 行，无遗留临时文件。
