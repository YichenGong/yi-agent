# System Prompt Simplification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Shrink the assembled session system prompt from ~36 KB to ~13 KB by splitting low-frequency manuals out of `CLAUDE.md`, deduplicating and fixing `DEFAULT_SYSTEM_PROMPT` and the `Environment` section, and tightening repository-owned skill descriptions.

**Architecture:** Pure text and documentation refactoring across four independent areas (`CLAUDE.md` + `docs/dev-ops.md`, `yi-agent-core/src/system_prompt.rs`, `yi-agent-runtime/src/live_settings/prompt.rs`, and 6 repository `SKILL.md` frontmatters). No changes to prompt assembly order, runtime injection logic, tool schemas, or `Skill` tool interfaces.

**Tech Stack:** Rust workspace (`yi-agent-rs`), Cargo / Nextest (`just`), Markdown / YAML frontmatter.

## Global Constraints

- Persona paragraph in `DEFAULT_SYSTEM_PROMPT` MUST remain verbatim: `You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.`
- Prompt assembly order (`default → user → AGENTS.md → Environment → Current date → catalog → role → side policy`) and all tool schemas MUST NOT change.
- No operational or troubleshooting knowledge from `CLAUDE.md` may be lost; move all removed manuals verbatim/structured into `docs/dev-ops.md`.
- All existing unit/integration tests MUST pass without weakening assertions.
- Only edit repository-owned skills under `.yi-agent/skills/` and `yi-agent-rs/crates/yi-agent-skills/src/assets/`; do not touch `~/.yi-agent/skills/`.
- All commands below assume working in a dedicated git worktree (never directly on `main`). Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before finishing.

---

### Task 1: Split `CLAUDE.md` manuals into `docs/dev-ops.md` and slim `CLAUDE.md`

**Files:**
- Create: `docs/dev-ops.md`
- Modify: `CLAUDE.md`

**Interfaces:**
- Consumes: Existing `CLAUDE.md` content.
- Produces: `docs/dev-ops.md` (reference manual) and slimmed `CLAUDE.md` (<= 5 KB, keeps every always-on rule + pointer to `docs/dev-ops.md`).

- [ ] **Step 1: Create `docs/dev-ops.md` with the moved operational and troubleshooting manuals**

Write `docs/dev-ops.md`:

```markdown
# 开发运维与排障手册

本文件收纳从 `CLAUDE.md` 拆出的低频操作手册与排障指南，需要时按节查阅。

## 打包独立 app(不与主环境冲突)

想把改动打成第二个 `.app` 试用、又不污染正在用的正式版时,按下面做。这套流程来自 2026-10-25 打 `/Applications/yi-agent-nongit.app` 的实测踩坑。

### 1. 隔离实例状态:必须设 `YI_AGENT_HOME`

桌面壳与 sidecar 都按 `YI_AGENT_HOME` 解析实例根(`paths::instance_home`)。**不设就会共用 `~/.yi-agent`**:relay session、runtime sqlite、threads 全部撞车,两个 sidecar 连同一个 relay session,消息随机分流,表现为"daemon 时好时坏"。写入 `Info.plist`(注意 `LSEnvironment` 不展开 `~`,必须绝对路径):

```bash
P=/Applications/<新app>.app/Contents/Info.plist
/usr/libexec/PlistBuddy -c "Add :LSEnvironment dict" "$P"
/usr/libexec/PlistBuddy -c "Add :LSEnvironment:YI_AGENT_HOME string $HOME/.yi-agent-<实例名>" "$P"
```

### 2. 改 bundle 标识,否则与正式版互踢

```bash
/usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier com.gongyichen.desktop.<实例名>" "$P"
/usr/libexec/PlistBuddy -c "Set :CFBundleName yi-agent-<实例名>" "$P"
/usr/libexec/PlistBuddy -c "Set :CFBundleDisplayName yi-agent-<实例名>" "$P"
```

### 3. worktree 里必须补 sidecar 二进制

`tauri.conf.json` 的 `bundle.externalBin` 要求 `desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin` 存在,否则 build script 直接报 `resource path doesn't exist`。worktree 里没有该文件,软链过来:

```bash
mkdir -p desktop/src-tauri/binaries
ln -sf <主仓库>/desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin \
       desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin
```

### 4. 必须先构建前端再 `tauri build`,否则白屏

