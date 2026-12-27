# 本地 CI 十倍速提效设计（门禁分层 + 底层编译与测试提速）

- 日期：2026-12-27
- 范围：本地开发验证流程、`yi-agent-rs/justfile`、`yi-agent-rs/Cargo.toml`、`yi-agent-rs/.config/nextest.toml`、配套脚本与运维文档
- 非目标：不改动业务逻辑代码、不合并 68 个集成测试文件结构、不改造 10s~31s 超时契约测试、不改 GitHub Actions / GitLab CI workflow 文件

---

## 1. 问题与实测基线

当前开发速度受限的核心原因不是 Rust 编译本身无解，而是本地门禁路径上存在四层乘法级浪费（2026-12-27 实测，18 核 / 128 GB RAM / rustc 1.98.1）：

1. **流程放大器**：`CLAUDE.md` 要求每次提交前和合并到 `main` 后各跑一次完整 `just ci`，历史实现计划中每个 Task 的 Step 5 都触发全局门禁，单张 N-task 看板卡实际执行 N+1 到 N+2 次全量 `just ci`。仓库虽已实现 `just test-affected`（`yi-agent-rs/scripts/test-tiers.sh`），但未接入默认提交流程。
2. **单次 `just ci` 内部重复编译 4~5 遍**：
   - `lint` 用 `--all-targets --all-features`，`test` 用 `--all-features --workspace`；
   - `build` 漏传 `--all-features`（因 `yi-agent-app-server/test-support` feature 差异触发下游重编）；
   - `bindings-check` 再次启动 `cargo nextest run -p yi-agent-app-server export_bindings`，而这 71 条测试在前置 `just test` 中已执行并写出生成文件；
   - `eval-baseline-check` 再次用默认 features 跑 `cargo test -p yi-agent --test eval_baseline -- --skip golden_set_eval`，而这 32 条非 `#[ignore]` 测试已在 `just test` 中执行；
   - `msrv-check`（1.89.0 独立工具链全量 check）和 `audit`（实测 ~67s，含 `git fetch advisory-db`）在每次本地业务改动时都无条件执行。
3. **测试与 Cargo profile 开销**：
   - `target/nextest/ci/junit.xml`（6800 条测试，壁钟 106.6s，总 CPU 时间 1677.5s）显示：`view_image` + `image_downscale` 图片测试在 `opt-level = 0` 下对 3000×2000 噪声图做 6 轮重编码，吃掉 171.7s CPU，单条高达 31.4s；
   - `[profile.dev]` 为保留 `lldb` 调试体验采用完整 `debug = 2` + `split-debuginfo = "packed"`，`test` 继承后把完整 DWARF 塞进全部测试二进制；
   - `.config/nextest.toml` 把 `yi-agent-supervisors::supervisor`（19.2s）和 `yi-agent::kanban_daemon_liveness`（28.5s）合并在同一个 `max-threads = 1` 的 `spawn-heavy` 组，形成 47.7s 强制串行下界，且包含一条已失效的 `side_conversation` override；
   - `just ci` 尾部 17 个只读 bash 自测/静态守卫脚本严格串行执行，合计 ~10~15s；`fmt-check` 全仓扫描耗时 20.8s。
4. **多 worktree 各自冷编**：并发看板 worktree（`.worktrees/kanban/*`）各自持有独立 `target/`（单个 31~50 GB），未配置本机 `sccache`，新 worktree 首次构建需全量冷编第三方依赖。

---

## 2. 设计方案

### 2.1 三档门禁分层

| 入口 | 适用时机 | 执行内容 | 目标耗时 |
|---|---|---|---|
| `just ci-fast`（新增） | 分支内每个 Task 提交前 | 增量 `rustfmt`（仅检查 diff 变更的 `.rs`）+ `lint-affected`（受影响 crate 走 `clippy -p`，无法映射时自动回退全仓 `lint`）+ `test-affected`（`rdeps()` 闭包）+ `secret-check` | **15~30s** |
| `just ci`（优化） | 合并到 `main` 前 / 合并到 `main` 后 / 远端 CI | `fmt-check` + `lint` + `test` + `build`（统一 `--all-features`）+ `bindings-diff-check` + `fast-checks`（17 项并行）+ `dep-gates`（条件触发 `msrv-check` 与 `audit`）+ 本地 `main` 自动回收 | **40~90s**（无依赖变更） |
| `just ci-full`（新增） | 发版前 / 显式全检 | 设置 `YI_FORCE_DEP_GATES=1` 后执行 `just ci`，无条件强制执行 `msrv-check` 与 `audit` | ~2.5~3m |

