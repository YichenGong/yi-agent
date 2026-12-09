# 推理速度可视化侧栏（实验功能）设计

- **日期**：2026-12-09
- **状态**：待评审
- **实验开关**：`inference_telemetry`（`yi-agent-flags`，默认关闭，`release` 构建 fail-closed，仅 `dev` 构建可在「设置 → 实验功能」开启）

---

## 1. 背景与目标

在芯片推理场景下，模型生成速度极快，但当前桌面端写代码时的界面观感存在两个盲区：

1. **隐形解码耗时**：写代码期间，模型很大一部分输出是在流式生成 `edit` / `write` 工具调用的参数 JSON。`yi-agent-core` 底层会持续产出 `AgentEvent::DecodeDelta` 与 `AgentEvent::EstimatedPrefill`，但 `yi-agent-app-server` 目前将其丢弃。用户只能在主聊天区等待整个文件参数生成完毕才看到工具卡片，观感上像“卡住没动”。
2. **推理耗时与工具耗时混杂**：写代码是“大模型高速推理”与“本地工具执行（读文件、改代码、跑测试）”交替的过程。缺乏阶段拆解时，本地编译/测试的几秒耗时会被误当成模型慢。

本设计的目标是在**不影响正式版、不污染主聊天流性能**的前提下，作为实验功能提供一套前后端精确遥测 + 侧栏可视化能力：

- **数据真实可核查**：服务端单调时钟精确记录每次模型调用的 `TTFT`、`decode_ms`、真实 `input_tokens` / `output_tokens` 及工具执行耗时，严格分离推理与本地工具时间。
- **把“快”变成肉眼可见**：释放 `DecodeDelta` 流式信号，配合流式解转义，在侧栏形成高速代码/Token 瀑布与实时 `tok/s` 遥测仪。
- **日常克制 + 一键演示态**：默认融进现有右侧 `ThreadDetailPanel` 的新 Tab（附状态栏极简 `tok/s` 徽章），点击「演示模式」一键临时扩宽并放大核心视觉，适用于芯片演示与客户汇报。

### 非目标

- **不持久化遥测数据**：遥测流与瀑布只驻留内存，不写入 `.jsonl` / SQLite / 本地缓存，不影响历史回放、手机端冷开与内存淘汰策略。
- **不进入正式发布版**：由 `yi-agent-flags` 严格门控，`release` 构建恒关且零额外网络帧。
- **不做多端逐帧同步**：不把滑动窗口速率计算搬到服务端，也不在已有 `item/delta` 帧上附加时间戳字段。

---

## 2. 实验开关门控

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 注册新开关：

- 常量：`pub const INFERENCE_TELEMETRY_FLAG: &str = "inference_telemetry";`
- 默认值：`default: false`
- 过期日：`expires_on: "2027-06-30"`
- 说明：`推理速度可视化：服务端精确采集 TTFT/解码耗时并转发流式代码解码，在右侧栏提供实时 tok/s 遥测仪与演示模式`

行为契约：

- **`release` 构建**：`yi_agent_flags::is_enabled(INFERENCE_TELEMETRY_FLAG)` 恒为 `false`；设置页不显示「实验功能」Tab；服务端不发出任何 `thread/inference/*` 通知；前端不渲染「推理」Tab 与状态栏 `tok/s` 徽章。
- **`dev` 构建**：默认关闭。用户在「设置 → 实验功能」切换后立即生效：
  - 前端 `App.tsx` 的 `flagsCall` 在 `flags/set` 后重读 `flags/list` 回灌 `inferenceTelemetryEnabled` 权威状态（与 `lead_agent` 同口径）。
  - 开关关闭时，前端立即清空内存遥测状态；若右侧栏正停留在「推理」Tab，自动切回默认 Tab。
  - 服务端在 `translate.rs` 每次处理事件前按开关快照或 gate 闭包判定，关闭时零序列化与广播开销。

---

## 3. 后端精确遥测与协议

### 3.1 `yi-agent-core` 采点

在 `yi-agent-core/src/agent.rs` 中，为单次 LLM 流式调用与工具执行补充纯观测事件（全部基于 `std::time::Instant::now()` 单调时钟）：