`dist/` 缺失时 `cargo build --release` 出的是 **dev 版**(连 `http://localhost:1420`),装进 app 后 webview 报 `-1004` 白屏,且**前端不初始化 → `setup` 里的 sidecar 也不起**。正确顺序(注意 `node`/`cargo` 可能不在默认 PATH):

```bash
export PATH="/opt/homebrew/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cd desktop && npm ci && npm run build          # 产出 dist/
npx tauri build --bundles app                  # 产物在 target/release/bundle/macos/
```

用产出的 bundle 作为源,不要手拼 app 目录。

### 5. 换二进制后三层重签

`cp` 覆盖 `MacOS/` 下任何二进制都会破坏签名,按 sidecar → desktop → app 的顺序重签:

```bash
codesign --force --sign - "$APP/Contents/MacOS/yi-agent"
codesign --force --sign - "$APP/Contents/MacOS/desktop"
codesign --force --sign - "$APP"
codesign -v "$APP"   # 应 exit 0
```

### 6. 验收方式

- 比对两个 sidecar 的 relay 参数,必须不同(新实例未配置 relay 时应**完全没有** `--relay` 参数):
  `ps axo command | grep "app-server --listen" | grep -o "session=[a-f0-9]*"`
- 确认独立目录生成:`ls ~/.yi-agent-<实例名>/.yi-agent/`
- **不要只用 `open -a` 验收 sidecar**:`setup` 里的 `bridge::spawn` 在 `open -a` 启动时不总拉起 sidecar(已有问题,与打包无关)。要可靠复现就在命令行直接跑 `Contents/MacOS/desktop`。
- 清理时注意监督循环会重启 sidecar:必须先杀 desktop 父进程,否则只杀 sidecar 会被立刻拉起。

## 磁盘占用:`target/` 回收

Cargo 的 `target/` 不会自动回收,开发阶段收尾时(feature 合完、`just ci` 通过、不再需要增量编译)按需清理。有改动在进行中时不要清理。

- **先看再删**:
  ```bash
  cargo clean --dry-run
  du -sh target .worktrees/*/yi-agent-rs/target
  df -h .
  ```
- **首选 `just reclaim`,不要整体 `cargo clean`**(四个判据:D1 旧增量会话、D2 孤儿与未引用 `.o`、D3 `--prune-units=N` 多余单元目录、D4 陈旧二进制与 dSYM;自带 `--min-age 600` 和 `.cargo-build-lock` 并发护栏):
  ```bash
  cd yi-agent-rs
  just reclaim                              # 预演
  just reclaim --apply                      # 真删
  just reclaim --apply --include-worktrees  # 连 .worktrees/* 的 target 一起
  just reclaim --apply --prune-units 1      # 额外裁掉多余单元目录
  ```
- **按粒度清理**:`cargo clean --profile dev` / `cargo clean -p <crate>` / `cargo clean`。已合并的 worktree 直接 `git worktree remove <path>` 最省空间。
- **删之前确认无编译进程**:`ps aux | grep -v grep | grep -E "cargo|rustc|yi_agent"`。

## `cargo test` 并发、锁与卡住排查

### 并发与锁

cargo 在**编译阶段**持有两类文件锁,测试真正运行后即释放:
- `~/.cargo/.package-cache` / `.package-cache-mutate`(全局)→ `Blocking waiting for file lock on package cache`
- `<target>/{debug,release}/.cargo-lock`(单 target)→ `Blocking waiting for file lock on build directory`

看着"永远卡死"的常见原因:
1. 持锁进程被 `SIGSTOP`/Ctrl-Z 暂停(`stat=T`),`kill -CONT` 或杀掉即可恢复。
2. 前一个 cargo 在跑全量 workspace 编译。
3. 多个 worktree 共用同一个 `CARGO_TARGET_DIR`。

诊断命令:
```bash
ps ax -o pid=,stat=,etime=,command= | grep -E "cargo |rustc " | grep -v grep
lsof ~/.cargo/.package-cache-mutate 2>/dev/null
find . -name '.cargo-lock' 2>/dev/null | while read f; do
  printf '%-45s -> %s\n' "$f" "$(lsof "$f" 2>/dev/null | tail -n +2 | awk '{print $1"/"$2}' | tr '\n' ' ')"
done
```

同一仓库并行跑测试的三种方式:
1. 各自独立 target:`CARGO_TARGET_DIR=target/a cargo test -p ...`（注意 `crates/yi-agent/tests/` 有 5 处回退到相对路径 `target/debug/yi-agent`）。
2. 先 `cargo test --workspace --no-run`,再并发跑 `target/debug/deps/<binary>`。
3. 串行 `&&`。