#### `just ci-fast` 细节（实现在 `yi-agent-rs/scripts/ci-fast.sh`）

- 基准 ref 默认与 `test-tiers.sh` 一致（`git merge-base main HEAD`，含未提交改动；可选透传 `[since]` 参数）。
- **增量 `rustfmt`**：从 diff 列表筛出存在且以 `.rs` 结尾的文件，调用 `rustfmt --edition 2024 --check <files...>`；若无 `.rs` 改动则跳过并打印提示。
- **增量 `clippy`**：复用 `test-tiers.sh map` 的分类结果：
  - 若仅有 `DOCS` 且无 `MAPPED`/`UNMAPPED` → 打印 `ok: docs-only change`，跳过 `lint` 和 `test`；
  - 若 `MAPPED` 非空且 `UNMAPPED` 为空 → 对受影响 crate 列表执行 `cargo clippy --all-targets --all-features -p <crate1> -p <crate2> ... -- -D warnings`；
  - 若存在 `UNMAPPED`（例如改了根 `Cargo.toml`、`justfile`、`scripts/`）→ 回退全仓 `cargo clippy --all-targets --all-features -- -D warnings`。
- **增量测试**：
  - 仅有 `DOCS` → 跳过；
  - `MAPPED` 非空且 `UNMAPPED` 为空 → 调用 `just test-affected`（`rdeps()` 反向依赖闭包）；
  - 存在 `UNMAPPED` 且包含 `yi-agent-rs/` 下非 docs 文件 → 回退 `just test`；若 `UNMAPPED` 全部在 `yi-agent-rs/` 之外（如 `desktop/`、`scripts/`）且 `MAPPED` 非空 → 仅跑 `MAPPED` 的 `test-affected` 并提示相应目录门禁（如 `just desktop-check`）；若 `MAPPED` 为空且全在 `yi-agent-rs/` 之外 → 跳过 Rust 测试并打印提示。
- **`secret-check`**：始终执行（实测 0.93s）。

### 2.2 消除 `just ci` 内部重复工作

1. **`build` 统一 `--all-features`**：
   - `yi-agent-rs/justfile` 的 `build` recipe 改为 `cargo build --workspace --all-features`，与 `lint`、`test` 保持同一套 feature 集合，消除下游重编。
2. **`bindings-check` 与 `bindings-diff-check` 解耦**：
   - 保留 `just bindings-check` 供独立调用（仍跑 `export_bindings` + `git diff --exit-code -- ../desktop/src/lib/generated`）；
   - 新增 `bindings-diff-check`（仅跑 `git diff --exit-code -- ../desktop/src/lib/generated`）；
   - `ci:` 中将 `bindings-check` 替换为 `bindings-diff-check`，因为前置 `just test` 已运行全部 71 条 `export_bindings` 测试并写完生成文件。
3. **移除 `ci:` 中冗余的 `eval-baseline-check`**：
   - `eval_baseline.rs` 的 32 条非 `#[ignore]` 单元测试已由 `just test`（`cargo nextest run --all-features --workspace`）完整执行；
   - 保留 `just eval-baseline-check` recipe 供单独调试，不再挂在 `ci:` 依赖链里。

### 2.3 `msrv-check` 与 `audit` 条件触发（`yi-agent-rs/scripts/dep-gates.sh`）

触发判定逻辑（纯 bash，带独立负向自测 `scripts/test_dep_gates.sh` 并以 `dep-gates-check` 挂入 `fast-checks`）：

