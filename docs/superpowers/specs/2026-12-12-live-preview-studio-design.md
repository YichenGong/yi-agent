# 实时热重载预览台（实验功能）设计

- **日期**：2026-12-12
- **状态**：待评审
- **实验开关**：`live_preview`（`yi-agent-flags`，默认关闭，`release` 构建 fail-closed，仅 `dev` 构建可在「设置 → 实验功能」开启）

---

## 1. 背景与目标

在对外展示 AI 编写多文件 Web 应用（如交互式网页、Canvas 小游戏）时，如果只展示中间聊天流里的工具卡片与代码 diff，观众很难直观看到“代码如何一步步长出可交互的完整画面”；另一方面，若照搬单文件匀速打字的静态演示脚本，又无法兼容真实 AI 多文件编程的工程现实（跨文件依赖、编译中间态、步数不可预知）。

本设计在**不进入生产、不影响现有主流程**的前提下，作为实验功能在右侧 `ThreadDetailPanel` 新增「实时预览」Tab，为多文件 Web 编程提供一套“真实热重载 + 过程可视化 + 节点倒带回放”的一体化展示台：

- **真实项目热重载**：通过受控 `<iframe>` 直接挂载项目本地 dev server（`http://localhost:<port>` / `http://127.0.0.1:<port>`），完全复用 Vite / Next.js 等工具链自身的 HMR 能力，写完即可直接点击/按键交互。
- **自动探测服务地址**：从当前会话的托管后台进程输出中自动提取本地开发服务器 URL，一键挂载，同时支持手动输入与记忆会话上次地址。
- **多文件过程可视化与节点倒带回放**：AI 每次落盘修改文件时自动记录轻量增量快照，顶部以动态节点胶囊串起时间轴并标注本步改动的文件；支持点击任意历史节点或拖动进度条还原工作区对应文件、触发真实 HMR 回放，并随时一键切回最新（LIVE）状态。
- **视觉完全融入 `yi-agent`**：沿用现有 CSS 语义 token（`bg-surface` / `bg-panel` / `border-line` / `text-fg` / `text-fg-muted` 等），天然适配 light / dark / auto 主题；支持复用 `ThreadDetailPanel` 的临时加宽演示态。

### 非目标

- **不进入正式发布版**：由 `yi-agent-flags` 严格门控，`release` 构建恒关，零额外界面元素与磁盘写入。
- **不做字符级打字回放与内置 JS 打包沙盒**：不内置 Sandpack/esbuild-wasm，也不试图在文件语法未闭合的字符中间态强行渲染；热重载与快照一律以“工具落盘”为粒度。
- **不做预览页内额外的源码编辑器分栏**：编码过程的代码叙事由中间聊天流、顶部改动文件胶囊以及现有的「Git Diff」Tab 协同承接，避免三栏挤压。
- **不依赖或修改用户的 Git 历史**：快照存储于 `~/.yi-agent/` 的独立会话目录，不创建 git commit/stash，不要求项目是 git 仓库。

---

## 2. 实验开关门控

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 注册新开关：

- 常量：`pub const LIVE_PREVIEW_FLAG: &str = "live_preview";`
- 默认值：`default: false`
- 过期日：`expires_on: "2027-06-30"`
- 说明：`实时预览台：在右侧详情栏提供本地 dev server 热重载预览、多文件落盘节点记录与历史快照倒带回放`

行为契约（与 `inference_telemetry` 保持一致）：

- **`release` 构建**：`yi_agent_flags::is_enabled(LIVE_PREVIEW_FLAG)` 恒为 `false`。设置页不显示该实验开关；后端不录制任何快照，不响应 `preview/*` 写操作；前端不渲染「实时预览」Tab。
- **`dev` 构建**：默认关闭。在「设置 → 实验功能」打开后立即生效：
  - 前端 `App.tsx` 通过 `flags/list` 回灌 `livePreviewEnabled` 权威状态。
  - 若开关被关闭时右侧栏正停留在「实时预览」Tab，自动切回默认 Tab；若当前会话正处于历史回放态，关闭开关前自动还原工作区到最新（LIVE）态，避免工作区停留在旧快照。

---

## 3. 后端能力与协议

### 3.1 后台进程 URL 自动探测

在 `yi-agent-app-server` 的托管进程信息（`ProcessInfo`）中新增可选字段：

