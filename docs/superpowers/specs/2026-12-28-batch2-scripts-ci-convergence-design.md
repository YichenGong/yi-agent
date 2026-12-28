# 第二批清理 D：工程脚本与构建收敛（设计 Spec）

- 日期：2026-12-28
- 范围：
  1. 3 处重复 git diff 路径收集逻辑统一（`ci-fast.sh`、`dep-gates.sh`、`test-tiers.sh`）；
  2. 双平台发布检查对齐（`.github/workflows/release.yml` 与 `desktop/scripts/release-dmg.sh`）；
  3. `reclaim-target.sh`（970 行 bash + 8 段内嵌 Python）收口为单一 `reclaim_target.py` + 薄 bash 入口；
  4. `.github/workflows/nightly.yml` 安全审计差异注释留证（刻意保留裸 `cargo audit`，不降级）。
- 前置关系：属于 overdesign 体检「第二批」4 个子课题中的最后一项（D），与 A/B/C 相互独立，无文件冲突。

---

## 1. 背景与实证纠偏

### 1.1 安全审计 `nightly.yml` vs `scripts/audit-deps.sh`（刻意不同，不合并）
- 实证：`scripts/audit-deps.sh:29-33, 124, 140` 明确说明：`just ci` 经 `audit-deps.sh` 在 advisory-db 拉取网络失败时降级通过，以免网络抖动阻塞本地/PR 开发；而 `.github/workflows/nightly.yml:31` **刻意裸跑 `cargo audit`**，在稳定的云端 runner 上连网络失败也真红，作为兜底防线。
- 决策：保留 `nightly.yml` 裸跑 `cargo audit`，仅在其上方补 2 行注释说明该刻意分工，防止后续误改。

### 1.2 三处重复 git diff 路径收集已出现行为漂移
- `yi-agent-rs/scripts/ci-fast.sh:14-31`：`collect_paths()` 用 `git -C "$REPO_ROOT"`，支持 `FAKE_DIFF`，取 `merge-base main HEAD` + `untracked`。
- `yi-agent-rs/scripts/dep-gates.sh:27-60`：`collect_changed_paths()` 用 `git -C "$toplevel"`，支持 `FAKE_DIFF`，在 `main` 分支退回 `HEAD~1`，非 `main` 取 `merge-base main HEAD`，含 `untracked`。
- `yi-agent-rs/scripts/test-tiers.sh:157-173`：`diff_paths()` 支持 `FAKE_DIFF`，但**未用 `git -C "$toplevel"`** 且**漏掉了 `untracked` 文件**——开发者新建一个 crate 源文件但尚未 `git add` 时，`just test-affected` 会漏检。

### 1.3 双平台发布检查重复与缺口
- **三处手写 tag vs Cargo.toml 校验**：`.github/workflows/release.yml:158-165`（macOS job）、`:490-496`（Windows job）和 `desktop/scripts/release-dmg.sh:45-57` 各自手写 `grep '^version' yi-agent-rs/Cargo.toml | head -1 | awk -F'"' '{print $2}'` 与 tag 格式校验。
- **GitLab 侧缺少产物自报版本门禁**：GitHub 侧在 `release.yml:286, 639` 构建完二进制后会调用 `yi-agent-rs/scripts/check-release-version.sh` 校验二进制 `--version` 不含 `-dev` / `+nogit` 且精确等于发布版本；GitLab 侧 `desktop/scripts/release-dmg.sh` 编完 `$APP_BUNDLE/Contents/MacOS/yi-agent` 后未跑该门禁，直接签名打包 dmg。

### 1.4 `reclaim-target.sh` 多段内嵌 Python 胶水过重
- `yi-agent-rs/scripts/reclaim-target.sh` 共 970 行，核心 6 项清理判据（D1–D6）全部通过 8 段独立的 `python3 - ... <<'PY'` 子进程实现（分别位于 `:159, 191, 228, 297, 487, 548, 644, 750`），bash 侧负责参数解析、并发锁检测与文本拼接，跨语言传参脆弱、每次回收反复拉起多个 Python 解释器。
- 仓库已有 628 行完整黑盒自测 `yi-agent-rs/scripts/test_reclaim_target.sh`（挂在 `just ci` 的 `reclaim-check` 中），可直接作为零行为回归的验收基线。

---

## 2. 详细设计

### 2.1 共享 git diff 路径收集库：`yi-agent-rs/scripts/lib-git-diff.sh`

新增可被 `source` 的纯 bash 库 `yi-agent-rs/scripts/lib-git-diff.sh`，提供单一函数：