### 排查具体测试卡住

- 先跑 `cargo test --no-run` 区分编译卡还是测试卡。
- cancel/interrupt 类测试卡住优先检查是否在 `agent.run()` 之前捕获了 cancel token(`Agent::run()` 会重置 token)。
- 定位死锁用 macOS `sample`:`ps ax -o pid=,command= | grep yi_agent` → `sample <pid> 2`,看 `Call graph` 线程名。
- 残留测试二进制(`yi_agent_*`)不持有 `.cargo-lock`,持锁的永远是 `cargo` 进程本身;不要随意 `find target -name "*.lock" -delete`。

## 测试分级设计与真实 LLM 测试

- 实现:`yi-agent-rs/scripts/test-tiers.sh`、`yi-agent-rs/scripts/test-live.sh`、`.config/nextest.toml`。
- 设计依据:`docs/superpowers/specs/2026-11-08-unified-test-tiers-design.md`。
- 关键不变量:
  - L0 必带 `--all-targets`(覆盖 108 个集成测试 target);L1/L2 必带 `--all-features`(`test-support` feature 门控测试钩子)。
  - L2 用 nextest 原生 `rdeps()`,基准为 merge-base 两点 diff,映射失败必须非零退出;判据自测 `just affected-check`。
  - `live` 必须走 `[profile.live]`(超时 600s > 测试自身 300s 预算);default profile 的 `default-filter` 必须用 `binary_id(...)` 限定排除 live 测试,避免误伤名称以 `real_` 开头的普通测试。
  - 真实 LLM 测试配置源为 `~/.yi-agent/models.json` 默认条目(`scripts/export-model-env.sh` 导出,入口会先 `unset` shell 全局 key),无 key 时打印 `SKIPPED` 并 exit 0,CI 不跑 live。
  - 已知 live 失败:`real_openai_*`(硬连 `api.openai.com`)、`e2e_auto_compact_triggers`(依赖 token 计数假设)。
  - 端到端测试载体为 `yi-agent run`(支持 `--json` 输出 JSONL)。
```

- [ ] **Step 2: Replace `CLAUDE.md` with the slimmed always-on rules and index**

Write `CLAUDE.md`:

```markdown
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
- 代码改动提交前（在 `yi-agent-rs/` 下）必须跑 `cargo fmt --all` 和 `just ci` 全绿，合并到 `main` 后再跑一次 `just ci`（唯一 CI 入口，清单以 `yi-agent-rs/justfile` 的 `ci:` 行为准）。
- 改动依赖后同步更新 `rust-version`（取非可选依赖图中的最高值，`msrv-check` 会用该工具链实编）。
- **纯文档改动**（仅 `docs/`、`CLAUDE.md`、`README.md` 等）免跑 `just ci` / 单测，但仍走 worktree + `git merge --no-ff`。

## 测试与构建速查

| 场景 | 命令（在 `yi-agent-rs/` 下） |
|---|---|
| 编译检查（L0） | `just check-fast` |
| 单 crate（L1） | `just test-crate <crate>` |
| 受影响闭包（L2） | `just test-affected [ref]` |
| 全量 mock+proc（L3） | `just test`（永不调真实 API） |
| 真实 LLM（live） | `just test-live [suite]`（无 key 时 `SKIPPED`） |
| 单个测试 | `cargo nextest run --all-features -p <crate> -E 'test(<name>)'` |

- 避免直接跑 `cargo test --workspace`（易 OOM/级联）；优先按 crate 或用上表 `just` 入口。
- `just test` 并发预检报 WARN 且遇到超时失败时，先独占复跑再判断。
- 回收 `target/` 首选 `just reclaim --apply`（连 worktree 加 `--include-worktrees`），避免盲目 `cargo clean`。
- 打包独立 `.app`、排查 cargo 锁/死锁、测试分级设计细节见 `docs/dev-ops.md`。

## 桌面 UI 调试

- 改 `desktop/src/` 组件、CSS 或布局需要看渲染效果时，加载项目级 skill `ui-screenshot`（底层 `cd desktop && npm run shot -- --page <fixture>`，产物在 `.artifacts/shots/`）。
- `--viewport` 不得小于 fixture 宽度（`session-view`/`stream-live` 650，`transcript-window`/`session-completeness` 900），否则内容落出视口呈白屏；headless Chrome 结果不能替代 WKWebView 原生验收。

