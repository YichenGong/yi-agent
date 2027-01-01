# CLAUDE.md

项目级指令。详细运维与排障手册见 `docs/dev-ops.md`。

## 启动时强制加载 `using-superpowers` skill

- **所有工作会话在开始任何响应或动作之前，都必须先加载 `superpowers:using-superpowers` skill**（包括简单提问、澄清、看代码）。
- 只要某个 skill 有哪怕 1% 的可能适用，就必须加载并先声明 `Using [skill] to [purpose]` 再按流程执行。
- 典型路径：造功能 → `superpowers:brainstorming`；修 bug → `superpowers:systematic-debugging`；随后才是实现类 skill。
- 优先级：用户在本文件及直接指令中的要求 > skill > 默认行为。

## 搜索范围

- 默认搜索起点永远是当前项目目录或其子目录；仓库内搜索不受限。
- **禁止**从 `/`、`~`、`$HOME`、`/Users`、`/Applications`、`/System`、`/Library`、`/tmp` 及 `~/Documents`、`~/Downloads`、`~/Desktop` 发起递归搜索（只列一层的 `ls` 允许）。
- 需要项目外信息时：先定点查已知路径 / `which` / `brew --prefix`，不知道路径直接问用户；用户明确给出目录后才在其中有界搜索（限 `-maxdepth`、排除 `node_modules`/`target`/`.git`/`Caches` 并截断）。

## 分支与 worktree 规范

- **严禁在 `main` 分支上直接修改或提交**（含文档、配置、hotfix/回滚）。
- 建 worktree：`git worktree add .worktrees/<branch> -b <type>/<name>`（`<type>` 用 conventional commits 前缀）。
- 在 worktree 内完成验证与提交后，回 `main` 执行 `git merge --no-ff <branch>`，合并后删分支并 `git worktree remove`。

## Commit 与 CI 规范

- Commit message 用 conventional commits（首行 <= 72 字符），**不要**写 `Co-Authored-By: Claude ...`。
- **开发轮（worktree 内提交前）**：在 `yi-agent-rs/` 下跑 `cargo fmt --all` 和 `just ci-fast` 全绿（增量 fmt + 定向 clippy + `test-affected` + `secret-check`）；若改动了桌面前端 / Tauri Rust / 看板 UI，同步跑对应的局部检查（`just desktop-check` / `just desktop-rust-check` / `just kanban-ui-check`）。**不再要求**在合并锁外预先空跑全量 `just ci`。
- **合并轮（`main` 合并树上）**：合并前记录 `PRE_MERGE=$(git rev-parse HEAD)`，执行 `git merge --no-ff <branch>` 后，统一在 `yi-agent-rs/` 下执行 `just ci-merge "$PRE_MERGE"` 作为唯一权威门禁（按 diff 路径自动路由文档/前端/Tauri/看板 UI/全量 `just ci`，跨界改动自动叠加；若失败且无法安全修复则 `git reset --hard "$PRE_MERGE"` 回滚）。远端 CI 与手动全量仍以 `just ci` 为入口（`msrv-check` 与 `audit` 在 `Cargo.toml`/`Cargo.lock` 有改动时自动触发，远端无条件执行，强制全部门禁用 `just ci-full`）。
- 改动依赖后同步更新 `rust-version`（取非可选依赖图中的最高值，`msrv-check` 会用该工具链实编）。
- **纯文档改动**（仅 `docs/`、`CLAUDE.md`、`README.md` 等）仍走 worktree + `git merge --no-ff`，合并轮执行 `just ci-merge "$PRE_MERGE"` 会自动路由至文档类轻门禁（`model-setup-docs-check` + `secret-check`），免跑全量 Rust 编译与单测。

## 测试与构建速查

| 场景 | 命令（在 `yi-agent-rs/` 下） |
|---|---|
| 编译检查（L0） | `just check-fast` |
| 单 crate（L1） | `just test-crate <crate>` |
| 受影响闭包（L2） | `just test-affected [ref]` |
| 全量 mock+proc（L3） | `just test`（永不调真实 API） |
| 真实 LLM（live） | `just test-live [suite]`（无 key 时 `SKIPPED`） |
| 单个测试 | `cargo nextest run --all-features -p <crate> -E 'test(<name>)'` |
| 分支内快速门禁 | `just ci-fast`（增量 fmt + 定向 clippy + `test-affected` + `secret-check`） |
| 合并权威门禁（路径感知） | `just ci-merge <pre-merge-rev>`（合并后在 `main` 上执行，自动路由并叠加跨界检查） |
| 完整本地 CI（强制所有门禁） | `just ci-full`（`YI_FORCE_DEP_GATES=1 just ci`，含 `msrv-check` + `audit`） |

- 避免直接跑 `cargo test --workspace`（易 OOM/级联）；优先按 crate 或用上表 `just` 入口。
- `just test` 并发预检报 WARN 且遇到超时失败时，先独占复跑再判断。
- 回收 `target/` 首选 `just reclaim --apply`（连 worktree 加 `--include-worktrees`），避免盲目 `cargo clean`。
- 回收已合入 main 的 worktree（删目录、删分支、prune）时，先加载项目级 skill `reclaim-worktree`（只删磁盘，不 archive 看板卡片）。
- 打包独立 `.app`、排查 cargo 锁/死锁、测试分级设计细节见 `docs/dev-ops.md`。

## 桌面 UI 调试

- 改 `desktop/src/` 组件、CSS 或布局需要看渲染效果时，加载项目级 skill `ui-screenshot`（底层 `cd desktop && npm run shot -- --page <fixture>`，产物在 `.artifacts/shots/`）。
- `--viewport` 不得小于 fixture 宽度（`session-view`/`stream-live` 650，`transcript-window`/`session-completeness` 900），否则内容落出视口呈白屏；headless Chrome 结果不能替代 WKWebView 原生验收。

## 项目进度维护

- 每完成一组需求，同一 commit/PR 内同步更新 `docs/project-management/` 对应模块文件与 `docs/project-management/README.md` 计数。
- 状态仅用 `[x]` 已完成 / `[ ]` 未完成 / `[-]` 已放弃，**禁用 `[~]`**（`bug-list.md` 同理）；每条须附可验证判据（代码位置或命令）。
- 新增 crate 时同步新建对应模块文件并在索引表登记。