```rust
/// 从进程 stdout/stderr 缓冲中提取到的本机可访问 HTTP URL（已去重、按最新出现排序）。
/// 仅提取 http://localhost:<port>、http://127.0.0.1:<port> 与 http://0.0.0.0:<port>
/// （后者归一化为 http://localhost:<port>）。
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub detected_urls: Vec<String>,
```

- 提取时机：在 `process/list` 汇总 `ProcessInfo` 时对运行中进程的输出缓冲做一次轻量正则扫描（剥离 ANSI 转义码后匹配），不引入额外后台线程。
- 前端无需高频轮询 `process/read` 即可在预览地址栏下拉列表中直接呈现“检测到 `http://localhost:5173`（来自进程 `dev`）”并支持一键切换。

### 3.2 会话级增量文件快照（Snapshot Store）

为解决“多文件项目可倒带回放且不污染 Git”的需求，在 `yi-agent-app-server` 中引入独立的会话快照模块（仅当 `live_preview` 开启时激活）：

- **存储目录**：`~/.yi-agent/preview-snapshots/<thread_id>/`
  - `manifest.json`：记录本会话追踪的基准目录（workspace root）、已追踪文件集合、步骤列表（`steps`）、当前检出状态（`checkout_step: Option<u32>`，`None` 表示 LIVE 最新态）。
  - `baseline/`：某文件在本会话**首次被工具修改前**的原始副本（若原文件不存在则记为 `null`，还原时删除该文件）。
  - `steps/<step_index>/`：第 `step_index` 步实际变更过的文件内容副本（仅存受影响文件，不复制 `node_modules/` 或未改动文件）。
- **录制触发点**：
  - 当会话中 `write` 或 `edit` 类文件修改工具执行成功并落盘后，若文件路径位于会话工作区内且 `live_preview` 为开：
    1. 若该文件尚未入账，先将其修改前内容归档到 `baseline/`。
    2. 创建新节点 `step = last + 1`，保存落盘后的文件内容、相对路径、时间戳与简短摘要（如 `更新 src/scene/Stadium.ts`）。
    3. 若连续多个文件在同一轮工具批处理（同一 assistant turn）内落盘，可选按“单次文件落盘”或“单轮工具批处理”落点；第一版以**单次落盘为原子记录，并在 UI 侧支持按 turn 分组/高亮**，同时提供“跳过/隐藏报错节点”的轻量标记能力，避免中间编译报错步破坏展示节奏。
- **回放（Checkout）与安全恢复机制**：
  - **进入回放态（`preview/checkout { thread_id, step: K }`）**：
    1. 若当前处于 LIVE 态，先将所有已追踪文件的当前磁盘内容备份为 `live_head/`（保护用户在 LIVE 态可能做过的手工修改）。
    2. 对每个已追踪文件，从 `step K` 向前查找其最近一次快照（若在 `K` 之前尚未出现，则取 `baseline/`；若 `baseline` 为空则删除该文件），写回工作区。
    3. 磁盘文件变动后，项目本地 dev server 自动感知并触发真实 HMR 热重载。
  - **回到最新态（`preview/checkout { thread_id, step: null }`）**：将 `live_head/` 完整写回工作区并清除回放锁定标记。
  - **防丢代码护栏**：
    - 当会话处于回放态时，若用户发出新的一轮对话（`turn/start`），后端**自动先执行一次还原到 LIVE（`live_head/`）**再启动模型执行，确保 AI 永远基于最新代码继续开发，不会在旧快照上覆盖最新成果。
    - 面板切走、窗口关闭或实验开关关闭时，同样可一键或自动恢复 LIVE，UI 上在回放态始终显示醒目的顶部回放条（`正在回放第 K/N 步` + `回到最新` 按钮）。

### 3.3 新增 JSON-RPC 接口与通知

新增 3 个请求与 1 条推送通知（经 `ts-rs` 同步生成 TypeScript 类型到 `desktop/src/lib/generated/`）：

1. **`preview/timeline`**（Request）
   - 入参：`{ thread_id: string }`
   - 返回：`{ steps: PreviewStep[], checkout_step: number | null }`
   - `PreviewStep` 字段：`{ step: number, turn_id: string | null, timestamp_ms: number, files: string[], summary: string, skipped: boolean }`
2. **`preview/checkout`**（Request）
   - 入参：`{ thread_id: string, step: number | null }`（`null` 表示回到 LIVE）
   - 返回：`{ checkout_step: number | null, restored_files: string[] }`