## 项目进度维护

- 每完成一组需求，同一 commit/PR 内同步更新 `docs/project-management/` 对应模块文件与 `docs/project-management/README.md` 计数。
- 状态仅用 `[x]` 已完成 / `[ ]` 未完成 / `[-]` 已放弃，**禁用 `[~]`**（`bug-list.md` 同理）；每条须附可验证判据（代码位置或命令）。
- 新增 crate 时同步新建对应模块文件并在索引表登记。
```

- [ ] **Step 3: Verify size target and commit**

Run: `wc -c CLAUDE.md docs/dev-ops.md`
Expected: `CLAUDE.md` <= 5000 bytes, `docs/dev-ops.md` exists and non-empty.

```bash
git add CLAUDE.md docs/dev-ops.md
git commit -m "docs: split low-frequency dev-ops manuals out of CLAUDE.md"
```

---

### Task 2: Simplify `DEFAULT_SYSTEM_PROMPT` while keeping persona verbatim

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs:1-79`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:8101-8146`
- Test: `yi-agent-rs/crates/yi-agent/src/main.rs:6024-6047`

**Interfaces:**
- Consumes: `pub(crate) const DEFAULT_SYSTEM_PROMPT: &str` returned by `AgentConfig::default_system_prompt()`.
- Produces: Slimmed `DEFAULT_SYSTEM_PROMPT` (~1.9 KB) preserving persona verbatim and all contract phrases checked by tests.

- [ ] **Step 1: Update `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`**

Replace the file contents with:

```rust
//! 内建 system prompt 的正文。
//!
//! 从 `agent.rs` 的 `AgentConfig::default_system_prompt` 里搬出，便于独立维护。

/// 内建 system prompt 正文。`AgentConfig::default_system_prompt` 返回它的副本。
pub(crate) const DEFAULT_SYSTEM_PROMPT: &str = r#"You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.

Tool use strategy:
- Minimize round-trips: issue independent tool calls in parallel in a single response, and only split across turns when a step genuinely depends on an earlier result.
- Reconnoitre before editing: for unfamiliar code, gather the picture in parallel on the first turn (layout, entry point, key files), then act. Do not explore one file per turn.

Style: Never use emoji. Plain text only.

Progress narration:
- Open tool-calling responses with 1-2 sentences of prose saying what you are about to do and why.
- At least every ~10 tool calls, summarize where you are, what you found, and what is next.
- Narration rides along with the tool call in the same response; never split calls just to narrate.
- Always narrate in the language the user writes in.

Task execution:
- Keep working until the request is fully resolved; do not substitute a narrower task.
- Verify before declaring done: run relevant build/test commands for code changes, and cite sources for factual claims.
- Use write/edit tools for file changes; reserve bash for checks or batch mechanical operations.
- On tool failure, diagnose and retry with a fix instead of stopping.
- When details are missing, state a reasonable assumption and proceed unless it is risky or irreversible.

File discovery:
- Avoid unbounded root globs like glob({"path":".","pattern":"**/*"}); prefer `rg --files`, targeted paths, or search-first workflows.
- Skip generated or heavy directories (`.git/`, `target/`, `node_modules/`, `.worktrees/`, caches, build outputs) unless required.

Subagent integration:
- Delegated children inherit conversation history by default (`fork: false` for a clean slate) and run in `workdir`.
- For isolated changes, create a worktree first (`git worktree add <path> -b <branch>`) and integrate delivered commits yourself (`git merge --no-ff <commit>` + re-verify); the runtime never manages or merges worktrees.
- On `coding_requires_git` refusal, ask the user before initializing git (`remedy.commands`); if they decline, do not retry `coding` in this session — use a `read_only` child or do the work yourself."#;
```

- [ ] **Step 2: Run the prompt contract tests in `yi-agent-core` and `yi-agent`**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(default_system_prompt)' && cargo nextest run --all-features -p yi-agent -E 'test(default_system_prompt_requires_a_workdir_for_isolation)'
```
Expected: All 4 tests PASS (0 failures).

- [ ] **Step 3: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs
git commit -m "refactor(core): simplify DEFAULT_SYSTEM_PROMPT and fix contradictions"
```

---

### Task 3: Deduplicate the `Environment` section in `LivePromptComposer`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs:302-310`
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs:1520-1575`
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs:444-471`