1. 若 `CI`、`GITHUB_ACTIONS`、`GITLAB_CI`、`YI_FORCE_DEP_GATES` 任一环境变量非空且不为 `0` → **必须执行**（保证远端 PR/push 与 `just ci-full` 零退化）。
2. 否则计算变更文件列表（支持 `FAKE_DIFF` 环境变量注入供自测）：
   - 当前不在 `main` 且 `main` 存在：`git diff --name-only "$(git merge-base main HEAD)"` + 未跟踪文件（`git ls-files --others --exclude-standard`）；
   - 当前在 `main`：`git diff --name-only HEAD~1`（若 `HEAD~1` 存在，覆盖刚合并的提交 + 工作区改动）。
3. 检查变更路径是否匹配以下任意模式：
   - `Cargo.toml` 或 `*/Cargo.toml`
   - `Cargo.lock` 或 `*/Cargo.lock`
   - `yi-agent-rs/.cargo/audit.toml` 或 `.cargo/audit.toml`
   - `yi-agent-rs/scripts/check-msrv.sh` 或 `scripts/audit-deps.sh`
4. 匹配 → 顺序执行 `just msrv-check` 与 `just audit`；
   不匹配 → 打印明确提示 `skip: msrv-check & audit (no Cargo.toml/Cargo.lock/audit changes; run 'just ci-full' to force)` 并 `exit 0`。
5. 若无法读取 git diff（例如非 git 目录或 git 命令异常）→ **保守回退为必须执行**（绝不因环境异常静默跳过门禁）。

### 2.4 Cargo Profile 优化（`yi-agent-rs/Cargo.toml`）

1. **图像处理与压缩依赖开 `opt-level = 2`**：
   ```toml
   [profile.dev.package.image]
   opt-level = 2
   [profile.dev.package.png]
   opt-level = 2
   [profile.dev.package.flate2]
   opt-level = 2
   [profile.dev.package.miniz_oxide]
   opt-level = 2
   [profile.dev.package.zune-jpeg]
   opt-level = 2
   ```
   - 仅优化这 5 个低频变动第三方依赖，不拖慢业务 crate 增量编译；
   - 将 `view_image` / `image_downscale` 单条 13~31s 的编解码耗时压到 1~2s 内。

2. **`[profile.test]` 降为 `line-tables-only`（共享 `target/debug`）**：
   ```toml
   [profile.test]
   debug = "line-tables-only"
   ```
   - `[profile.dev]` 保持 `split-debuginfo = "packed"` 与完整 `debug = 2`，日常 `cargo build` + `lldb` 调试能力零降级；
   - `[profile.test]` 仅缩减测试二进制的调试信息为行号表（panic backtrace 仍带精确文件与行号），且继续复用 `target/debug/`，避免另起独立 target 目录导致磁盘翻倍或破坏 `target/debug/yi-agent` 相对路径回退逻辑。

### 2.5 拆分 `spawn-heavy` test-group（`yi-agent-rs/.config/nextest.toml`）

- 将原有共用的 `[test-groups.spawn-heavy]` 拆为两个独立 `max-threads = 1` 组：
  - `[test-groups.spawn-supervisor]`：覆盖 `binary_id(yi-agent-supervisors::supervisor)`（19.2s）
  - `[test-groups.spawn-kanban-liveness]`：覆盖 `binary_id(yi-agent::kanban_daemon_liveness)`（28.5s）
- 各自内部仍严格串行（保持防调度延迟稳定性不变），两组之间并行执行，关键路径从 47.7s 降至 28.5s。
- 删除已无匹配项的 `side_conversation::registry::tests::side_second_turn_is_accepted_after_the_first_completes` override。

### 2.6 17 项只读脚本并行化（`yi-agent-rs/scripts/run-fast-checks.sh`）

- 纳入并行组的 17 项只读检查（全为纯 bash 自测/静态守卫，无 `.cargo-lock` 竞争）：
  1. `secret-check`
  2. `npm-version-check`
  3. `homebrew-formula-check`
  4. `ios-version-check`
  5. `release-env-check`
  6. `tag-gate-check`
  7. `build-env-check`
  8. `release-targets-check-test`
  9. `model-setup-docs-check`
  10. `desktop-target-dir-check`
  11. `tauri-sidecar-dest-check`
  12. `rebuild-install-check`
  13. `nightly-workflow-check`
  14. `audit-deps-check`
  15. `reclaim-check`
  16. `affected-check`
  17. `dep-gates-check`
