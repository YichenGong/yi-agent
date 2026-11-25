# 移除插件平台设计

日期：2026-11-25
状态：待实施
范围：彻底删除自建插件平台；`superpowers-kanban` 保留为独立 workspace，本次不做内建集成。

## 1. 目标

删除本仓库自建的「插件平台」这一整层设计——包括发布签名、信任根、安装/激活/回滚、
配额域、受管进程、插件容器视图、插件契约门禁。删除后仓库不再有任何「插件」这一
产品概念。

`superpowers-kanban`（看板）**不在删除范围内**，但也不在本次改造范围内：它保持
独立 workspace 与独立 CLI 二进制，位置暂不迁移。看板内建进主系统是后续独立任务。

明确不做：

- 不迁移看板目录、不做看板 UI 内嵌。
- 不重构与插件无关的既有设计。
- 不保留任何「插件」概念的兼容层、预留字段或 feature flag。

## 2. 关键约束（实测确认）

这三条是硬约束，违反会导致编译失败或删除真机数据判据：

### 2.1 `ToolSource::Plugin` 不是插件专属

`yi-agent-rs/crates/yi-agent-core/src/tool.rs:85` 的 `ToolSource::Plugin` 被系统内建
工具使用：`theme_tool.rs:125`、`lead_memory.rs:133`、`lead.rs:357`、
`tools/src/skill_tool.rs:63`、`runtime/src/side_conversation/policy.rs:92`。

处理：它不是插件平台的一部分，删了会连带破坏组长/主题/技能工具。这一层**保留**，
但语义上是「非内置来源」。为避免残留插件语汇，重命名为 `ToolSource::Extension`，
同时 `SkillSource::Managed { plugin, version }` 的 `plugin` 字段重命名为 `provider`，
`ManagedRoot.plugin` 同步改名。这是纯改名，无行为变化。

### 2.2 通用契约夹具被通用代码 `include_str!`

以下引用**不是**插件专属，是通用设施与看板共享的契约，删 `plugins/contracts` 会
编译失败：

| 契约 | 通用消费方 | 看板消费方 |
|---|---|---|
| `ipc-protocol.json` | `store/src/ipc/protocol.rs:1143` | `kanban-ipc/src/wire.rs:144` |
| `daemon-socket.json` | `lifecycle/tests/daemon_socket_contract.rs:11` | `kanban-ipc/tests/daemon_socket_contract.rs:13` |
| `driver-protocol.json` | `app-server/src/session_driver.rs:1112` | `kanban-runner/src/driver_observation.rs:267`、`service.rs:5992` |
| `plugin-socket.json` | `supervisors/src/manifest.rs:350`（运行时读） | `kanban-ipc/src/socket.rs:114` |
| `host-v1.json` | `supervisors/src/managed.rs:917`（运行时读） | — |
| `manifest-v1.json` | 插件 crate 测试 | — |
| `root-v1.json` | 插件 RPC/CLI 测试 | — |
| `lifecycle-v1.schema.json` | 插件 crate | `kanban-runner/src/drain.rs:305` |

处理：把**通用**的四个（`ipc-protocol`、`daemon-socket`、`driver-protocol`、
`lifecycle-v1`）迁到 `yi-agent-rs/contracts/fixtures/`，两侧一起改路径；
插件专属的（`plugin-socket`、`host-v1`、`manifest-v1`、`root-v1`、`root-v1`、
`bridge-v1`、`release-v1`）随插件平台删除，其测试一并删除。

看板自己的 `plugin.json` / `superpowers-kanban.toml` / `contract/managed-v1.json`
随看板保留不动。

### 2.3 `plugin_worktree::NAMESPACE = "kanban"` 是真机数据判据

`app-server/src/plugin_worktree.rs:48` 的常量服务于侧栏「幽灵组长过滤」与 worktree
回收，真机上已有 9 例脏数据只靠这条路径判据识别。删除它等于丢判据。

处理：模块保留，去掉插件语汇：`plugin_worktree.rs` → `driver_worktree.rs`，
文档注释改为「会话驱动划出的隔离 worktree 命名空间」。`NAMESPACE = "kanban"` 的值
**不变**（值是与现存 worktree/分支名共享的契约，改了会漏删）。

