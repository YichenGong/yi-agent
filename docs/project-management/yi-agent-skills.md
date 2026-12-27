# yi-agent-skills

## 模块说明

yi-agent 的 skills 系统，提供可发现的 skill 目录（类似 Claude Code 的 skills 概念）。`yi-agent-skills` crate 负责 skill 的发现、加载与 catalog 渲染；`yi-agent-tools` 中的 `SkillTool` 通过该服务让 agent 能执行 skill。

## 范围边界

**做什么：**
- Skill 元数据模型（`SkillMetadata`、`SkillScope`：Project / User / System）
- 多根目录 skill 发现（项目 `.yi-agent/skills/`、用户 `~/.yi-agent/skills/`、系统内置）
- YAML skill 定义加载与校验
- `SkillsService`：根目录管理、snapshot、catalog 渲染（按预算截断）
- 系统级 skill 内置安装（`install_system_skills()`）
- `SkillTool`：把 skill 暴露为 agent 可调用的 Tool
- 系统提示词注入 skill catalog（受 `--skills-catalog-budget` 控制）

**不做什么：**
- 不做 skill 的在线市场或远程拉取
- 不做 skill 版本管理
- 不做 skill 沙箱隔离（skill 在 agent 进程内执行）

## Features

- [x] Skills 系统设计 — 设计与实现文档齐全 — [设计](../superpowers/plans/2026-07-25-skills-design.md) · [实现](../superpowers/plans/2026-07-25-skills-impl.md)
- [x] Skill 元数据与作用域 — `crates/yi-agent-skills/src/model.rs` 定义 `SkillMetadata` + `SkillScope`（Project/User/System）
- [x] 多根目录发现与 YAML 加载 — `discovery.rs::discover_skills()` + `loader.rs` 实现 YAML 解析校验
- [x] `SkillsService` — `service.rs::SkillsService` 提供 `snapshot()` / `render_catalog()` / `full_catalog_size()`
- [x] 系统内置 skill 安装 — `system.rs::install_system_skills()` + `assets/` 目录含内置 skill 定义
- [x] `SkillTool` 注册到 agent — `crates/yi-agent-tools/src/skill_tool.rs` 实现 `Tool` trait；注册点：`yi-agent-runtime/src/bootstrap.rs:114`（TUI / headless）、`crates/yi-agent/src/main.rs`（daemon worker / TUI 根工具）
- [x] 系统提示词注入 skill catalog — `yi-agent-runtime/src/bootstrap.rs::SkillsCatalogHandle::current_system_prompt()` 渲染 catalog（`build_catalog_handle` + `resolve_catalog_budget_policy`），仍按 `--skills-catalog-budget` 截断注入；验证：`cargo test -p yi-agent-runtime --lib catalog_handle_`
- [x] Skills catalog 热重载 — `yi-agent-runtime/src/bootstrap.rs::SkillsCatalogHandle::current_system_prompt()` 每条消息/每轮/每任务重扫；验证：`cargo test -p yi-agent-runtime --lib catalog_handle_`
- [x] 内置 `mcp-setup` skill — 指导模型在用户说「帮我加一个 MCP」时用 `mcp_reload` 工具而不是手写 JSON；正文覆盖四种 action、stdio/http（**没有 sse**）、命名规则、`${VAR}` 校验、生效时机（下一条消息）、探测失败四类对症（超时/401/命令不存在/连不上）、排查「工具没出现」，并明确**只有项目级配置**、不要替用户关全局开关。资产：`crates/yi-agent-skills/src/assets/mcp-setup/SKILL.md`；判据：`cargo test -p yi-agent-skills --lib installs_to_empty_dir`
- [x] 项目级 `report-to-user` skill 随仓库分发 — `.yi-agent/skills/report-to-user/SKILL.md`，约束面向用户的汇报方式：默认按「问题 → 怎么办 → 收益」三段、结论先出，默认不写路径/函数名/行号/commit/diff/工具流水（方案 A：极简，追问才下钻），并保留影响面、风险、待拍板项、代价、未做到的部分；用户明确要技术细节、审代码、复现步骤或细节本身构成决策依据时才展开。带反模式清单与三组「流水账 vs 高管汇报」改写对照。判据：真实 `SkillsService` 以 `SkillScope::Project` 发现并渲染该条目（name/description/body 均加载，description 613 字节 < 1024 上限）；`git check-ignore --no-index -v .yi-agent/skills/report-to-user/SKILL.md` 无输出
- [x] 内置 `superpowers-kanban` skill — 看板 CLI 已并入主二进制（命令面 `yi-agent kanban <verb>`），不再有独立二进制；该 skill 由 `yi-agent-skills` 在 dev 与 release 下统一释放（不区分构建类型），教模型正确调用全部 17 个看板动词并保持数据路径、环境变量与状态枚举名不变。资产：`crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`；判据：`cargo test -p yi-agent-skills --lib installs_the_superpowers_kanban_skill`
- [x] 收紧 6 个仓库自有 skill 的 catalog 摘要 — 仅改 YAML frontmatter `description`（正文不动）：`.yi-agent/skills/{releasing,report-to-user,ui-screenshot}/SKILL.md` 与 `crates/yi-agent-skills/src/assets/{superpowers-kanban,git-diff-review,mcp-setup}/SKILL.md`，每条 <= 260 字符并保留核心触发词与适用边界（releasing 182 / report-to-user 238 / ui-screenshot 150 / superpowers-kanban 235 / git-diff-review 158 / mcp-setup 142）。判据：`cargo nextest run --all-features -p yi-agent-skills` → 44 passed — [设计](../superpowers/specs/2026-12-19-system-prompt-simplification-design.md) §3.4 **注（2026-12-27）**：6 个里的 `git-diff-review` 已随 sidebar Git Diff 一并退休（提交 `1fbb96e37`；`RETIRED_SYSTEM_SKILLS` 见 `crates/yi-agent-skills/src/system.rs:11`，升级时自动清理旧安装目录），其余 5 个仍在。

