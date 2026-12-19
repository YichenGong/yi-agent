# System Prompt 精简设计

日期：2026-12-19
方案范围：方案 A（纯文本与文档瘦身，不改动提示词组装机制、工具 schema 或 `Skill` 工具接口）

## 1. 背景与目标

每次会话启动时，`yi-agent` 会将以下四块内容拼成完整的 system prompt 发送给模型：

1. 内建 `DEFAULT_SYSTEM_PROMPT`（`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`，约 4.4 KB）
2. 项目指令 `CLAUDE.md`（注入为 `Project instructions (AGENTS.md)`，约 24.7 KB）
3. `Environment` + `Current date` 拼接段（`yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`）
4. Skills Catalog（由项目级 `.yi-agent/skills/`、用户级 `~/.yi-agent/skills/`、内置 `.system` skill 组成，约 6–7 KB）

当前总体积约 36 KB，存在四类显著问题：
- **低频排障/运维手册每轮全量注入**：`CLAUDE.md` 中超过 70% 为低频操作手册（打包独立 `.app`、`target/` 回收细节、`cargo test` 文件锁诊断与历史实测记录、测试分级设计原则），白白占用上下文与注意力。
- **内建提示词与工具 schema 重复、自相矛盾及笔误**：
  - `Tool use strategy` 示例使用 `echo '...' > src/utils/mod.rs` 写文件，与 `Task execution` 要求使用 `write/edit` 工具改文件矛盾；且 `&&` 合并命令已在 `bash` 工具描述中声明。
  - `Task execution` 存在历史残句 `"After writing or editing a file, prefer write/edit tools for file changes"`。
  - `Subagent integration` 占内建提示词近 1/3（20 行），绝大多数细节已在 `spawn_agent` 工具与参数描述中重复声明。
- **`Environment` 段与工具 schema 逐字重复**：说明文件工具解析相对路径、以及 `bash` 保持 cwd 的两句话在各工具描述中已经存在。
- **部分仓库维护的 Skill `description` 过长**：把应留在 `SKILL.md` 正文的细节塞进了 frontmatter 摘要，拉长了 Skills Catalog。

**目标**：在不改变系统提示词组装顺序、不改动运行时注入逻辑与工具接口的前提下，将单次会话系统提示词体积从约 **36 KB** 压降至约 **13 KB**（减重约 64%），消除矛盾与笔误，并保证**全部既有行为契约与单元测试零回归**。

## 2. 全局约束

1. **人设首段逐字保留不变**：`DEFAULT_SYSTEM_PROMPT` 第一段必须保持原样：
   `You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.`
2. **不改运行时组装逻辑与工具接口**：`LivePromptComposer` 拼接顺序（`default → user → AGENTS.md → Environment → Current date → catalog → role → side policy`）、`spawn_agent` schema、`Skill` 工具接口均保持不变。
3. **不丢运维知识**：从 `CLAUDE.md` 移出的低频操作与排障手册必须完整沉淀到 `docs/dev-ops.md`，并在 `CLAUDE.md` 保留明确索引。
4. **不放松现有测试断言**：以下测试断言必须保持全部通过（无需删弱断言）：
   - `yi-agent-core`: `default_system_prompt_discourages_unbounded_glob`、`default_system_prompt_requires_progress_narration`、`default_system_prompt_asks_for_a_single_reconnaissance_pass`
   - `yi-agent-runtime`: `environment_section_*`、`normal_role_orders_every_segment`、`base_prompt_matches_the_historical_order`
   - `yi-agent`: `default_system_prompt_requires_a_workdir_for_isolation`
   - `yi-agent-skills`: `integration` 与 `system` 模块全部内置 skill 释放测试
5. **只改本仓库维护的 skill**：仅调整 `.yi-agent/skills/` 与 `yi-agent-rs/crates/yi-agent-skills/src/assets/` 下的 `SKILL.md` frontmatter `description`，不触碰 `~/.yi-agent/skills/` 下的第三方/用户 skill。

## 3. 分模块设计

### 3.1 `CLAUDE.md` 拆分与精简（24.7 KB → ~4 KB）

- **新建 `docs/dev-ops.md`**：收纳从 `CLAUDE.md` 拆出的四块低频参考手册，确保命令与判据不丢失：
  1. 打包独立 `.app`（`YI_AGENT_HOME` / bundle 标识 / worktree 补 sidecar 软链 / 先建前端再 `tauri build` / 三层重签 / 验收与清理注意）
  2. 磁盘占用与 `target/` 回收（先看再删、`just reclaim` 四个判据、`cargo clean` 粒度、进程检查）
  3. `cargo test` 并发、文件锁、卡住与死锁排查（`sample` 抓栈）、残留进程说明
  4. 测试分级设计与真实 LLM 测试（关键不变量、配置源 `models.json`、已知失败项、`yi-agent run --json`）
