# 推理速度可视化侧栏（实验功能）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 作为 `yi-agent-flags` 实验功能，打通前后端服务端精确推理遥测（TTFT / Decode / Tool 耗时 + `DecodeDelta` 按需转发），并在桌面端右侧 `ThreadDetailPanel` 提供日常克制 + 一键演示态的实时 `tok/s` 遥测仪与高速代码瀑布。

**Architecture:** Rust 侧在 `yi-agent-flags` 注册 `inference_telemetry` 开关，`yi-agent-core` 用单调时钟 `Instant::now()` 在每次 LLM 流式调用与工具执行边界发出精确遥测事件，`yi-agent-app-server` 仅在开关开启时通过 4 条纯实时通知转发（不落盘、不进历史回放，复用 `ts-rs` 导出 TS 类型）。前端新建纯逻辑 `decodeStreamFormatter` 与 `InferenceTelemetryStore`（独立于 `Session.items`，固定上限环形缓冲 + `requestAnimationFrame` 合帧），在 `StatusBar`、`ThreadDetailPanel` 与新组件 `InferencePanel` 中提供日常态与一键临时扩宽的演示态。

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-core`, `yi-agent-app-server`, `ts-rs`), React 19, TypeScript, Tailwind CSS v4, Vitest, `ui-screenshot` (headless Chrome).

## Global Constraints

- **实验开关门控**：`INFERENCE_TELEMETRY_FLAG = "inference_telemetry"`，`default: false`，`expires_on: "2027-06-30"`；`release` 构建强制 fail-closed，后端零推送、前端零入口。
- **不落盘、不污染主聊天流**：4 条 `thread/inference/*` 通知不进 `.jsonl` / SQLite / `.partial.json` / `replay_history`；前端遥测态独立于 `Session.items` 与 `ChatView` 虚拟窗口。
- **零双倍流量**：`thread/inference/decodeDelta` 只转发 `AgentEvent::DecodeDelta`；正文与思考复用现有 `item/delta` 与 `thread/reasoningDelta`。
- **ts-rs 整数口径**：线协议里的 `u64` / `i64` 显式标注 `#[ts(type = "number")]`，可选字段标注 `#[serde(default, skip_serializing_if = "Option::is_none")]`。
- **提交与分支规范**：严禁在 `main` 直接改代码，必须走独立 worktree 分支；每次提交前 Rust 侧跑 `cargo fmt --all`，最终合入前在 `yi-agent-rs/` 跑 `just ci` 全绿，且同步更新 `docs/project-management/` 对应模块文档。

---

## File Structure

- `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` — 注册 `INFERENCE_TELEMETRY_FLAG` 及单测。
- `yi-agent-rs/crates/yi-agent-core/src/agent.rs` — 新增 `AgentEvent::{InferenceCallStarted, InferenceCallCompleted, ToolCallTiming}` 并在 `run_think_turn` / `accumulate_provider_stream` / 工具执行处精确采点。
- `yi-agent-rs/crates/yi-agent-core/src/managed_run.rs` 与 `yi-agent-rs/crates/yi-agent/src/tui/{app,history}.rs` — 为新增 `AgentEvent` 变体补齐穷尽 match 分支（无行为变化）。
- `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` — 新增 4 条 `Notification` 变体（`InferenceStarted` / `InferenceDecodeDelta` / `InferenceCompleted` / `InferenceToolTiming`），归入 `thread_key` 与 `Delivery::Content`。
- `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` — `Translator` 持有 `inference_telemetry_enabled` gate 闭包，关闭时零输出，开启时翻译 4 类事件与 `DecodeDelta`。
- `desktop/src/lib/generated/` — 运行 `ts-rs` 导出更新的协议 TS 类型。
- `desktop/src/lib/decodeStreamFormatter.ts` + `.test.ts` — 流式 JSON 字符串解转义状态机。
- `desktop/src/lib/inferenceTelemetry.ts` + `.test.ts` — 纯内存 `InferenceTelemetryStore`（滑动窗口速率、精确结算覆写、三段耗时、固定上限环形缓冲）。
- `desktop/src/components/InferencePanel.tsx` + `.test.tsx` — 日常克制态 + 一键演示态面板（核心 `RollingNumber`、SVG 波形图、三段耗时条、高速代码瀑布）。
- `desktop/src/components/StatusBar.tsx` + `.test.tsx` — 实验开关开启时显示极简 `tok/s` 徽章，点击唤出「推理」Tab。
- `desktop/src/components/ThreadDetailPanel.tsx` + `.test.tsx` — 扩展 `Tab` 支持 `"inference"`，演示模式临时扩宽且不覆写 `savePanelWidth`。
- `desktop/src/hooks/useHandshakeRecovery.ts` / `desktop/src/hooks/useNotificationRouter.ts` / `desktop/src/App.tsx` — 读取并实时回灌 `inference_telemetry` 开关、路由实时通知进 `InferenceTelemetryStore`、关闭开关时清空状态并切回默认 Tab。
- `desktop/src/lib/i18n/{zh,en}.ts` — 补充中英文文案。

---

### Task 1: 注册 `inference_telemetry` 实验开关

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Produces: `yi_agent_flags::registry::INFERENCE_TELEMETRY_FLAG: &str = "inference_telemetry"`

- [ ] **Step 1: Write the failing test**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 的 `mod tests` 中新增：

```rust
    #[test]
    fn the_inference_telemetry_flag_is_registered() {
        let def = find(crate::registry::INFERENCE_TELEMETRY_FLAG)
            .expect("inference_telemetry must be registered");
        assert!(
            !def.default,
            "inference_telemetry must default to off: it is dev-only"
        );
        assert!(!def.summary.is_empty());
        assert!(!def.owner.is_empty());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib the_inference_telemetry_flag_is_registered`
Expected: FAIL（`INFERENCE_TELEMETRY_FLAG` 未定义）。

- [ ] **Step 3: Write minimal implementation**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中新增常量与注册条目：

```rust
/// 推理速度可视化遥测开关。dev-only：release 构建下恒关。
pub const INFERENCE_TELEMETRY_FLAG: &str = "inference_telemetry";
```

在 `REGISTRY` 中追加：

```rust
    FlagDef {
        name: INFERENCE_TELEMETRY_FLAG,
        summary: "推理速度可视化：服务端精确采集 TTFT/解码耗时并转发流式代码解码，在右侧栏提供实时 tok/s 遥测仪与演示模式",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS（含 `every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`、`names_are_unique_and_snake_case` 全绿）。

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): register inference_telemetry experimental flag"
```

---

### Task 2: `yi-agent-core` 精确单调时钟采点与事件定义

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/managed_run.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/history.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`（临时加忽略分支保证编译通过，Task 3 正式实现）

**Interfaces:**
- Produces:
  - `AgentEvent::InferenceCallStarted { call_seq: u32, model: String, prefill_est: u32 }`
  - `AgentEvent::InferenceCallCompleted { call_seq: u32, model: String, input_tokens: Option<u64>, output_tokens: Option<u64>, ttft_ms: Option<u64>, decode_ms: u64, total_ms: u64, aborted: bool }`
  - `AgentEvent::ToolCallTiming { id: String, name: String, duration_ms: u64 }`

- [ ] **Step 1: Write the failing test**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `mod tests` 中新增测试，使用延迟的 mock provider stream 与 mock tool 验证采点分离：

```rust
    #[tokio::test]
    async fn inference_call_and_tool_timings_are_measured_independently() {
        // 1. 构造 mock provider：首次调用发出带微小延迟的 TextDelta/ToolUseDelta + Usage(input=120, output=40)，
        //    二次调用发出最终 TextDelta + Usage(input=160, output=20)。
        // 2. 构造 mock tool：sleep(25ms) 后返回 Ok。
        // 3. 收集全部 AgentEvent，断言：
        //    - 收到两次 InferenceCallStarted，call_seq 依次为 1、2 且 prefill_est > 0；
        //    - 收到两次 InferenceCallCompleted，aborted == false，ttft_ms.is_some()，
        //      output_tokens 分别为 Some(40) 与 Some(20)，且首次调用的 total_ms 不包含工具 sleep；
        //    - 收到一次 ToolCallTiming，duration_ms >= 20。
    }
```

（实现时复用 `agent.rs` 测试区已有的 `MockProvider` / `MockTool` 桩结构，确保代码可直接编译运行。）

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib inference_call_and_tool_timings_are_measured_independently`
Expected: FAIL（`AgentEvent::InferenceCallStarted` 等变体未定义）。

- [ ] **Step 3: Write minimal implementation**

1. 在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `pub enum AgentEvent` 新增三个变体：

```rust
    /// 单次 LLM provider 流式调用开始（服务端单调时钟起点）。
    InferenceCallStarted {
        call_seq: u32,
        model: String,
        prefill_est: u32,
    },
    /// 单次 LLM provider 流式调用结束（含真实 TTFT 与纯解码耗时，严格不含工具执行时间）。
    InferenceCallCompleted {
        call_seq: u32,
        model: String,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        ttft_ms: Option<u64>,
        decode_ms: u64,
        total_ms: u64,
        aborted: bool,
    },
    /// 单次工具实际执行耗时（不含权限审批等待时间）。
    ToolCallTiming {
        id: String,
        name: String,
        duration_ms: u64,
    },
```

2. 在 `run_think_turn`（`provider.call_stream` 循环内）：
   - 维护本 turn 的 `call_seq: u32`（每次发起 `call_stream` 前自增，从 1 开始）。
   - 紧邻 `provider.call_stream` 之前记录 `let call_started_at = std::time::Instant::now();`，发出 `AgentEvent::InferenceCallStarted { call_seq, model: config.model.clone(), prefill_est: prefill_estimate }`。
   - 在 `accumulate_provider_stream` 中维护 `first_token_at: Arc<Mutex<Option<std::time::Instant>>>`：首次收到非空 `TextDelta` / `ReasoningDelta` / `ToolUseDelta` 时写入 `Instant::now()`，并随结果返回 `first_token_at`。
   - 正常结束时计算 `ttft_ms`、`decode_ms`、`total_ms`，从 `last_usage` 提取 `input_tokens` / `output_tokens`，发出 `InferenceCallCompleted { ..., aborted: false }`。
   - 若 `call_stream` 失败、流中途出错、触发重试或被 `cancel_token` 取消，在返回或 `continue` 前发出 `InferenceCallCompleted { ..., aborted: true }`。

3. 在工具执行处（`tool.call_stream` 前后）：
   - 审批通过后紧邻 `tool.call_stream` 记录 `let tool_started_at = std::time::Instant::now();`。
   - `tokio::select!` 返回后计算 `let duration_ms = tool_started_at.elapsed().as_millis() as u64;` 并发出 `AgentEvent::ToolCallTiming { id: id.clone(), name: name.clone(), duration_ms }`。

4. 在 `managed_run.rs`、`tui/app.rs`、`tui/history.rs` 与 `translate.rs` 的 `match event` 补齐对这三个新变体的处理（`managed_run.rs` 按固定 `OVERHEAD` 计字节，TUI 与暂时的 `translate.rs` 忽略）。

- [ ] **Step 4: Run test to verify it passes**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib inference_call_and_tool_timings_are_measured_independently && cargo check --workspace --all-targets`
Expected: PASS，整个 workspace 编译无警告。

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs \
        yi-agent-rs/crates/yi-agent-core/src/managed_run.rs \
        yi-agent-rs/crates/yi-agent/src/tui/app.rs \
        yi-agent-rs/crates/yi-agent/src/tui/history.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/translate.rs
git commit -m "feat(core): emit monotonic timing events for inference calls and tool executions"
```

---

### Task 3: `yi-agent-app-server` 协议通知、开关门控与 TS 绑定生成

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（如需显式注入默认 gate）
- Regenerate: `desktop/src/lib/generated/`（经 `ts-rs` 生成）

**Interfaces:**
- Consumes: `yi_agent_flags::registry::INFERENCE_TELEMETRY_FLAG`, Task 2 的 `AgentEvent` 变体
- Produces:
  - `Notification::InferenceStarted` (`"thread/inference/started"`)
  - `Notification::InferenceDecodeDelta` (`"thread/inference/decodeDelta"`)
  - `Notification::InferenceCompleted` (`"thread/inference/completed"`)
  - `Notification::InferenceToolTiming` (`"thread/inference/toolTiming"`)
  - `Translator::with_inference_telemetry_gate(mut self, gate: Arc<dyn Fn() -> bool + Send + Sync>) -> Self`

- [ ] **Step 1: Write the failing tests**

在 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` 的 `mod tests` 中新增两条测试：

```rust
    #[test]
    fn inference_telemetry_gate_off_emits_zero_notifications() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| false));
        assert!(t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "m".into(),
            prefill_est: 500,
        }).is_empty());
        assert!(t.on_event(AgentEvent::DecodeDelta("{\"a\":1}".into())).is_empty());
        assert!(t.on_event(AgentEvent::InferenceCallCompleted {
            call_seq: 1,
            model: "m".into(),
            input_tokens: Some(500),
            output_tokens: Some(80),
            ttft_ms: Some(120),
            decode_ms: 400,
            total_ms: 520,
            aborted: false,
        }).is_empty());
        assert!(t.on_event(AgentEvent::ToolCallTiming {
            id: "c1".into(),
            name: "edit".into(),
            duration_ms: 15,
        }).is_empty());
    }

    #[test]
    fn inference_telemetry_gate_on_forwards_all_four_notifications() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| true));
        let n1 = t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "chip-model".into(),
            prefill_est: 800,
        });
        assert!(matches!(
            n1.as_slice(),
            [Notification::InferenceStarted { call_seq: 1, prefill_est: 800, .. }]
        ));

        let n2 = t.on_event(AgentEvent::DecodeDelta("{\"new_string\":\"fn a()\"}".into()));
        assert!(matches!(
            n2.as_slice(),
            [Notification::InferenceDecodeDelta { call_seq: 1, .. }]
        ));

        let n3 = t.on_event(AgentEvent::InferenceCallCompleted {
            call_seq: 1,
            model: "chip-model".into(),
            input_tokens: Some(800),
            output_tokens: Some(100),
            ttft_ms: Some(90),
            decode_ms: 500,
            total_ms: 590,
            aborted: false,
        });
        assert!(matches!(
            n3.as_slice(),
            [Notification::InferenceCompleted { decode_ms: 500, output_tokens: Some(100), .. }]
        ));

        let n4 = t.on_event(AgentEvent::ToolCallTiming {
            id: "c1".into(),
            name: "edit".into(),
            duration_ms: 18,
        });
        assert!(matches!(
            n4.as_slice(),
            [Notification::InferenceToolTiming { duration_ms: 18, .. }]
        ));
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib inference_telemetry_gate`
Expected: FAIL（新通知与 gate 方法未定义）。

- [ ] **Step 3: Write minimal implementation**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 的 `Notification` 枚举添加 4 个变体：

```rust
    #[serde(rename = "thread/inference/started")]
    InferenceStarted {
        thread_id: String,
        call_seq: u32,
        model: String,
        prefill_est: u32,
    },
    #[serde(rename = "thread/inference/decodeDelta")]
    InferenceDecodeDelta {
        thread_id: String,
        call_seq: u32,
        text: String,
    },
    #[serde(rename = "thread/inference/completed")]
    InferenceCompleted {
        thread_id: String,
        call_seq: u32,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        input_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        output_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        ttft_ms: Option<u64>,
        #[ts(type = "number")]
        decode_ms: u64,
        #[ts(type = "number")]
        total_ms: u64,
        aborted: bool,
    },
    #[serde(rename = "thread/inference/toolTiming")]
    InferenceToolTiming {
        thread_id: String,
        call_id: String,
        name: String,
        #[ts(type = "number")]
        duration_ms: u64,
    },
```

并在 `thread_key(&self)` 中把这 4 个变体归入 `Some(thread_id)`（`delivery()` 默认落入 `Delivery::Content`）。

2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`：
   - `Translator` 新增字段 `inference_telemetry_gate: Arc<dyn Fn() -> bool + Send + Sync>`（默认绑定 `Arc::new(|| yi_agent_flags::is_enabled(yi_agent_flags::registry::INFERENCE_TELEMETRY_FLAG))`）与 `active_call_seq: u32`。
   - 新增 `pub fn with_inference_telemetry_gate(...) -> Self`。
   - 处理 `InferenceCallStarted`（更新 `active_call_seq`）、`DecodeDelta`（带 `active_call_seq`）、`InferenceCallCompleted`、`ToolCallTiming`：先检查 `(self.inference_telemetry_gate)()`，为 `false` 直接 no-op，为 `true` 推入对应 `Notification`。

3. 运行 TS 绑定导出并校验：
   Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib export_bindings && just bindings-check`

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib inference_telemetry_gate && cargo test -p yi-agent-app-server --lib decode_delta`
Expected: PASS（原有默认关闭的 `DecodeDelta` 忽略测试依然绿，新增开/关两条测试均绿）。

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/translate.rs \
        desktop/src/lib/generated/
git commit -m "feat(app-server): add flag-gated inference telemetry notifications and TS bindings"
```

---

### Task 4: 前端流式 JSON 代码解转义状态机 (`decodeStreamFormatter`)

**Files:**
- Create: `desktop/src/lib/decodeStreamFormatter.ts`
- Create: `desktop/src/lib/decodeStreamFormatter.test.ts`

**Interfaces:**
- Produces:
  - `export interface DecodeStreamFormatter { push(chunk: string): string; reset(): void; }`
  - `export function createDecodeStreamFormatter(): DecodeStreamFormatter`

- [ ] **Step 1: Write the failing test**

创建 `desktop/src/lib/decodeStreamFormatter.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { createDecodeStreamFormatter } from "./decodeStreamFormatter";

describe("createDecodeStreamFormatter", () => {
  it("unescapes \\n, \\t, \\\", \\\\ within a single chunk", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push('fn main() {\\n\\tprintln!(\\"hi\\\\n\\");\\n}')).toBe(
      'fn main() {\n  println!("hi\\n");\n}',
    );
  });

  it("handles escape sequences split across chunk boundaries", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push("line1\\")).toBe("line1");
    expect(f.push("nline2\\")).toBe("\nline2");
    expect(f.push('"quoted\\"')).toBe('"quoted"');
  });

  it("resets pending backslash state", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push("abc\\")).toBe("abc");
    f.reset();
    expect(f.push("n")).toBe("n");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/decodeStreamFormatter.test.ts`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: Write minimal implementation**

创建 `desktop/src/lib/decodeStreamFormatter.ts`：

```ts
export interface DecodeStreamFormatter {
  push(chunk: string): string;
  reset(): void;
}

/**
 * 极轻量流式 JSON 字符串解转义器：把工具参数 JSON 流里的 `\n`/`\t`/`\"`/`\\`
 * 实时还原为可读代码行，支持转义符跨分片边界。
 */