## 3. 设计

### 3.1 分层删除顺序

严格按顺序，每步结束都要能编译：

```
P0 解耦 → P1 后端 → P2 桌面 → P3 资产与门禁 → P4 文档与收尾
```

P0 必须先做，否则后续任何一步 `cargo build` 都会因为 `include_str!` 找不到文件而挂。

### 3.2 P0：解耦

1. 新建 `yi-agent-rs/contracts/fixtures/`，移入 4 个通用契约 JSON。
2. 改 4 处 `include_str!` + 3 处运行时读取的路径（上表通用列全部）。
3. `plugin_worktree.rs` 改名 `driver_worktree.rs`，调用点同步（`thread_store.rs:212,4571`）。
4. 看板侧 `kanban-ipc` 的 2 处 `include_str!` 路径同步改到新位置。
5. 验证：`cargo build --workspace && cd plugins/superpowers-kanban && cargo test -p superpowers-kanban-ipc`。

### 3.3 P1：删后端

整体删除：

- `crates/yi-agent-plugins/`（整个 crate，14466 行）
- `app-server/src/plugin_manager/`（1918 行）
- `app-server/src/rpc/plugin_management.rs`（1245 行）、`app-server/src/rpc/plugin.rs`（680 行）
- `app-server/src/plugin_gate.rs`（167 行）
- `cli/src/plugins_cmd.rs`（1001 行）+ `main.rs:12,206` 的 `mod` 与分发
- `store/src/ipc/plugin_socket.rs`（385 行）
- `supervisors` 的插件安装/激活执行层：`install.rs`、`uninstall.rs`、`adopt.rs`、`pending.rs`
  中插件部分，`managed.rs` 的 `ReleaseId/OwnerGuard` 装配

逐点改造（不能整文件删）：

| 位置 | 改法 |
|---|---|
| `store/src/ipc/protocol.rs:395-417,638` | 删 `PluginQuery`/`PluginMaintenance` 变体与透传 |
| `store/src/ipc/error.rs:20-25` | 删 `PluginUnavailable/Timeout/Refused` |
| `store/src/ipc/daemon.rs:376,1489,1832-1836` | 删插件分流与维护屏障 |
| `store/src/ipc/managed.rs:27,98,135,235` | 删维护屏障与 `parse_plugin` |
| `app-server/src/session.rs:173` | 删 `turn_permit` 字段 |
| `app-server/src/thread_store.rs:153,206-212` | `plugin_bindings` 字段删除；worktree 判据改指 `driver_worktree` |
| `app-server/src/rpc/plugin.rs` 之外的 `plugin_*` 错误码 `protocol.rs:161-195` | 删插件错误族 |
| `runtime/src/supervise.rs:30-45,222,242` | 删 `WantedPlugins` 与 socket 注册 |
| `app-server/src/server/turn/{start.rs:95,mod.rs:94}` | 删准入（`None` 分支统一） |

**`session_driver` 保留。** 它是通用会话驱动框架（不知道自己驱动什么），删了会丢
「按声明驱动会话」的能力，而看板内建后仍需要它。只删其中的插件来源：
`driver_plugins()` 改读宿主内建驱动声明（P1 阶段先返回空表 + 保留日志），
`GrantGate`（`plugin_manager/mod.rs:383`）删除，`DriverGate` 改为无条件放行。

### 3.4 P2：删桌面端

整体删除：

- `desktop/src-tauri/src/plugin_host/`（3539 行，10 个文件）
- `desktop/src-tauri/tests/plugin_host_runtime.rs`、`plugin_probe.rs`
- `desktop/src/components/{PluginView,PluginCatalog,SettingsPluginsTab}.tsx` 及其测试
- `desktop/src/hooks/{usePlugins,usePluginDemand}.ts*`
- `desktop/src/lib/pluginHost/`、`pluginDemand*.ts`、`pluginSettings.ts` 及其测试

逐点改造：