```bash
# 用法：
#   yi_collect_changed_paths [--ref REF] [--include-untracked] [--main-fallback-head1]
# 约定：
#   1. 若环境变量 FAKE_DIFF 已声明（含空串），直接原样输出 $FAKE_DIFF 并返回 0（保持所有既有自测注入方式不变）。
#   2. 必须在 git worktree 内运行；通过 `git rev-parse --show-toplevel` 定位仓库根，后续 git 命令一律 `git -C "$toplevel"`。
#   3. 基准 ref 解析顺序：
#      - 显式传入 `--ref <r>`（非空）→ 直接使用 `<r>`（不做 merge-base）。
#      - 否则：若传入 `--main-fallback-head1` 且当前分支为 `main` → 若 `HEAD~1` 存在则用 `HEAD~1`。
#      - 否则：若 `main` 分支存在 → 用 `git -C "$toplevel" merge-base main HEAD`。
#      - 仍为空 → 无 ref 执行 `git -C "$toplevel" diff --name-only`。
#   4. 若传入 `--include-untracked`，追加 `git -C "$toplevel" ls-files --others --exclude-standard`。
#   5. 过滤空行并 `sort -u` 输出。
yi_collect_changed_paths() { ... }
```

三处调用方接入方式：
1. `yi-agent-rs/scripts/ci-fast.sh`：`source "$SCRIPT_DIR/lib-git-diff.sh"`，调用 `yi_collect_changed_paths --ref "$SINCE" --include-untracked`。
2. `yi-agent-rs/scripts/dep-gates.sh`：`source "$SCRIPT_DIR/lib-git-diff.sh"`，调用 `yi_collect_changed_paths --include-untracked --main-fallback-head1`。
3. `yi-agent-rs/scripts/test-tiers.sh`：`source "$SCRIPT_DIR/lib-git-diff.sh"`，`diff_paths()` 调用 `yi_collect_changed_paths --ref "$ref" --include-untracked`（顺手修复子目录 cwd 与未追踪新文件漏检问题）。

### 2.2 双平台发布检查对齐

#### A. 新增 `yi-agent-rs/scripts/check-tag-matches-cargo.sh`
- 用法：`bash yi-agent-rs/scripts/check-tag-matches-cargo.sh <tag> [cargo-toml-path]`（`cargo-toml-path` 默认 `<repo>/yi-agent-rs/Cargo.toml`）。
- 行为：
  1. 校验 `<tag>` 匹配 `^v[0-9]+\.[0-9]+\.[0-9]+$`；
  2. 从 `Cargo.toml` 读取首个 `^version = "..."`（兼容带空格）；
  3. 校验 `v$CARGO_VERSION == $TAG`，不匹配时向 stderr 输出明确错误信息并 `exit 1`；
  4. 校验通过时在 stdout 输出纯版本号（如 `0.1.27`），方便调用方直接捕获 `VERSION="$(bash ...)"`。
- 接入点：
  1. `.github/workflows/release.yml` macOS job（约 `:158-165`）与 Windows job（约 `:490-496`）；
  2. `desktop/scripts/release-dmg.sh`（约 `:45-57`）。
- 自测：新增 `yi-agent-rs/scripts/test_check_tag_matches_cargo.sh`（合法 tag 匹配、版本不匹配、非法 tag 格式、自定义 Cargo.toml 路径），并在 `yi-agent-rs/scripts/run-fast-checks.sh` 或 `justfile` 对应位置接入。

#### B. `desktop/scripts/release-dmg.sh` 补齐二进制自报版本门禁
- 在 `desktop/scripts/release-dmg.sh` 签名 `.app` 之前（`APP_BUNDLE` 存在性校验之后，约 `:108`），新增校验步骤：
  ```bash
  REPORTED_VERSION="$("$APP_BUNDLE/Contents/MacOS/yi-agent" --version | awk '{print $2}')"
  bash "$ROOT/yi-agent-rs/scripts/check-release-version.sh" "$VERSION" "$REPORTED_VERSION"
  ```
- 与 `.github/workflows/release.yml:286` 使用同一门禁脚本，防止 GitLab 侧误发 `-dev` 或 `+nogit` sidecar。

### 2.3 `reclaim-target.sh` 瘦身为 `reclaim_target.py` + 薄 bash 入口

