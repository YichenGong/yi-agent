# 测试门禁收拢与桌面原生层接入设计（CI Testing Rationalization & Desktop Rust Gate）

日期：2026-11-29

## 背景与问题

当前测试体系存在明显的不对称：后端主工作区与构建脚本侧有**重复执行**和**半建成门禁**，而桌面原生壳层（Tauri Rust）处于**CI 零覆盖**状态。

1. **桌面原生壳层 CI 零覆盖（Underdesign）**
   - `desktop/src-tauri/` 有 235 条测试（初版估算 227 条；实测 `just desktop-rust-check` 报告 235 条，以 235 为准。涵盖 `close_hides_window`、`main_window_csp`、`app_command_capability`、`build_kind_agreement`、`bridge`、`window`、`island`、`island_macos`、`login_shell_path`、`remote/*`）。
   - GitHub Actions（`.github/workflows/ci.yml`）和 GitLab CI（`.gitlab-ci.yml`）中均没有任何 job 执行这些测试；`.github/workflows/ci.yml:168` 的注释甚至引用了并不存在的 `desktop-rust` job。
   - 桌面壳层的编译需要 `desktop/dist/`（`tauri.conf.json` 的 `frontendDist`）与 `desktop/src-tauri/binaries/yi-agent-<host-triple>`（`externalBin`），两者均在 `.gitignore` 中、干净 checkout 上不存在。

2. **流水线重复执行（Overdesign / 冗余）**
   - **真进程生命周期测试重复**：`.gitlab-ci.yml` 的 `ci-push` 在 `just ci`（其内部 `just test` 已通过 `cargo nextest run --all-features --workspace --profile ci` 跑完全部 263 条非 ignored 进程生命周期测试）之后，又单独执行 `just runtime-lifecycle-check`（`cargo test` 再跑 22 个目标）。GitHub 侧已在 2026-11-08 删除了这份重复，但 GitLab 侧和 `justfile` 仍保留着。
   - **看板 Rust crate 重复**：`yi-agent-kanban-core`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 已并入主 Cargo workspace，由 `just ci` 的 `just test` 完整覆盖。但 GitHub `kanban` job 和 GitLab `ci-kanban` job 仍先执行 `just kanban-workspace-check`（重复编译并测试这 3 个 crate），GitHub `kanban` job 还为此额外安装 Rust 工具链并维护一份 Rust 缓存。

3. **半建成门禁停在中间态（Overdesign / 低性价比）**
   - `test-count-check`（`yi-agent-rs/scripts/test-count-guard.sh` + `crates/yi-agent-app-server/.test-count-baseline`）：在 `just ci` 中只盯住 19 个 crate 里的 1 个（`yi-agent-app-server`），其余 18 个未纳入；正常删改/重命名测试时必须手工 `--update` 基线，且曾在 GitLab 上因 `CARGO_TERM_COLOR=always` 引发假红。
   - `coverage-floor`（`yi-agent-rs/scripts/coverage-floor.sh`）：只盯住 1 个文件（`server/driver/turn_driver.rs`），不进 CI，前置生成 lcov 需 40 分钟独立编译 + 约 5 GB 磁盘，实操中无人常态运行。

## 目标与非目标

### 目标
1. 接通 `desktop/src-tauri/` 全部 235 条 Rust 测试到 GitHub PR（`macos` job）与 GitLab push（`ci-push` job），提供统一的本地/CI 入口 `just desktop-rust-check`。
2. 消除 GitLab `ci-push` 对 `runtime-lifecycle-check` 的重复执行，并移除已无调用方的 `runtime-lifecycle-check` recipe。
3. 消除 GitHub `kanban` 与 GitLab `ci-kanban` 对看板 Rust crate 的重复测试，让两个 job 聚焦于看板前端 UI 检查（`just kanban-ui-check`），同时保留 `just kanban-workspace-check` 与 `just kanban-check` 供本地定向运行。
4. 撤除 `test-count-check`（含脚本与基线）和 `coverage-floor`（含脚本），将 `just ci` 依赖数从 24 精简为 23。
5. 同步更新 `CLAUDE.md` 与 `docs/project-management/` 中受影响的门禁计数与条目状态。

### 非目标
- 不在本轮接入无头 Chrome 浏览器检查（`test:browser:*`）到 nightly（另案处理）。
- 不在本轮清盘 8 个未接进 `justfile` 的外围脚本自测（`test_build_rerun_paths.sh` 等）。
- 不将 `desktop/src-tauri` 合并进 `yi-agent-rs` Cargo workspace（保持独立 `Cargo.toml` / `Cargo.lock`）。
- 不将 `desktop-rust-check` 塞进 `just ci`：`just ci` 必须在无 GUI/macOS 依赖的 Linux 容器（GitLab `ci-mr` 的 `rust:latest`）中可运行。

## 设计方案

### 1. 桌面原生壳层测试入口：`desktop/scripts/test-tauri-rust.sh` + `just desktop-rust-check`

