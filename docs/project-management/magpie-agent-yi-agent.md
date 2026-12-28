# magpie-agent-yi-agent 集成

## 模块说明

把 Yi Agent 作为 Magpie 的一个 **agent 插件** 接入：用户在 Magpie 的 Agents 页
选一个 Magpie 模型，插件就把 Magpie 模型目录写入只读叠加文件
`~/.yi-agent/magpie.models.json`，并通过 `startup` 仅切换 `~/.yi-agent/models.json`
的 `default_model`，让 Yi Agent 经 Magpie 网关访问模型目录里的全部模型，同时保留用户自有模型与 subagent 配置；断开后恢复原配置。同时通过 `agent.library.skills` 接入 Magpie Library 技能同步（`~/.yi-agent/skills`）。

## 范围边界

**做什么：**
- Magpie agent 插件入口（`integrations/magpie-agent-yi-agent/yi-agent.agent.js`）
- npm 包 `@yi-agent/magpie-agent-yi-agent`（`integrations/magpie-agent-yi-agent/package.json` + 打包 `LICENSE`）
- 语法 + 行为 + 配置恢复测试（`integrations/magpie-agent-yi-agent/tests/agent.test.mjs`）
- 路径过滤的 CI（`.github/workflows/magpie-agent-yi-agent.yml`）+ 版本 gating 的 npm 发布

**不做什么：**
- 不进 Magpie 社区市场收录（团队自行发布不自动收录，需另向 magpie-community/plugins 提 PR）
- 不支持 `YI_AGENT_HOME` / `YI_AGENT_SKILLS_DIR` 自定义目录：插件声明的是字面量 `~/.yi-agent/...`，而 Magpie 的 `pluggedPath` 用 `os.Expand` 展开（`internal/agent/plugged.go`），未设置的变量会展开成空串，因此也不能声明 `$YI_AGENT_HOME/...`（未设置时会写到 `/magpie.models.json`）

## Features

- [x] Magpie agent 插件入口 — `integrations/magpie-agent-yi-agent/yi-agent.agent.js`：导出 `agent`（`id: "yi-agent"`、`name: "Yi Agent"`、`bin: "yi-agent"`、`dir: "~/.yi-agent"`、`config: "~/.yi-agent/magpie.models.json"`、`startup: { config: "~/.yi-agent/models.json", format: "json", model: "default_model" }`、`prefix: "magpie/"`、`library: { skills: "~/.yi-agent/skills" }`、`website`/`description`/`descriptions`（en/zh）、`icon`（GitHub raw PNG URL，与 `package.json` 的 `magpie.icon` 相同））与 `connect(input)`。`connect` 是纯映射（Magpie agent 运行时 moejs 无 Node API、无 fetch、加载与 connect 各 1 秒）：每个 Magpie 模型映射为 `{name: "magpie/<id>", provider: "openai", api_url: gateway.v1, api_key: gateway.key, model: <id>, api_style, context_length?, reasoning_capabilities?}`；`api_style` 仅在 `native_endpoints` 含 `/v1/responses` 时为 `"responses"` 否则 `"chat"`；`reasoning_capabilities` 仅在 `efforts` 含已知档位时写入对应通道；`context_length` 仅在为有效正整数且 ≤ u32::MAX 时填入。判据：`cd integrations/magpie-agent-yi-agent && node --test tests/agent.test.mjs`（18 passed）
- [x] npm 包声明 — `integrations/magpie-agent-yi-agent/package.json`：`name: "@yi-agent/magpie-agent-yi-agent"`、`version: "0.3.1"`、`homepage`、`magpie.agent: "./yi-agent.agent.js"`、`magpie.name`/`magpie.summary`（en/zh）/`magpie.icon`、`type: module`、`files: [yi-agent.agent.js, README.md, LICENSE]`（与根仓库 `LICENSE` 逐字节一致，匹配 `SEE LICENSE IN LICENSE`）、无 `main`/`exports`（避免 Magpie 把 `connect` 当 provider 入口重复加载）。判据：`node --check integrations/magpie-agent-yi-agent/yi-agent.agent.js` 与 `npm pack --dry-run` 通过
- [x] 配置恢复与同步测试 — `integrations/magpie-agent-yi-agent/tests/agent.test.mjs`：覆盖双文件（`config` + `startup`）写协议模拟（无配置文件、已有用户模型/连接期间新增模型/`subagent_model`/`subagent_role_models`/无关顶层键保留、Yi Agent 内切回自有模型 `Beside` 语义、Magpie 模型增删、重复 `connect()` 确定性、断开恢复）、`native_endpoints` → `api_style`、`efforts` → `reasoning_capabilities`、异常 `context` 元数据、`default_model` 与 `models[].name` 精确一致、`library.skills`/`website`/`descriptions` 元数据、以及 `icon` URL 与打包 `LICENSE` 一致性。判据：`node --test`（18 passed）
- [x] CI 检查脚本 — `scripts/test-magpie-agent-yi-agent.sh`：语法检查（`node --check`）+ 行为测试（`node --test`），缺 Node 时 exit 2（基础设施故障而非假绿）。刻意**不进** `just ci`：GitLab MR 的 `rust:latest` 镜像没有 Node。判据：`bash scripts/test-magpie-agent-yi-agent.sh`（exit 0）、`bash scripts/test_test_magpie_agent_yi_agent.sh`（2 passed，含缺 Node → exit 2）
- [x] 路径过滤的 CI + npm 发布 — `.github/workflows/magpie-agent-yi-agent.yml`：PR 且 `integrations/magpie-agent-yi-agent/**` 变化跑 CI；push 到 `main` 且该目录变化跑 CI 后按版本 gating 发布 npm（已发布版本自动跳过，版本与主包独立）。判据：workflow 存在且 `justfile` 的 `magpie-agent-yi-agent-check` recipe 可本地复用

## 参考

- [Magpie agent 插件接口](https://usemagpie.ai/docs/plugins#agent-plugins)：agent 声明字段、`connect(input)` 的 `gateway`/`model`/`models`/`agent`、moejs 受限运行时、逐 key 备份/恢复
- Yi Agent 模型目录契约：`yi-agent-rs/crates/yi-agent-runtime/src/models.rs`（`ModelEntry` / `ModelCatalog` / `models_path`）