3. **`preview/setStepSkipped`**（Request，用于展示前剔除中途报错节点）
   - 入参：`{ thread_id: string, step: number, skipped: boolean }`
   - 返回：`{ ok: boolean }`
4. **`preview/snapshotAdded`**（Notification，`Delivery::Thread(thread_id)`）
   - 负载：`{ thread_id: string, step: PreviewStep }`
   - 用途：实时追加前端时间轴节点、更新“当前正在/刚刚更新的文件”徽标，并在预览画面右上角触发轻量 `Hot Reload` 提示。

---

## 4. 前端 UI 布局与交互设计

在 `ThreadDetailPanel` 新增 `tab = "preview"`（仅 `livePreviewEnabled === true` 时渲染 Tab 按钮），主体由独立组件 `LivePreviewPanel` 承接，严格使用 `yi-agent` 现有视觉 token（`bg-surface`、`bg-panel`、`bg-raised`、`border-line`、`text-fg`、`text-fg-muted`、`text-fg-subtle`），不引入独立暗黑主题硬编码色值。

### 4.1 布局结构（自上而下）

1. **顶部服务控制栏**
   - **状态指示点**：复刻 `StatusBadge` 语义色——绿色（LIVE 已连接）、琥珀色（正在热重载 / 处于回放态）、灰色（未连接）。
   - **URL 输入框 + 探测下拉**：默认展示自动探测到的 `http://localhost:<port>` 候选项，也允许手输本地端口地址（按会话记住上次 URL）。
   - **快捷操作按钮组**：
     - 手动刷新（重新加载 iframe）
     - 视口宽度预设切换：`自适应` / `桌面 (1024px)` / `平板 (768px)` / `手机 (390px)`
     - 演示加宽切换（复用 `ThreadDetailPanel` 的临时宽屏机制，如 `DEMO_PREVIEW_WIDTH = 640`，受视口安全比例约束，退出即精确还原用户日常栏宽）
     - 在外部浏览器打开（调用 `@tauri-apps/plugin-opener`，作为遇到 `X-Frame-Options` 拦截时的兜底）

2. **播控与动态阶段胶囊条（多文件过程可视化核心）**
   - 仅当当前会话已有录制步骤（`steps.length > 0`）时展开，保持无步骤时的界面简洁。
   - **播控行**：
     - `▶ 自动回放 / ⏸ 暂停` 按钮（按设定间隔依次 checkout 各个未跳过节点，形成连贯的“从 0 长出完整应用”展示效果）
     - 倍速/步进间隔切换（`慢 2.5s` / `中 1.5s` / `快 0.8s`）
     - 进度滑块（拖动即可在 `1..N` 步间切换）与步数计数（如 `4 / 9` 或 `LIVE`）
     - 处于回放态时右侧常驻高亮 `回到 LIVE` 按钮
   - **阶段胶囊条**（横向可滚动）：
     - 每个未跳过步骤渲染为一颗紧凑胶囊（序号 + 简短文件名/标签，如 `1. index.html`、`2. Stadium.ts`、`3. pitch.ts`）。
     - 三态样式使用现有语义色：未到达（弱化灰）、已完成（低饱和边框与微亮底色）、当前选中（主强调色底/边框）。
     - 点击胶囊即调用 `preview/checkout` 切到该步；右键或悬停小按钮可标记“跳过此步”（演示前快速屏蔽编译报错的中间步）。
   - **改动文件活动条**：
     - 显示当前步骤（或 LIVE 最新一步）涉及的所有相对路径文件芯片；点击任意文件芯片可一键切换到右侧栏的「Git Diff」Tab 查看详细改动。

3. **主预览画布区（`<iframe>`）**
   - **有可用 URL 时**：渲染受控 `<iframe src={url} />`，根据视口预设居中缩放或撑满容器；支持直接鼠标点击、触屏与键盘交互（如空格键试玩游戏）。
   - **热重载反馈 Toast**：收到 `preview/snapshotAdded` 或完成一次历史 `checkout` 后，预览区右上角浮现克制的 `Hot Reload` 胶囊（含本次变动文件名，停留约 `700ms` 后平滑淡出），把“文件变更”与“画面刷新”在视觉上锚定在一起。
   - **空态 / 等待态**：尚未检测到本地服务且未手输 URL 时，展示引导空态——列出当前会话正在运行的后台进程（若有）或提示启动本地 dev server，不呈现浏览器原生报错白屏。
   - **切 Tab 保活策略**：同一会话内切换右侧详情栏 Tab（例如从「预览」切到「Git Diff」再切回来）时，保持已选 URL 与时间轴状态；切走期间卸载或隐藏 iframe 需权衡内存与状态丢失——第一版在同会话内通过 CSS 隐藏保活当前 iframe（避免切回时游戏进度重置），切换会话或关闭预览面板时销毁 iframe。