export function createDecodeStreamFormatter(): DecodeStreamFormatter {
  let pendingBackslash = false;

  return {
    push(chunk: string): string {
      if (!chunk) return "";
      let out = "";
      for (let i = 0; i < chunk.length; i += 1) {
        const ch = chunk[i];
        if (pendingBackslash) {
          pendingBackslash = false;
          if (ch === "n") out += "\n";
          else if (ch === "t") out += "  ";
          else if (ch === '"') out += '"';
          else if (ch === "\\") out += "\\";
          else if (ch === "r") out += "";
          else out += "\\" + ch;
          continue;
        }
        if (ch === "\\") {
          pendingBackslash = true;
        } else {
          out += ch;
        }
      }
      return out;
    },
    reset(): void {
      pendingBackslash = false;
    },
  };
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/decodeStreamFormatter.test.ts`
Expected: PASS（3 passed）。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/decodeStreamFormatter.ts desktop/src/lib/decodeStreamFormatter.test.ts
git commit -m "feat(desktop): add streaming JSON decode formatter for telemetry waterfall"
```

---

### Task 5: 前端独立遥测存储引擎 (`InferenceTelemetryStore`)

**Files:**
- Create: `desktop/src/lib/inferenceTelemetry.ts`
- Create: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: `createDecodeStreamFormatter`
- Produces:
  - `export type InferencePhase = "idle" | "prefill" | "decode" | "tool";`
  - `export type WaterfallChannel = "decode" | "reasoning" | "text";`
  - `export interface InferenceCallRecord { callSeq: number; model: string; inputTokens: number | null; outputTokens: number | null; ttftMs: number | null; decodeMs: number; totalMs: number; tokPerSec: number | null; estimated: boolean; aborted: boolean; }`
  - `export interface ThroughputSample { ts: number; tokPerSec: number; settled?: boolean; }`
  - `export interface WaterfallLine { id: number; channel: WaterfallChannel; text: string; }`
  - `export interface ThreadTelemetrySnapshot { phase: InferencePhase; model: string | null; liveTokPerSec: number | null; turnAvgTokPerSec: number | null; peakTokPerSec: number | null; lastTtftMs: number | null; lastOutputTokens: number | null; lastEstimated: boolean; prefillMs: number; decodeMs: number; toolMs: number; samples: readonly ThroughputSample[]; calls: readonly InferenceCallRecord[]; waterfall: readonly WaterfallLine[]; }`
  - `export class InferenceTelemetryStore`（方法：`onTurnStarted`、`onTurnCompleted`、`onCallStarted`、`onDelta`、`onCallCompleted`、`onToolTiming`、`snapshot(threadId)`、`clearAll()`、`subscribe(fn)`）

- [ ] **Step 1: Write the failing tests**

创建 `desktop/src/lib/inferenceTelemetry.test.ts`，覆盖以下核心用例：
1. 流式期间按 500ms 滑动窗口估算 `liveTokPerSec` 并推进 `phase: "prefill" -> "decode"`。
2. 收到 `onCallCompleted`（`outputTokens: 200, decodeMs: 1000, aborted: false`）后，精确锁定 `turnAvgTokPerSec === 200` 与 `peakTokPerSec === 200`，且不受 `onToolTiming(5000)` 拖累。
3. `outputTokens === null` 时标 `lastEstimated: true` 且 `tokPerSec: null`。
4. `decodeMs === 0` 或 `outputTokens === 0` 时 `tokPerSec === null`（无 `Infinity` / `NaN`）。
5. `aborted: true` 不计入 `turnAvgTokPerSec` 与 `prefillMs` / `decodeMs`。
6. 瀑布环形缓冲严格不超过 120 行 / 16 KiB，波形采样不超过 60 点，调用记录不超过 50 条。
7. `clearAll()` 清空所有会话状态并通知订阅者。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: Write minimal implementation**

创建 `desktop/src/lib/inferenceTelemetry.ts`：
- 允许在构造函数注入 `now?: () => number` 与 `scheduleFrame?: (cb: () => void) => void`（默认 `Date.now` 与 `requestAnimationFrame`，单测可同步驱动）。
- 启发式 token 换算：遍历字符串，ASCII 字符计 `0.25` tok，非 ASCII（如 CJK）计 `0.67` tok。
- 每次写入增量后按 `rAF` 合帧触发订阅回调，避免高频 delta 同步多次刷 React。
- 严格执行三项容量上限：`MAX_WATERFALL_LINES = 120`、`MAX_WATERFALL_BYTES = 16 * 1024`、`MAX_SAMPLES = 60`、`MAX_CALLS = 50`。

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: PASS（全绿）。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "feat(desktop): add in-memory InferenceTelemetryStore with bounded buffers"
```

---

### Task 6: 遥测仪与演示态组件 (`InferencePanel`) + i18n 文案

**Files:**
- Create: `desktop/src/components/InferencePanel.tsx`
- Create: `desktop/src/components/InferencePanel.test.tsx`
- Modify: `desktop/src/lib/i18n/zh.ts`
- Modify: `desktop/src/lib/i18n/en.ts`

**Interfaces:**
- Consumes: `ThreadTelemetrySnapshot`、`RollingNumber`、`useI18n`
- Produces:
  - `export function InferencePanel(props: { snapshot: ThreadTelemetrySnapshot; demoMode: boolean; onToggleDemoMode: () => void; }): JSX.Element`

- [ ] **Step 1: Write the failing tests**

创建 `desktop/src/components/InferencePanel.test.tsx`：
1. 空态显示 `--` 与等待提示，不崩。
2. 传入活跃快照：展示模型名、阶段徽章、`tok/s` 读数、TTFT、`Prefill / Decode / Tool` 三段毫秒标签，以及三通道瀑布内容。
3. `lastEstimated === true` 时显示 `~est` 标注。
4. 点击「演示模式」按钮触发 `onToggleDemoMode`；`demoMode={true}` 时渲染 `Peak tok/s` 大字号主视觉与加高 SVG 波形容器。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx`
Expected: FAIL（组件不存在）。

- [ ] **Step 3: Write minimal implementation**

1. 在 `desktop/src/lib/i18n/zh.ts` 与 `en.ts` 中新增 `app.detail.tab.inference` 及 `inference.*` 词条（阶段名、TTFT、峰值、演示模式/退出演示、三段标签、`~est` 提示、空态提示）。
2. 创建 `desktop/src/components/InferencePanel.tsx`：
   - **顶栏**：模型名 + 阶段徽章 + 「演示模式」按钮（`aria-pressed={demoMode}`）。
   - **核心读数区**：复用 `RollingNumber` 展示 `tok/s`；演示态放大字号并并排显示 `Peak tok/s` 与 `TTFT`。
   - **SVG 吞吐波形 + 三段占比条**：纯 `<svg>` 折线 + 结算圆点（日常 64px / 演示 120px）；下方三色弹性比例条（`Prefill` / `Decode` / `Tool`）配毫秒读数。
   - **高速代码/Token 瀑布**：`font-mono` 滚动区，左侧 2px 语义边线区分 `decode` / `reasoning` / `text`，自动贴底跟随。

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/lib/i18n/i18n.test.tsx`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/InferencePanel.tsx \
        desktop/src/components/InferencePanel.test.tsx \
        desktop/src/lib/i18n/zh.ts desktop/src/lib/i18n/en.ts
git commit -m "feat(desktop): add InferencePanel component with normal and demo modes"
```

---

### Task 7: 接入 `StatusBar`、`ThreadDetailPanel` 与 `App` 开关/通知全链路

**Files:**
- Modify: `desktop/src/components/StatusBar.tsx` + `StatusBar.test.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx` + `ThreadDetailPanel.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts` + `useHandshakeRecovery.test.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/App.tsx` + `App.test.tsx`

**Interfaces:**
- Consumes: `InferenceTelemetryStore`、`InferencePanel`、`INFERENCE_TELEMETRY_FLAG`（`"inference_telemetry"`）
- Produces:
  - `ThreadDetailPanel` 的 `Tab = "subagents" | "diff" | "processes" | "inference"`
  - `ThreadDetailPanel` 新增可选 props：`inferenceTelemetryEnabled?: boolean`、`inferenceProps?: { snapshot: ThreadTelemetrySnapshot; demoMode: boolean; onToggleDemoMode: () => void }`
  - `StatusBar` 新增可选 props：`inferenceBadge?: { tokPerSec: number | null; active: boolean; onClick: () => void } | null`

- [ ] **Step 1: Write the failing tests**

1. `StatusBar.test.tsx`：
   - `inferenceBadge` 为 `null`/`undefined` 时不渲染 `tok/s` 徽章；
   - 提供 `inferenceBadge` 时渲染速率并在点击时回调 `onClick`。
2. `ThreadDetailPanel.test.tsx`：
   - `inferenceTelemetryEnabled={false}` 时不渲染「推理」Tab；
   - `inferenceTelemetryEnabled={true}` 时渲染「推理」Tab，切入演示模式时桌面宽度临时扩宽为 `520px` 且**不调用 `savePanelWidth`**，退出演示模式或切到其它 Tab 时恢复原宽度。
3. `App.test.tsx`：
   - 握手 `flags/list` 返回 `inference_telemetry: false` 时不出现状态栏 `tok/s` 徽章与「推理」Tab；
   - 开关打开后收到 `thread/inference/*` 通知能实时更新面板；
   - 在设置页关闭 `inference_telemetry` 后立即清空遥测状态，且若正停在「推理」Tab 自动切回 `"subagents"`。

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/StatusBar.test.tsx src/components/ThreadDetailPanel.test.tsx src/App.test.tsx -t "inference"`
Expected: FAIL。

- [ ] **Step 3: Write minimal implementation**

1. **`StatusBar.tsx`**：当 `inferenceBadge` 非空时渲染极简 `tok/s` 按钮（含 `RollingNumber` 与活跃脉冲点），点击触发 `inferenceBadge.onClick`。
2. **`ThreadDetailPanel.tsx`**：
   - `Tab` 扩展加入 `"inference"`；仅 `inferenceTelemetryEnabled` 为真时渲染「推理」Tab。
   - 计算有效宽度：`const effectiveWidth = !isMobile && tab === "inference" && inferenceProps?.demoMode ? Math.max(width, 520) : width;`（同时受视口安全上限约束），演示态临时宽度不写入 `savePanelWidth`。
3. **`useHandshakeRecovery.ts` & `App.tsx`**：
   - 握手读 `flags/list` 时同步提取 `inference_telemetry` 写入 `inferenceTelemetryEnabled`；
   - `App.tsx` 的 `flagsCall` 在 `flags/set` 后重读 `flags/list` 回灌 `inferenceTelemetryEnabled`，当值变为 `false` 时调用 `telemetryStoreRef.current.clearAll()`、关闭 `demoMode`、并在 `detailTab === "inference"` 时切回 `"subagents"`。
   - 实例化 `telemetryStoreRef = useRef(new InferenceTelemetryStore())`，通过 `useSyncExternalStore` 订阅当前会话快照传给 `StatusBar` 与 `ThreadDetailPanel`。
4. **`useNotificationRouter.ts`**：
   - 当 `inferenceTelemetryEnabled` 为真时，把 `turn/started`、`turn/completed`、`item/delta`、`thread/reasoningDelta` 与 4 条 `thread/inference/*` 同步派发到 `telemetryStore`。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/components/StatusBar.test.tsx src/components/ThreadDetailPanel.test.tsx src/hooks/useHandshakeRecovery.test.ts src/App.test.tsx`
Expected: PASS，TypeScript 0 错误。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx \
        desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx \
        desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts \
        desktop/src/hooks/useNotificationRouter.ts \
        desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): wire inference telemetry panel into StatusBar, ThreadDetailPanel, and flag gate"
```

---

### Task 8: 视觉截图验收、全量门禁与项目进度同步

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 桌面前端全量构建与单测**

Run: `cd desktop && npx tsc --noEmit && npx vitest run && npm run build`
Expected: 0 error，全量测试通过，构建成功。

- [ ] **Step 2: 视觉截图核查（`ui-screenshot` skill）**

使用项目 `ui-screenshot` skill 在 headless Chrome 下分别截取日常态（窄栏）与演示态（520px 宽栏，浅色与深色主题）截图并 `view_image` 检查：
- 无布局溢出或文字截断；
- 瀑布滚动区贴底且左侧通道色线清晰；
- 深色/浅色主题下主读数与三段耗时条对比度足够。

- [ ] **Step 3: Rust 侧全量 CI 门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 24 项门禁全绿（含 `fmt-check`、`lint`、`test`、`bindings-check`、`msrv-check` 等）。

- [ ] **Step 4: 更新项目进度文档并提交**

按 `CLAUDE.md` 规范，在 `docs/project-management/` 对应模块文件登记本组已完成需求（带可验证代码位置与命令判据），同步 `docs/project-management/README.md` 计数，并提交收尾 commit。

```bash
git add docs/project-management/
git commit -m "docs: record inference speed visualization experimental feature"
```