- **精简 `CLAUDE.md`**：仅保留每轮对话都适用的硬规则与速查表：
  1. 启动强制加载 `using-superpowers`（4 条硬规则，删除与 `SKILL.md` 重复的长段说理）
  2. 搜索范围禁区与项目外查找顺序（3 条）
  3. 分支与 worktree 规范（3 条）
  4. Commit 与 CI 规范（conventional commits、禁 `Co-Authored-By`、`cargo fmt --all`、`just ci`、`rust-version`、纯文档例外）
  5. 测试与构建速查表（L0/L1/L2/L3/live/单测 + 避 `cargo test --workspace` + `just reclaim` + 指向 `docs/dev-ops.md` 的索引）
  6. 桌面 UI 调试（`ui-screenshot` skill、viewport 最小宽度、WKWebView 边界）
  7. 项目进度维护（三态、禁 `[~]`、可验证判据、新增 crate 同步登记）

### 3.2 内建 `DEFAULT_SYSTEM_PROMPT` 精简（4.4 KB → ~1.9 KB）

修改文件：`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`

- 保留首段人设逐字不变。
- `Tool use strategy`：
  - 删除 `mkdir -p ... && echo '...' > ... && cargo test` 矛盾示例与重复的 `bash &&` 指导。
  - 合并为 2 条：并行发独立调用以最小化 round-trip；不熟悉代码时先并行侦察再动手（保留 `"Reconnoitre before editing"` 和 `"Do not explore one file per turn"`）。
- `Style`：精简为 `"Style: Never use emoji. Plain text only."`。
- `Progress narration`：压缩为 4 条短句，保留测试依赖的关键短语：
  - `"Progress narration:"`
  - `"1-2 sentences"`
  - `"At least every ~10 tool calls"`
  - `"Narration rides along with the tool call in the same response"`
  - `"in the language the user writes in"`
- `Task execution`：
  - 修复笔误残句：改为 `"Use write/edit tools for file changes; reserve bash for checks or batch mechanical operations."`。
  - 其余条款收紧为一句话一条（保持完成任务不缩水、完成前验证/引证、失败时诊断重试、缺失信息合理假设并说明）。
- `File discovery`：收紧为 2 条短句，保留 `glob({"path":".","pattern":"**/*"})`、`rg --files`、`target/`、`.worktrees/`。
- `Subagent integration`：从 20 行收紧为 3 条短句，保留 `fork: false`、`workdir`、`git worktree add`、`git merge --no-ff`、`coding_requires_git`、`remedy.commands`、`read_only`。

### 3.3 `Environment` 拼接段去重

修改文件：`yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`（`stable_tail` 函数）

删除与工具 schema 逐字重复的两句：
- `"All file tools (read/edit/write/grep/glob) resolve relative paths against this directory."`
- `"The bash tool starts in this directory and keeps its working directory across calls."`

保留：
- `## Environment`
- `Working directory: <workdir>`
- `Run \`pwd\` once when you need to confirm a location after \`cd\`.`
- `Do not probe for the project location; if this directory looks wrong, say so instead of guessing other paths.`
- 紧随其后的 `Current date: YYYY-MM-DD` 顺序不变。

### 3.4 仓库内 Skills Catalog 摘要收紧

仅修改以下 6 个文件的 YAML frontmatter `description` 字段（正文不动）：

1. `.yi-agent/skills/releasing/SKILL.md`
2. `.yi-agent/skills/report-to-user/SKILL.md`
3. `.yi-agent/skills/ui-screenshot/SKILL.md`
4. `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`
5. `yi-agent-rs/crates/yi-agent-skills/src/assets/git-diff-review/SKILL.md`
6. `yi-agent-rs/crates/yi-agent-skills/src/assets/mcp-setup/SKILL.md`

每条摘要控制在 1–2 句、<= 260 字符，保留核心中文/英文触发词与适用边界。

## 4. 验证方案

1. 单元测试（按 crate 逐个验证）：
   - `just test-crate yi-agent-core`
   - `just test-crate yi-agent-runtime`
   - `just test-crate yi-agent-skills`
   - `just test-crate yi-agent`
2. 格式与全量 CI 门禁：
   - `cargo fmt --all`
   - `just ci`（合入 `main` 前与合入后各跑一次）
3. 体积回归核对：
   - `wc -c CLAUDE.md yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` 确认 `CLAUDE.md` <= 5 KB、`system_prompt.rs` <= 2.5 KB。