**Interfaces:**
- Consumes: `stable_tail(workdir: &Path) -> String`.
- Produces: Shorter `## Environment` block keeping `Working directory:`, `pwd` guidance, no-probing rule, and `Current date:` ordering.

- [ ] **Step 1: Edit `stable_tail` in `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`**

Replace lines 302–310:

```rust
    tail.push_str("\n\n## Environment\n\n");
    tail.push_str(&format!("Working directory: {}\n", workdir.display()));
    tail.push_str(
        "Run `pwd` once when you need to confirm a location after `cd`.\n\
         Do not probe for the project location; if this directory looks wrong, say so instead of guessing other paths.",
    );
```

- [ ] **Step 2: Run `yi-agent-runtime` prompt and bootstrap tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(environment_section) | test(normal_role_orders_every_segment) | test(base_prompt_matches_the_historical_order)'
```
Expected: All tests PASS.

- [ ] **Step 3: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs
git commit -m "refactor(runtime): remove tool-schema duplication from Environment prompt"
```

---

### Task 4: Tighten verbose `description` frontmatter in repository-owned skills

**Files:**
- Modify: `.yi-agent/skills/releasing/SKILL.md:3`
- Modify: `.yi-agent/skills/report-to-user/SKILL.md:3`
- Modify: `.yi-agent/skills/ui-screenshot/SKILL.md:3`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md:3`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review/SKILL.md:3`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/mcp-setup/SKILL.md:3`
- Test: `yi-agent-rs/crates/yi-agent-skills/tests/integration.rs`

**Interfaces:**
- Consumes: YAML frontmatter `description` field parsed by `yi-agent-skills/src/loader.rs`.
- Produces: Concise 1–2 sentence `description` values (<= 260 chars each) preserving trigger keywords.

- [ ] **Step 1: Update the 3 project-level skill descriptions under `.yi-agent/skills/`**

1. `.yi-agent/skills/releasing/SKILL.md`:
```yaml
description: Use when bumping versions, publishing releases to GitLab/GitHub, or troubleshooting release/tag pipelines (stuck jobs, missing artifacts, 403 errors, rerun vs fix-forward vs re-tag).
```

2. `.yi-agent/skills/report-to-user/SKILL.md`:
```yaml
description: Use when reporting progress, results, problems, or plans to the user (汇报/进展/结论/我改了什么). Defaults to concise executive-style summaries (problem/plan/payoff) without code details unless technical detail is requested or needed for a decision.
```

3. `.yi-agent/skills/ui-screenshot/SKILL.md`:
```yaml
description: Use when visually inspecting or verifying desktop UI layout, scroll geometry, theming, or rendering; captures components via headless Chrome to a PNG.
```

- [ ] **Step 2: Update the 3 bundled skill descriptions under `yi-agent-rs/crates/yi-agent-skills/src/assets/`**

1. `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`:
```yaml
description: "Use when driving the Superpowers kanban board CLI: enqueue spec+plan pairs (\"加到看板\", \"排队\"), record/promote pre-queued ideas (\"先记着\"), check queue status, request merge slots (\"合并这张卡\"), or settle/archive merged cards. Never writes specs, plans, or board files."
```

2. `yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review/SKILL.md`:
```yaml
description: Use when the user should review code changes from this conversation; opens the desktop Git Diff tab driven by a read-only command such as git diff or git log.
```

3. `yi-agent-rs/crates/yi-agent-skills/src/assets/mcp-setup/SKILL.md`:
```yaml
description: Use when adding, disabling, removing, configuring (`mcp.json`), or troubleshooting MCP servers for yi-agent (missing tools or probe failures).
```

- [ ] **Step 3: Run `yi-agent-skills` crate tests**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-skills
```
Expected: PASS (bundled skill extraction, YAML parsing, and catalog rendering all succeed).

- [ ] **Step 4: Commit**

```bash
git add .yi-agent/skills/ yi-agent-rs/crates/yi-agent-skills/src/assets/
git commit -m "docs(skills): tighten verbose skill catalog descriptions"
```

---

### Task 5: Full verification (`just ci`) and size check

**Files:**
- None (verification only)

- [ ] **Step 1: Verify file sizes meet design targets**

Run:
```bash
wc -c CLAUDE.md yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs
```
Expected: `CLAUDE.md` <= 5000 bytes, `system_prompt.rs` <= 2500 bytes.

- [ ] **Step 2: Run full CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 CI gates PASS (exit 0).