- [-] 内置 `git-diff-review` skill 随 sidebar Git Diff 一并退休（2026-12-27，remove-sidebar-git-diff）— 删除 `crates/yi-agent-skills/src/assets/git-diff-review/SKILL.md`（`assets/` 现剩 mcp-setup / skill-creator / skill-installer / superpowers-kanban 4 个）；`install_system_skills` 清理 `RETIRED_SYSTEM_SKILLS = &["git-diff-review"]` 的陈旧安装目录（`crates/yi-agent-skills/src/system.rs:11`），不清用户 skill。提交 `1fbb96e37`。判据：`ls yi-agent-rs/crates/yi-agent-skills/src/assets/` 无 git-diff-review；`grep -n "RETIRED_SYSTEM_SKILLS" yi-agent-rs/crates/yi-agent-skills/src/system.rs`；`cd yi-agent-rs && just test-crate yi-agent-skills` — [设计](../superpowers/specs/2026-12-27-remove-sidebar-git-diff-design.md)、[计划](../superpowers/plans/2026-12-27-remove-sidebar-git-diff.md)

## Windows 平台优化：BOM/CRLF `SKILL.md` 加载（spec 2026-12-27-windows-optimization-design Task 4）

设计见 [Windows 平台全面优化设计](../superpowers/specs/2026-12-27-windows-optimization-design.md) 模块 B.3.2，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-optimization.md)。

- [x] **frontmatter 解析前剥离 UTF-8 BOM 与 CRLF** — `src/loader.rs:55` 先在 `split_frontmatter` 入口 `strip_prefix('\u{FEFF}')` 并归一 `\r\n` → `\n`，再解析 YAML；BOM+CRLF 的 `SKILL.md` 能正常发现与加载。判据：`cargo test -p yi-agent-skills --lib`（含读取 `\u{FEFF}---\r\n...` 的 loader 用例）