---

## 5. 安全边界与 Tauri CSP 调整

当前 `desktop/src-tauri/tauri.conf.json` 中的 CSP 为 `frame-src 'none'`。为支持内嵌本地 dev server 且不扩大公网攻击面：

1. **严格限定 CSP `frame-src`**：
   - 将 `frame-src 'none'` 调整为：
     `frame-src http://localhost:* http://127.0.0.1:*`
   - 严禁放行 `http:` / `https:` 通配符或任意公网域名。
2. **前端 URL 白名单校验**：
   - 在将 URL 传入 `<iframe src>` 之前，通过纯逻辑校验函数强制验证协议为 `http:` 且主机名为 `localhost` 或 `127.0.0.1`（拒绝 `file:`、`javascript:`、`data:` 及外网域名），非法输入在地址栏给出清晰提示且不渲染 iframe。
3. **隔离主应用权限**：
   - 预览页面运行在独立的 `http://localhost:<port>` 源下，与 Tauri 主窗口跨源隔离，无法访问 Tauri IPC 接口或主应用本地状态。

---

## 6. 错误处理与降级策略

| 场景 | 处理方式 |
|---|---|
| 目标 dev server 设置了 `X-Frame-Options: DENY` 或 `frame-ancestors 'none'` | iframe 无法展示时，顶栏始终提供「在外部浏览器打开」按钮作为零门槛兜底，并在空态/帮助提示中注明本地服务需允许 localhost 嵌入。 |
| AI 中途写出语法错误导致某一步 Vite 报错红屏 | 快照忠实记录，用户可通过胶囊上的「跳过此步」将其移出自动回放序列，展示现场只播放编译通过的干净节点。 |
| 回放过程中用户发新消息给 AI | 后端在 `turn/start` 前自动将工作区恢复到 `live_head/` 并切回 LIVE 态，绝不在旧快照上继续写入导致代码丢失。 |
| 外部进程被关闭或端口变化 | `process/list` 更新后自动刷新探测下拉列表；若当前 URL 对应进程已退出，状态灯转灰并提示重连或切换检测到的新地址。 |
| 实验开关关闭 | 后端自动恢复 LIVE 态（若在回放中）、停止录制；前端卸载预览面板并切回默认 Tab。 |

---

## 7. 测试与验收策略

1. **Rust 单元测试（`yi-agent-flags` / `yi-agent-app-server`）**：
   - `live_preview` flag 注册、默认关闭与过期日断言。
   - `detected_urls` 正则提取（含 ANSI 颜色码清理、`0.0.0.0` 归一化、多地址去重）。
   - 快照录制、多文件增删改的 `baseline` / `steps` 还原、`checkout` 后恢复 `live_head`、以及 `turn/start` 前自动回正 LIVE 的完整状态机单测。
2. **前端单元测试（Vitest）**：
   - URL 白名单校验（放行 `localhost`/`127.0.0.1`，拦截公网与危险协议）。
   - `ThreadDetailPanel` 门控测试：`livePreviewEnabled=false` 时不渲染 Tab；开启时正常切换与演示加宽还原。
   - `LivePreviewPanel` 播控状态机（自动回放步进、跳过节点、切回 LIVE、文件胶囊跳 Git Diff）。
3. **端到端手工验收（现场展示前）**：
   - 在 `dev` 构建打开「设置 → 实验功能 → 实时预览台」，启动一个多文件 Vite Web 小游戏项目。
   - 让 AI 分多轮修改多个文件，确认右侧预览自动识别 `localhost` 地址、每次落盘自动 HMR 刷新并弹出 `Hot Reload` 提示。
   - 完成后直接点击画布交互试玩，再点击历史阶段胶囊和「自动回放」，验证画面逐阶段还原且均可交互；最后点击「回到 LIVE」并关闭开关，确认工作区文件完整无损。