#### 运行约束
- `desktop/src-tauri/build.rs` 调用 `tauri_build::try_build(...)`，在编译期校验：
  1. `tauri.conf.json` 中 `build.frontendDist`（即 `desktop/dist`）存在；
  2. `bundle.externalBin`（即 `desktop/src-tauri/binaries/yi-agent-<host-triple>`）存在。
- `desktop/src-tauri` 的 235 条测试（含 `lib.rs` 单元测试、`close_hides_window`、`main_window_csp`、`app_command_capability`、`build_kind_agreement`）全部只依赖编译期存在性，**不**在测试运行期执行 sidecar 二进制或加载真实前端静态资源。
- 本地开发机上 `desktop/dist/` 和 `desktop/src-tauri/binaries/yi-agent-<triple>` 可能已经包含真实构建产物，脚本**绝不能覆盖或删除已有真实文件**。

#### 脚本行为规范（`desktop/scripts/test-tauri-rust.sh`）
1. 定位仓库根与 `desktop/` 目录（不依赖调用者的 cwd）。
2. 通过 `rustc -vV` 解析 `<host-triple>`（失败时显式报错 exit 1，不退化为空字符串）。
3. 检查并按需创建最小占位（记录“是否由本脚本创建”的布尔标记）：
   - 若 `desktop/dist` 不存在：`mkdir -p desktop/dist`，记 `CREATED_DIST=1`；若 `desktop/dist/index.html` 不存在，写入最小占位 `<!doctype html><title>test</title>`，记 `CREATED_INDEX=1`。
   - 若 `desktop/src-tauri/binaries` 不存在：`mkdir -p desktop/src-tauri/binaries`，记 `CREATED_BIN_DIR=1`。
   - 若 `desktop/src-tauri/binaries/yi-agent-<host-triple>` 不存在：写入空占位文件并 `chmod +x`，记 `CREATED_BIN=1`。
4. 注册 `trap cleanup EXIT`：仅删除本次脚本创建的占位文件/空目录；若原本已存在则完全不碰。
5. 执行 `cargo test --manifest-path "$DESKTOP_DIR/src-tauri/Cargo.toml" "$@"`（支持透传额外参数如 `--no-run` 或测试名过滤），并以 `cargo test` 的退出码退出。

#### Justfile 入口
在 `yi-agent-rs/justfile` 新增：
```just
# 桌面端原生壳层（Tauri Rust）测试。
# 独立于 `yi-agent-rs` workspace，依赖 macOS AppKit / Tauri 编译条件，故不进 `ci`。
# 干净 checkout 缺失 dist/ 与 externalBin 时由脚本自动补最小占位并在退出后清理，
# 不覆盖本地已有的真实构建产物。
desktop-rust-check *ARGS:
    bash ../desktop/scripts/test-tauri-rust.sh {{ARGS}}
```

#### 双流水线接入
- **GitHub Actions (`.github/workflows/ci.yml` → `macos` job)**：
  - `Swatinem/rust-cache@v2` 的 `workspaces` 扩展为：
    ```yaml
    workspaces: |
      yi-agent-rs
      desktop/src-tauri
    ```
  - 在 `Run macOS-gated tests` 之后新增步骤：
    ```yaml
    - name: Run desktop Rust (Tauri) tests
      working-directory: yi-agent-rs
      run: just desktop-rust-check
    ```
  - 更新 `macos` job 末尾注释：移除对不存在的 `desktop-rust` job 的引用，说明桌面 Rust 壳层测试已由本 job 覆盖，真实 Cmd+Q 冒烟仍为本机隔离 App 手动门禁。
- **GitLab CI (`.gitlab-ci.yml` → `ci-push` job)**：
  - 在 `just release-targets-check` 之后调用 `just desktop-rust-check`（替代原有的 `just runtime-lifecycle-check`）。
  - 注意：`ci-push` 已设 `CARGO_TARGET_DIR="$HOME/cargo-target/gitlab"`，这同样适用于 `desktop/src-tauri`，与现有缓存路径一致；脚本本身不硬编码 target 目录（遵循 `desktop-target-dir-check` 约束）。

### 2. 消除流水线重复执行

#### 2.1 移除重复的 `runtime-lifecycle-check`
- `.gitlab-ci.yml`：`ci-push` 删除 `- just runtime-lifecycle-check` 及其对应注释。
- `yi-agent-rs/justfile`：删除 `runtime-lifecycle-check` recipe 及其注释。
- 理由：所有 22 个目标均非 `#[ignore]`，已被 `just ci` → `just test`（`cargo nextest run --all-features --workspace --profile ci`）100% 覆盖；GitHub `macos` job 已在 2026-11-08 删除同一步骤并实测验证。

#### 2.2 精简 `kanban` / `ci-kanban` job 为纯 UI 门禁
- `.github/workflows/ci.yml` → `kanban` job：
  - 移除 `Install Rust toolchain`、`Cache cargo`、`Kanban Rust workspace`（`just kanban-workspace-check`）三步。
  - 保留 `Setup Node.js`、`Install just`、`Kanban UI`（`just kanban-ui-check`）。
  - 更新 job 顶部注释：说明三个看板 Rust crate 已在主 workspace 中由 `ci` job 覆盖，本 job 只负责需要 Node 的看板 SDK/UI 门禁。