```rust
AgentEvent::InferenceCallStarted {
    call_seq: u32,       // 本 turn 内自增（从 1 开始），用于关联同一次调用与重试
    model: String,
    prefill_est: u32,    // 复用现有 prefill_estimate
}

AgentEvent::InferenceCallCompleted {
    call_seq: u32,
    model: String,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    ttft_ms: Option<u64>, // 首片输出（TextDelta/ReasoningDelta/ToolUseDelta 任一）到达相对请求发出的毫秒数；无输出片时为 None
    decode_ms: u64,       // 流结束相对首片到达的毫秒数；无输出片时为 0
    total_ms: u64,        // 流结束相对请求发出的毫秒数
    aborted: bool,        // 取消、出错或重试中断时为 true
}

AgentEvent::ToolCallTiming {
    id: String,           // 对应 ToolCall.id
    name: String,
    duration_ms: u64,     // 工具实际执行耗时（不含人工审批等待时间）
}
```

**采点口径约定**：

- `t_start` 记在 `provider.call_stream(req)` 发起之前紧邻处；若发生 `ProviderRetry`，前一次以 `aborted: true` 收尾，重试递增 `call_seq` 重新计时。
- `t_first` 记在 `accumulate_provider_stream` 首次收到 `TextDelta`、`ReasoningDelta` 或 `ToolUseDelta` 任一非空分片时（原子/单线程闭包内 `Option<Instant>` 首次写入）。
- `t_end` 记在 `accumulate_provider_stream` 返回时；`decode_ms = t_first.map(|f| t_end.saturating_duration_since(f).as_millis() as u64).unwrap_or(0)`。
- `ToolCallTiming.duration_ms` 记在 `tool.call_stream(...)` 开始到返回之间，**不包含人工权限审批等待时间**，确保只度量本地工具真实执行耗时。

### 3.2 `yi-agent-app-server` 通知协议

在 `yi-agent-app-server/src/protocol.rs` 的 `Notification` 枚举新增 4 条通知（经 `ts-rs` 自动生成到 `desktop/src/lib/generated/`，`u64` / `i64` 按项目既有口径标注 `#[ts(type = "number")]`）：

1. **`thread/inference/started`**
   `{ thread_id, call_seq, model, prefill_est }`
2. **`thread/inference/decodeDelta`**
   `{ thread_id, call_seq, text }`
   仅转发 `AgentEvent::DecodeDelta(text)`（即工具参数流）。正文与思考流复用现有的 `item/delta` 与 `thread/reasoningDelta`，**不重复发送**。
3. **`thread/inference/completed`**
   `{ thread_id, call_seq, model, input_tokens?, output_tokens?, ttft_ms?, decode_ms, total_ms, aborted }`
4. **`thread/inference/toolTiming`**
   `{ thread_id, call_id, name, duration_ms }`

**投递与门控规则**：

- 4 条通知均属于当前会话的 `Delivery::Thread(thread_id)`，**不进入历史持久化、不参与 `replay_history`、不写入 `.partial.json`**。
- `translate.rs` 持有只读 gate 闭包 `Arc<dyn Fn() -> bool + Send + Sync>`（默认绑定 `yi_agent_flags::is_enabled(INFERENCE_TELEMETRY_FLAG)`，单测可注入固定值）。当 gate 为 `false` 时，以上 4 类事件与 `DecodeDelta` 全部直接忽略，协议层行为与改动前逐字节一致。

---

## 4. 前端遥测引擎与瀑布解转义

### 4.1 独立状态模块：`InferenceTelemetryStore`

新建纯逻辑模块 `desktop/src/lib/inferenceTelemetry.ts`（零 React 依赖，可独立单测），按 `threadId` 维护会话级内存遥测态，与 `Session` / `ChatView` 完全解耦：

- **当前阶段**：`phase: "idle" | "prefill" | "decode" | "tool"`
- **实时滑动速率**：
  - 维护最近 `500ms` 窗口内的到达分片（来自 `item/delta`、`thread/reasoningDelta`、`thread/inference/decodeDelta`），按字符到 token 启发式换算（英文/代码约 4 chars/tok，CJK 约 1.5 chars/tok）给出流式期间的瞬时 `liveTokPerSec`。
  - 流式每收到分片只做轻量累加，UI 订阅通过 `requestAnimationFrame` 合帧刷新（最多 60fps），不因高频 delta 触发主聊天区重渲染。