- 新增 `yi-agent-rs/scripts/reclaim_target.py`（仅使用 Python 标准库：`argparse`/`os`/`pathlib`/`re`/`shutil`/`subprocess`/`sys`/`time`/`fcntl` 等，零第三方依赖）：
  - 完整承接原 `reclaim-target.sh` 的全部 CLI 参数（`--apply`、`--include-worktrees`、`--target DIR`、`--skip-incremental`、`--skip-deps`、`--skip-rcgu-o`、`--max-age-days N`、`--auto`、`--prune-units N`、`--min-age N`、`--force`、`-h/--help`）、并发编译锁守卫（`.cargo-lock` 非阻塞探测）、全部 6 项清理判据（D1–D6）、人类可读字节汇总输出与退出码（`0` 正常，`1` 参数错误或并发锁阻断）。
  - 单次进程内完成所有扫描与清理，不再分 8 次拉起 `python3` 子进程。
- `yi-agent-rs/scripts/reclaim-target.sh` 精简为 ~20–30 行薄包装脚本：
  - 保留原有文件路径与可执行权限（`just reclaim`、`auto-reclaim-main.sh`、`test_reclaim_target.sh`、`docs/dev-ops.md` 均无需改调用路径）；
  - 检查 `python3` 可用性后直接 `exec python3 "$SCRIPT_DIR/reclaim_target.py" "$@"`。
- `yi-agent-rs/scripts/test_reclaim_target.sh`（628 行）**保持零删减**，作为端到端行为等价验收门禁全部跑绿。

### 2.4 `.github/workflows/nightly.yml` 注释留证
- 在 `.github/workflows/nightly.yml:29-31` 的 `Audit` step 上方补注释：说明此处刻意裸跑 `cargo audit` 而非 `scripts/audit-deps.sh`，确保云端夜间任务对网络失败同样报红，兜底本地 CI 的网络降级策略。

---

## 3. 风险与兼容性

| 风险点 | 缓解措施 |
|---|---|
| `reclaim_target.py` 与原 bash 实现在输出格式、退出码或边界条件（并发锁、`--min-age`、`--max-age-days`、D1–D6）上有细微偏差 | 直接用现有的 628 行 `test_reclaim_target.sh` 作为强约束验收；保持所有 CLI flag、stdout 关键词与退出码一致 |
| `test-tiers.sh` 加上 `--include-untracked` 后，已有测试 `test_test_tiers.sh` 是否受影响 | `test_test_tiers.sh` 使用 `FAKE_DIFF` 注入，`yi_collect_changed_paths` 原样透传 `FAKE_DIFF`，不影响既有测试，并新增 untracked 场景回归测试 |
| `release.yml` 的 Windows job 在 Git Bash 环境下执行 `check-tag-matches-cargo.sh` | 脚本使用纯 POSIX/bash + `awk`/`grep`，不依赖 macOS/Linux 专属工具；注意处理 `\r` 行尾（Windows checkout 可能带 CRLF） |
| `test_nightly_workflow.sh` 对 `nightly.yml` 有静态校验 | 修改完 `nightly.yml` 后立即运行 `bash scripts/test_nightly_workflow.sh` 验证 |

---

## 4. 验收标准

1. `yi-agent-rs/scripts/lib-git-diff.sh` 成为 `ci-fast.sh`、`dep-gates.sh`、`test-tiers.sh` 唯一的 git diff 路径收集真源，三份脚本自身测试全绿。
2. `yi-agent-rs/scripts/check-tag-matches-cargo.sh` 统一 `.github/workflows/release.yml`（2 处）与 `desktop/scripts/release-dmg.sh`（1 处）的版本校验；`release-dmg.sh` 在打包前调用 `check-release-version.sh`。
3. `yi-agent-rs/scripts/reclaim-target.sh` 瘦身为薄入口（<= 40 行），核心逻辑统一在 `yi-agent-rs/scripts/reclaim_target.py` 单进程运行，628 行 `test_reclaim_target.sh` 全绿。
4. `.github/workflows/nightly.yml` 保留裸 `cargo audit` 并补齐说明注释，`scripts/test_nightly_workflow.sh` 全绿。
5. 以下命令全部通过：
   - `bash yi-agent-rs/scripts/test_reclaim_target.sh`
   - `bash yi-agent-rs/scripts/test_ci_fast.sh`
   - `bash yi-agent-rs/scripts/test_dep_gates.sh`
   - `bash yi-agent-rs/scripts/test_test_tiers.sh`
   - `bash yi-agent-rs/scripts/test_check_tag_matches_cargo.sh`
   - `bash yi-agent-rs/scripts/test_release_workflow_env.sh`
   - `bash scripts/test_nightly_workflow.sh`
   - `cd yi-agent-rs && just ci`