- `.gitlab-ci.yml` → `ci-kanban` job：
  - 移除 `- just kanban-workspace-check`，只保留 `- just kanban-ui-check`。
  - 更新注释：说明 Rust crate 已由 `ci-push` 的 `just ci` 覆盖。
- `yi-agent-rs/justfile`：保留 `kanban-workspace-check` 与 `kanban-check`（供本地开发只改看板时快速定向运行），更新注释说明 CI 中由 `just ci` 覆盖 Rust 部分、由独立 job 跑 `kanban-ui-check`。

### 3. 撤除两项半建成门禁

#### 3.1 撤除 `test-count-check`
- `yi-agent-rs/justfile`：
  - 从 `ci:` 依赖列表移除 `test-count-check`（依赖总数 24 → 23）。
  - 删除 `test-count-check` recipe 及注释。
- 删除文件：
  - `yi-agent-rs/scripts/test-count-guard.sh`
  - `yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline`

#### 3.2 撤除 `coverage-floor`
- `yi-agent-rs/justfile`：删除 `coverage-floor` recipe 及注释。
- 删除文件：
  - `yi-agent-rs/scripts/coverage-floor.sh`

### 4. 脚本自测与静态约束检查
- `desktop/scripts/test_scripts_target_dir.sh` 会扫描 `desktop/scripts/*.sh` 防止硬编码 target 目录；新增的 `desktop/scripts/test-tauri-rust.sh` 不引用任何 target 路径，确保通过 `just desktop-target-dir-check`。
- 为 `desktop/scripts/test-tauri-rust.sh` 的占位创建与清理逻辑（特别是“已有真实产物绝不被覆盖/删除”的不变量）补充轻量自测或在验收中显式验证：
  - 干净目录（无 `dist/`、无 `binaries/`）→ 自动创建占位、`cargo test` 通过、退出后占位被清理干净、`git status` 干净；
  - 已有 `dist/index.html` 与 `binaries/yi-agent-<triple>` → 运行后原文件内容与 mtime 不变、不被删除。

### 5. 文档同步
- `CLAUDE.md`：将 `just ci` 的门禁计数从 `24` 同步为 `23`（两处：“涵盖 23 道门禁”、“共 23 项依赖”）。
- `docs/project-management/tooling.md`：
  - 将“测试计数门禁”和“单模块覆盖率下限”两条状态从 `[x]` 改为 `[-]`（已放弃），说明撤除理由（各仅覆盖 1/19 crate 或 1 个文件，维护成本高于信号价值）；同步更新 `docs/project-management/README.md` 的 `tooling` 计数。
- `docs/project-management/ci-cd.md`：
  - 新增一条 `[x]` 条目记录本次治理（接入 `desktop-rust-check` 覆盖 235 条测试、移除 GitLab 重复的 `runtime-lifecycle-check` 与两端重复的 `kanban-workspace-check`、撤除 `test-count-check` / `coverage-floor`），并同步更新 `docs/project-management/README.md` 的 `ci-cd` 计数。

## 风险与回滚

- **风险 1**：GitHub `macos-15` runner 上 `desktop/src-tauri` 首次编译拉取 crate 与构建耗时增加（估计 2–4 分钟，命中 `Swatinem/rust-cache@v2` 后降到约 30–60 秒）。可接受，因为换回的是 235 条核心桌面测试从 0 覆盖到全覆盖。
- **风险 2**：`desktop/scripts/test-tauri-rust.sh` 在异常中断时可能残留占位文件。由于 `desktop/dist` 和 `desktop/src-tauri/binaries` 均在 `desktop/.gitignore` 中，且 `trap cleanup EXIT` 覆盖正常/失败退出，风险极低；本地若有真实文件则完全不触碰。
- **回滚**：全部改动集中在脚本、justfile、两个 CI 配置和文档，不涉及任何产品运行时逻辑，单个 revert commit 即可完整回滚。

## 验收标准

1. `cd yi-agent-rs && just desktop-rust-check` 通过（235 条测试全绿）。
2. 在不包含 `desktop/dist` 和 `desktop/src-tauri/binaries` 的干净 worktree 中执行 `cd yi-agent-rs && just desktop-rust-check` 全绿，且退出后 `desktop/dist` 与 `desktop/src-tauri/binaries` 不残留。
3. 在已有 `desktop/dist/index.html` 与 `desktop/src-tauri/binaries/yi-agent-<triple>` 的目录中执行 `cd yi-agent-rs && just desktop-rust-check`，结束后原有文件内容保持原样。
4. `cd yi-agent-rs && just ci` 全绿（23 项依赖，含 `desktop-target-dir-check`、`nightly-workflow-check`、`affected-check` 等）。
5. `.github/workflows/ci.yml` 与 `.gitlab-ci.yml` 均可通过 YAML 语法解析，且无残留对 `runtime-lifecycle-check`、`test-count-check`、`coverage-floor` 的引用。