- **权威结算与聚合**：
  - 收到 `thread/inference/completed` 且 `!aborted`：
    - 若 `output_tokens != null && decode_ms > 0`，计算精确 `exactTokPerSec = output_tokens / (decode_ms / 1000)`，立刻锁定当前读数并记入调用记录。
    - 若 `output_tokens == null`，标记 `estimated: true`，UI 显示 `~est` 提示而不伪造精确值。
    - 若 `decode_ms === 0` 或 `output_tokens === 0`，速率记为 `null`（UI 显示 `--`，禁止出现 `Infinity` / `NaN`）。
  - 本轮纯推理均速：`sum(valid.output_tokens) / (sum(valid.decode_ms) / 1000)`，严格排除 `aborted` 调用与本地工具耗时。
  - 三段耗时汇总（当前 turn）：
    - `prefillMs`：各非中止调用 `ttft_ms` 之和
    - `decodeMs`：各非中止调用 `decode_ms` 之和
    - `toolMs`：本 turn 内 `toolTiming.duration_ms` 之和
- **固定上限环形缓冲**（防内存膨胀）：
  - 波形采样点：最多 `60` 点（每 500ms 采一次，覆盖最近 30s，含结算点标记）
  - 调用记录：最多 `50` 条
  - 瀑布行缓冲：最多 `120` 行 / `16 KiB`

### 4.2 流式 JSON 代码解转义：`decodeStreamFormatter.ts`

新建纯函数状态机 `desktop/src/lib/decodeStreamFormatter.ts`，专用于把 `DecodeDelta`（工具参数 JSON 分片）实时转成可读代码行：