- 执行机制：
  - 在 `mktemp -d` 创建临时日志目录（`trap` 自动清理）；
  - 后台并发启动所有检查项（每项调用对应 `just <recipe>` 或直接执行其脚本），将 stdout/stderr 重定向到独立日志文件；
  - `wait` 收集每项真实退出码；
  - 全部通过时打印一行汇总（项数 + 总耗时）并 `exit 0`；
  - 任意一项失败时，打印所有失败项的名称、退出码和完整日志，最后 `exit 1`（一次暴露全部红灯，不中途吞错）。
- 保留每个独立 recipe 在 `justfile` 中的定义，供单跑调试。
- 配套自测 `yi-agent-rs/scripts/test_run_fast_checks.sh`（通过环境变量注入假任务列表，验证全绿 / 单项失败 / 多项失败三种分支），以 `fast-checks-check` 纳入验证。

### 2.7 本机可选 `sccache` 与文档更新

- **仓库零强依赖**：不在仓库内写死 `rustc-wrapper = "sccache"`，未安装 `sccache` 的机器与远端 CI 行为不变。
- **`docs/dev-ops.md`**：新增「跨 worktree 共享编译缓存（可选 sccache）」一节，记录：
  - 安装命令（`brew install sccache`）与 `~/.cargo/config.toml` 配置；
  - 推荐环境变量（`SCCACHE_CACHE_SIZE="30G"`）与统计命令（`sccache --show-stats`）；
  - 说明跨 worktree 场景下 `CARGO_INCREMENTAL=0` 与默认增量编译的取舍。
- **`CLAUDE.md`**：更新「Commit 与 CI 规范」与「测试与构建速查」表：
  - 分支内开发 / Task 提交：`cargo fmt --all` + `just ci-fast`；
  - 合并到 `main` 前（worktree 最终提交）与合并到 `main` 后：`just ci`；
  - 改动 `Cargo.toml` / `Cargo.lock` 时，`just ci` 自动执行 `msrv-check` 与 `audit`；强制全检用 `just ci-full`。

---

## 3. 错误处理与不变量

| 风险点 | 守卫机制 |
|---|---|
| `dep-gates.sh` 误跳过依赖变更 | 路径匹配覆盖任意层级 `Cargo.toml`/`Cargo.lock` + `.cargo/audit.toml` + 门禁脚本自身；git 异常时保守回退为必须执行；配套 `test_dep_gates.sh` 覆盖正负向用例 |
| 远端 CI 被误跳过 `msrv-check`/`audit` | `CI` / `GITHUB_ACTIONS` / `GITLAB_CI` 任一非空即无条件执行 |
| `run-fast-checks.sh` 并发吞掉失败退出码 | 记录每个后台进程 PID 并逐个 `wait "$pid"` 取真实退出码，不用 `wait` 无参形式；配套 `test_run_fast_checks.sh` 断言非零退出 |
| `ci-fast` 把 `UNMAPPED` 改动静默放过 | 复用 `test-tiers.sh map` 严格分类，遇到 `yi-agent-rs/` 内的 `UNMAPPED` 改动自动回退全仓 `lint` + `test` |
| `nightly-workflow-check` 静默失效 | 保留 `justfile` 中所有既有 recipe 名称不改名不删除，确保 `scripts/test_nightly_workflow.sh` 100% 通过 |

---

## 4. 验收标准

1. **功能与自测全绿**：
   - 新增自测全部通过：`test_dep_gates.sh`、`test_run_fast_checks.sh`、`test_ci_fast.sh`；
   - `just ci-full` 全绿，6800 条测试 0 失败；
   - `CI=1 just ci` 确认会真实触发 `msrv-check` 与 `audit`。
2. **量化性能达标（同机同提交前后对比）**：
   - `just ci-fast`（改单个业务 crate）：**<= 30s**；
   - `view_image` / `image_downscale` 最慢单条测试：从 **31.4s** 降至 **< 2s**；
   - `fast-checks`（17 项并行）：**<= 3s**；
   - `just ci`（无依赖改动）：从改造前基线提速 **3x+**。