| 位置 | 改法 |
|---|---|
| `desktop/src-tauri/Cargo.toml:22,65` | 删 `plugin-probe` feature、`yi-agent-plugins` 依赖 |
| `desktop/src-tauri/src/lib.rs:8,16,50-56,76,87,112-113,122-126,153` | 删 mod、probe 分支、state、命令注册、protocol 注册 |
| `desktop/src-tauri/src/bridge.rs` 的 `plugin_host_identity`/`plugin_bind_host` | 删 |
| `desktop/src/App.tsx:101,133,832,3796` | 删 import、hook、视图分支 |
| `desktop/src/components/SettingsDialog.tsx:13,425` | 删插件 tab；`SettingsPluginsTab` props 一并删 |
| `desktop/src/lib/routes.ts:47-48` | 删 `pluginSettingsRead/Write` |
| `desktop/src/index.css` | 删插件视图样式块 |
| `desktop/package.json:15` | 删 `probe:plugin` 脚本 |

保留 `tauri-plugin-shell/opener/dialog`——那是 Tauri 官方插件，与本平台无关。

### 3.5 P3：删资产与门禁

- `plugins/contracts/`（迁移后剩余部分）、`plugins/sdk/`、`plugins/fixtures/`
- `scripts/plugins/`（27 个文件）
- justfile：9 个 `plugin-*` recipe；`ci:` 依赖去掉 `plugin-release-check`，
  并同步改正 CLAUDE.md 里「22 道门禁」这一行的描述（该数字已与实际 `ci:` 依赖数不符，
  以 `justfile` 的 `ci:` 行为准）
- `scripts/test_check_plugin_release.sh` 删除。它守的是「插件 tag 与主程序 tag 分开」，
  插件形态取消后这条规则不存在。若后续仍要独立发看板，新门禁另立 `kanban-release-check`
- `.github/workflows/ci.yml:62-153` 整个 `plugins` job
- `desktop/scripts/plugins/probe.mjs`（如存在）
- `scripts/rebuild.sh` 的 `plugin` 子命令与 `build_plugin`
- `.config/nextest.toml:75` 去掉 `yi-agent::plugins_maintenance_daemon`

**不删** `plugins/superpowers-kanban/`。它自己的 workspace、CLI、UI、skills 全部保留。
`just plugin-workspace-check` / `plugin-ui-check` 是看板的门禁，改名保留为
`kanban-workspace-check` / `kanban-ui-check`，继续进 CI（保证看板不被改坏）。

### 3.6 P4：文档与收尾

- 删 `docs/project-management/yi-agent-plugins.md`，更新 `README.md` 模块索引与计数
- `docs/project-management/superpowers-kanban.md` 改写：删掉「插件形态」描述，
  标注当前为独立 workspace、待内建
- bug-list 中插件相关条目结案
- 测试计数基线 `.test-count-baseline` 里 118 条 plugin 条目随测试删除一并清理
- 历史文档（`docs/superpowers/plans/2026-11-02-*` 等）**不改**：那是历史记录

## 4. 验证

每阶段：

```
P0: cargo build --workspace; cd plugins/superpowers-kanban && cargo test -p superpowers-kanban-ipc
P1: cargo build --workspace; cargo test -p yi-agent-store -p yi-agent-app-server -p yi-agent-supervisors
P2: cd desktop && npm run build && npx tsc --noEmit && npx vitest run
    cd desktop/src-tauri && cargo build
P3: just ci
P4: just ci
```

验收 grep（应无命中，历史文档除外）：

```
grep -rn "yi_agent_plugins\|yi-agent-plugins" yi-agent-rs desktop/src desktop/src-tauri/src
grep -rn "plugin_host\|PluginView\|SettingsPluginsTab" desktop/src
grep -rni "plugin" yi-agent-rs/crates --include=*.rs | grep -v "tauri-plugin\|ToolSource\|driver_worktree"
```

## 5. 风险

| 风险 | 缓解 |
|---|---|
| P0 漏改路径导致 P1 无法编译 | P0 单独提交，先跑全 workspace build |
| `session_driver` 改动破坏看板驱动 | P1 保留框架不动，仅摘来源；看板 daemon 走自己的 socket |
| 测试基线门禁失败 | 同步删基线条目，`just test-count-check` 单独验证 |
| 真机 worktree 漏删 | `NAMESPACE="kanban"` 值不变，只改文件名与注释 |
| 看板门禁被误删 | 改名为 `kanban-*` 并保留在 CI |