- 跨分片维护极简转义状态（`pendingBackslash: boolean`），实时把 `\n` → 换行、`\t` → 两个空格、`\"` → `"`、`\\` → `\`，避免满屏转义符。
- 每条瀑布条目带通道标签：`decode`（工具代码流）、`reasoning`（思考流）、`text`（回复流），UI 用左侧 2px 语义色线区分。

### 4.3 通知接入

在 `desktop/src/hooks/useNotificationRouter.ts` 中：

- 仅当 `inferenceTelemetryEnabled` 为 `true` 时，将 `turn/started`、`turn/completed`、`item/delta`、`thread/reasoningDelta` 以及新增的 4 条 `thread/inference/*` 同步喂给 `InferenceTelemetryStore`。
- `turn/started` 重置当前 turn 的三段耗时与本轮聚合，但保留历史波形尾巴以维持视觉连续性。
- 开关关闭时，路由直接跳过遥测写入。

---

## 5. UI 呈现与交互

### 5.1 入口与门控

1. **状态栏（`StatusBar.tsx`）**：仅在 `inferenceTelemetryEnabled` 为 `true` 时，在右侧状态区增加极简实时 `tok/s` 徽章（复用 `RollingNumber`）：
   - 运行中显示当前速率（如 `184 tok/s`）与小脉冲点；空闲时显示最近一次结算均速（如 `176 tok/s`），无数据时显示 `--`。
   - 点击直接打开 `ThreadDetailPanel` 并切换到「推理」Tab。
2. **右侧详情栏（`ThreadDetailPanel.tsx`）**：`Tab` 联合类型扩展为 `"subagents" | "diff" | "processes" | "inference"`；仅在 `inferenceTelemetryEnabled` 为 `true` 时渲染「推理」Tab 按钮。

### 5.2 新组件：`InferencePanel.tsx`

采用**日常克制态**与**一键演示态**双布局，共用同一份 `InferenceTelemetryStore` 快照：

#### 日常克制态（默认使用用户原有侧栏宽度）

1. **顶栏**：当前模型名 + 阶段徽章（`Prefill` / `Decode` / `Tool` / `Idle`）+ 「演示模式」切换按钮。
2. **核心读数区**：大号 `RollingNumber` 展示实时/结算 `tok/s`；下方一行紧凑元信息：`TTFT`、`输出 tokens`、`纯推理耗时`（缺失精确 token 时显示 `~est`）。
3. **波形与三段耗时条**：
   - 紧凑 SVG 实时折线图（高度约 64px），无多余网格线。
   - `Prefill / Decode / Tool` 三色占比条 + 毫秒标签，直观体现推理耗时与本地工具耗时的差异。
4. **高速代码/Token 瀑布**：等宽字体紧凑监视窗，自动贴底、左侧细色线区分通道（代码参数 / 思考 / 回复），内容经流式解转义后高速滚动。

#### 一键演示态

- 点击顶栏「演示模式」按钮后：
  - `ThreadDetailPanel` 临时扩宽到演示宽度（桌面端默认 `520px`，受视口上限约束），**不写入 `savePanelWidth`**；退出演示模式或切走 Tab 时精确恢复用户的日常宽度。
  - `tok/s` 升级为超大主视觉读数，并排展示 `Peak tok/s` 与 `TTFT` 读数。
  - SVG 波形图加高（约 120px），并在单次调用结算处标注精确速率点。
  - 高速代码瀑布占满剩余纵向空间，新到达行带短暂高亮淡出，最大化写代码时的实时吞吐视觉冲击。
- 手机端抽屉宽度由媒体查询控制，演示模式只放大内部排版，不做桌面宽度的临时扩宽。

---

## 6. 边界情况与兼容性

| 场景 | 处理方式 |
|---|---|
| `release` 正式构建 | `yi-agent-flags` fail-closed；后端零推送，前端零入口，对正式版无任何行为变化 |
| 老版 sidecar / 远端宿主不支持新通知 | 不报错；未收到 `thread/inference/*` 时仅以空闲/降级态展示 |
| Provider 未回传 `output_tokens` | 不伪造精确 `tok/s`，标注 `~est` 并在 tooltip 说明原因 |
| `decode_ms === 0` 或空输出 | 速率显示 `--`，禁止 `Infinity` / `NaN` |
| Turn 中途取消、出错或 `ProviderRetry` | 当前调用标 `aborted: true`，不计入纯推理均速；重试递增 `call_seq`，波形自然断层 |
| 运行中途关闭实验开关 | 后端立刻停发；前端清空内存遥测并若当前在「推理」Tab 则切回默认 Tab |
| 多会话切换 | 按 `threadId` 独立存储，切换会话即时展示对应会话的遥测快照 |
| 演示模式下拖拽或退出 | 临时宽度不覆盖 `localStorage` 中持久化的日常宽度，退出即还原 |

---

## 7. 测试与验收计划

### 7.1 Rust 侧

- `yi-agent-flags`：`inference_telemetry` 注册、默认 `false`、过期日校验。
- `yi-agent-core`：构造受控延迟的 mock provider stream 与 tool 执行，验证 `ttft_ms`、`decode_ms`、`ToolCallTiming.duration_ms` 精确分离且重试时 `aborted` 语义正确。
- `yi-agent-app-server`：
  - gate 关闭时 `translate` 对 `InferenceCallStarted` / `DecodeDelta` / `InferenceCallCompleted` / `ToolCallTiming` 产出 0 条通知。
  - gate 开启时产出对应 4 条通知，且不进入持久化与历史回放。
  - `ts-rs` 导出检查通过（`just bindings-check`）。

### 7.2 前端侧

- `inferenceTelemetry.test.ts`：滑动窗口计算、精确结算覆写、`output_tokens` 缺失降级、`decode_ms === 0` 防除零、`aborted` 排除、环形缓冲上限。
- `decodeStreamFormatter.test.ts`：跨分片 `\n` / `\"` / `\t` / `\\` 解转义正确性。
- `InferencePanel.test.tsx` / `ThreadDetailPanel.test.tsx` / `StatusBar.test.tsx`：开关门控显隐、日常态与演示态切换、临时扩宽与退出还原、关闭开关自动切回 Tab。
- 视觉验收：使用 `ui-screenshot` skill 在 headless Chrome 下对日常态与演示态分别截图，核查窄栏/宽栏布局、浅色/深色主题对比度与瀑布滚动表现。
