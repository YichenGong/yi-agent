# 跨渠道占用会话的激活提示修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复“同一会话已被其他渠道/窗口打开时，在桌面端或远端打开该会话错误提示 `运行环境未就绪：激活失败；请重新选择此会话以重试`”的问题，改为清晰、可操作的“会话正在其他渠道或窗口中使用（当前仅可查看历史）”提示，同时严格保留普通本地激活失败不透出内部错误的安全不变量。

**Architecture:** 后端在 `yi-agent-app-server` 的 `RpcError` 中新增结构化错误 `RpcError::thread_busy`（`-32028`，`data.code = "thread_busy"`），并在 `thread/resume` 获取会话写锁遇到 `ThreadLockError::Busy` 时返回该错误。前端在 `errorMessage.ts` 中提供 `isThreadBusyError`（优先识别结构化错误码，兜底兼容旧服务端文案）和 `formatActivationError`，在 `ThreadView` 中新增 `activationErrorKind?: "thread_busy" | null` 区分展示格式，统一接入 `useThreadSelection.ts` 与 `useComposerActions.ts` 的全部写入、清零与展示路径。

**Tech Stack:** Rust (`yi-agent-app-server`, `serde_json`, `cargo nextest`), TypeScript, React 19, Vitest (`desktop/src`)

## Global Constraints

- **Spec 路径：** `docs/superpowers/specs/2026-12-24-thread-busy-activation-notice-design.md`
- **协议码约定：** `RpcError::thread_busy` 固定使用 `-32028` 与 `data: { "code": "thread_busy" }`；`message` 沿用 `busy.to_string()`（`"会话 {thread_id} 正被另一个 yi-agent 实例使用"`），保持对旧客户端与既有测试的向后兼容。
- **安全不变量：** 桌面本地（`localPreparation === true`）遇到非 `thread_busy` 的未知错误时，必须继续显示 `运行环境未就绪：激活失败；请重新选择此会话以重试`，不得泄露原始 `message`（`desktop/src/App.test.tsx` 中 `shows a fixed activation failure on the session and keeps the draft` 必须原样通过）。
- **向后兼容：** 客户端先升级、服务端未升级（仍返 `-32603` + `"正被另一个"`）时，`isThreadBusyError` 仍需正确识别。
- **i18n 对称：** `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts` 新增 key 必须完全一致（`i18nCoverage.test.ts` 校验）。
- **禁止改动范围：** 不改动写锁互斥语义、不改动 `thread/fork` 路径、不在 `main` 分支直接提交。
- **CI 门禁：** 在独立 worktree 内完成实现与验证；提交前跑 `cd desktop && npm test` 与 `cd yi-agent-rs && cargo fmt --all && just ci` 全绿，合并回 `main` 后再跑一次 `just ci`。

---

### Task 1: 后端协议新增 `RpcError::thread_busy` 并在 `thread/resume` 返回

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: `crate::thread_store::ThreadLockError::Busy(busy)`（`busy.to_string()` 生成可读消息）。
- Produces: `RpcError::thread_busy(message: impl Into<String>) -> RpcError`，固定返回 `code = -32028`、`data = Some({"code": "thread_busy"})`。

- [ ] **Step 1: 在 `protocol.rs` 与 `thread_index.rs` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 的 `stale_context_does_not_collide_with_existing_codes` 测试之后新增两个单测：

```rust
    /// 会话写锁被另一进程持有时返回稳定错误码与 `data.code`，供客户端区分
    /// 「其他渠道/窗口占用」与真正的运行环境激活失败。
    #[test]
    fn thread_busy_has_a_stable_numeric_code_and_reason() {
        let error = RpcError::thread_busy("会话 thread-a 正被另一个 yi-agent 实例使用");
        assert_eq!(
            error.code, -32028,
            "-32028 must stay reserved for thread_busy"
        );
        assert_eq!(error.data.unwrap()["code"], "thread_busy");
        assert!(
            error.message.contains("thread-a"),
            "message must preserve caller details"
        );
    }

    #[test]
    fn thread_busy_does_not_collide_with_existing_codes() {
        let busy = RpcError::thread_busy("busy").code;
        assert_ne!(busy, RpcError::not_initialized().code);
        assert_ne!(busy, RpcError::unknown_thread("t").code);
        assert_ne!(busy, RpcError::turn_in_progress("t").code);
        assert_ne!(busy, RpcError::model_not_found("m").code);
        assert_ne!(busy, RpcError::stale_context("t").code);
        assert_ne!(busy, RpcError::model_not_configured().code);
    }
```

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` 的 `writer_lock_rejects_second_writer` 用例（约第 3360–3372 行）补充对错误码与 `data.code` 的断言：

```rust
    assert_eq!(
        err["code"].as_i64(),
        Some(-32028),
        "占用写锁的拒绝应返回稳定码 -32028：{err:?}"
    );
    assert_eq!(
        err["data"]["code"].as_str(),
        Some("thread_busy"),
        "占用写锁的拒绝应携带 data.code = thread_busy：{err:?}"
    );
    let msg = err["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("正被另一个"),
        "错误信息应点明被另一实例占用：{msg}"
    );
```

- [ ] **Step 2: 运行定向测试确认红灯**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_busy) | test(writer_lock_rejects_second_writer)'
```
Expected: 编译失败（`RpcError::thread_busy` 尚未定义）。

- [ ] **Step 3: 实现 `RpcError::thread_busy` 并接入 `resume.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 的 `impl RpcError` 中（紧随 `model_not_configured` 或 `invalid_image` 附近）新增：

```rust
    /// The thread's writer lock is already held by another yi-agent process
    /// (e.g. CLI, Feishu channel, or another desktop instance).
    ///
    /// Uses a dedicated code (`-32028`) and `data.code = "thread_busy"` so
    /// clients can explain that the thread is open elsewhere in read-only mode
    /// instead of falling back to a generic "runtime not ready" activation
    /// error.
    pub fn thread_busy(message: impl Into<String>) -> Self {
        Self {
            code: -32028,
            message: message.into(),
            data: Some(serde_json::json!({ "code": "thread_busy" })),
        }
    }
```

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` 第 378–381 行修改：

```rust
                    Err(crate::thread_store::ThreadLockError::Busy(busy)) => {
                        state.err(id, RpcError::thread_busy(busy.to_string())).await?;
                        return Ok(Flow::Continue);
                    }
```

- [ ] **Step 4: 运行定向测试确认绿灯**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_busy) | test(writer_lock_rejects_second_writer)'
```
Expected: 全部 PASS。

- [ ] **Step 5: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "fix(app-server): return structured thread_busy error on writer lock conflict"
```

---

### Task 2: 前端错误识别、i18n 文案与 `ThreadStore` 状态类型

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/errorMessage.ts`
- Modify: `desktop/src/lib/errorMessage.test.ts`
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces（`errorMessage.ts`）：
  - `THREAD_BUSY_RPC_CODE = -32028`
  - `ActivationErrorKind = "thread_busy"`
  - `isThreadBusyError(e: unknown): boolean`
  - `formatActivationError(tr: TranslateFn, reason: string, kind?: ActivationErrorKind | null): string`
- Produces（`threadStore.ts`）：
  - `ThreadView.activationErrorKind?: ActivationErrorKind | null`
  - `ThreadStore.setRuntimeState(id: string, state: RuntimeState, activationError?: string | null, activationErrorKind?: ActivationErrorKind | null): void`
  - `ThreadStore.resetAllRuntimeStates(state: RuntimeState): void`（同步清零 `activationErrorKind`）
- Produces（i18n）：`app.threadBusy`（`zh/shell.ts` 与 `en/shell.ts`）

- [ ] **Step 1: 为 `errorMessage.ts` 与 `threadStore.ts` 编写失败单测**

在 `desktop/src/lib/errorMessage.test.ts` 追加测试：

```ts
import {
  THREAD_BUSY_RPC_CODE,
  formatActivationError,
  formatError,
  isThreadBusyError,
} from "./errorMessage";

describe("isThreadBusyError", () => {
  it("recognizes structured data.code === 'thread_busy'", () => {
    expect(
      isThreadBusyError({
        code: THREAD_BUSY_RPC_CODE,
        message: "会话 t1 正被另一个 yi-agent 实例使用",
        data: { code: "thread_busy" },
      }),
    ).toBe(true);
  });

  it("recognizes numeric code -32028 even without data", () => {
    expect(isThreadBusyError({ code: -32028, message: "busy" })).toBe(true);
  });

  it("falls back to legacy -32603 message for older servers", () => {
    expect(
      isThreadBusyError({
        code: -32603,
        message: "会话 t1 正被另一个 yi-agent 实例使用",
      }),
    ).toBe(true);
  });

  it("returns false for unrelated errors and primitives", () => {
    expect(isThreadBusyError({ code: -1, message: "rootcap1:private-failure" })).toBe(false);
    expect(isThreadBusyError(new Error("timeout"))).toBe(false);
    expect(isThreadBusyError(null)).toBe(false);
    expect(isThreadBusyError("random failure")).toBe(false);
  });
});

describe("formatActivationError", () => {
  const tr = (key: string, params?: Record<string, string | number>) =>
    key === "app.runtimeNotReady" ? `运行环境未就绪：${params?.reason}；请重新选择此会话以重试` : key;

  it("returns reason verbatim for thread_busy without runtimeNotReady wrapper", () => {
    expect(formatActivationError(tr, "此会话正在其他渠道或窗口中使用", "thread_busy")).toBe(
      "此会话正在其他渠道或窗口中使用",
    );
  });

  it("wraps generic activation failures with app.runtimeNotReady", () => {
    expect(formatActivationError(tr, "激活失败")).toBe(
      "运行环境未就绪：激活失败；请重新选择此会话以重试",
    );
    expect(formatActivationError(tr, "激活失败", null)).toBe(
      "运行环境未就绪：激活失败；请重新选择此会话以重试",
    );
  });
});
```

在 `desktop/src/lib/threadStore.test.ts` 追加测试：

```ts
  it("setRuntimeState stores activationErrorKind and clears it when activationError is cleared", () => {
    const s = new ThreadStore("cold");
    s.setRuntimeState("a", "cold", "busy notice", "thread_busy");
    expect(s.view("a").activationError).toBe("busy notice");
    expect(s.view("a").activationErrorKind).toBe("thread_busy");

    s.setRuntimeState("a", "activating", null);
    expect(s.view("a").activationError).toBeNull();
    expect(s.view("a").activationErrorKind).toBeNull();
  });

  it("resetAllRuntimeStates clears stale activationErrorKind on reconnect", () => {
    const s = new ThreadStore("cold");
    s.setRuntimeState("a", "cold", "busy notice", "thread_busy");
    s.resetAllRuntimeStates("cold");
    expect(s.view("a").activationError).toBeNull();
    expect(s.view("a").activationErrorKind).toBeNull();
  });
```

- [ ] **Step 2: 运行单测确认红灯**

Run:
```bash
cd desktop && npx vitest run src/lib/errorMessage.test.ts src/lib/threadStore.test.ts
```
Expected: 失败（新增导出与 `activationErrorKind` 尚未实现）。

- [ ] **Step 3: 实现 i18n 文案、`errorMessage.ts` 与 `threadStore.ts`**

1. 在 `desktop/src/lib/i18n/messages/zh/shell.ts`（紧随 `"app.runtimeNotReady"`）新增：
```ts
  "app.threadBusy":
    "此会话正在其他渠道或窗口中使用，当前仅可查看历史；请先关闭另一端的会话，再重新选择此会话以继续",
```

2. 在 `desktop/src/lib/i18n/messages/en/shell.ts`（紧随 `"app.runtimeNotReady"`）新增：
```ts
  "app.threadBusy":
    "This session is open in another channel or window (read-only view). Close it there and reselect this session to continue.",
```

3. 在 `desktop/src/lib/errorMessage.ts` 新增导出：
```ts
export const THREAD_BUSY_RPC_CODE = -32028;

export type ActivationErrorKind = "thread_busy";

/**
 * 识别「会话正被另一个 yi-agent 渠道/进程持有写锁」的拒绝错误。
 *
 * 优先读服务端结构化 `data.code === "thread_busy"` 与错误码 `-32028`；
 * 同时保留对旧服务端 `-32603` 中文提示的兜底，避免客户端先升级时失效。
 */
export function isThreadBusyError(e: unknown): boolean {
  if (e && typeof e === "object") {
    const obj = e as { code?: unknown; data?: unknown };
    if (
      obj.data &&
      typeof obj.data === "object" &&
      (obj.data as { code?: unknown }).code === "thread_busy"
    ) {
      return true;
    }
    if (obj.code === THREAD_BUSY_RPC_CODE) {
      return true;
    }
  }
  return formatError(e).includes("正被另一个");
}

/**
 * 统一格式化激活失败的展示文案。
 *
 * `thread_busy` 属于跨渠道互斥而非运行环境故障，直接展示本身的可操作提示，
 * 不再外包「运行环境未就绪：…」。其余原因保留既有 `app.runtimeNotReady` 包装。
 */
export function formatActivationError(
  tr: (key: "app.runtimeNotReady", params?: Record<string, string | number>) => string,
  reason: string,
  kind?: ActivationErrorKind | null,
): string {
  if (kind === "thread_busy") return reason;
  return tr("app.runtimeNotReady", { reason });
}
```
> 注意：检查 `desktop/src/lib/i18n` 的 `tr` 类型签名（通常是 `Translate` 或 `(key: MessageKey, params?: ...) => string`），确保 `formatActivationError` 的第一个参数类型能直接接收组件/hook 中的 `tr` 而无需强转（例如使用 `(key: "app.runtimeNotReady", params?: { reason: string }) => string`，与 `tr` 逆变兼容）。

4. 在 `desktop/src/lib/threadStore.ts`：
   - 引入 `type { ActivationErrorKind } from "./errorMessage";`（并可 `export type { ActivationErrorKind }`）。
   - 在 `ThreadView` 中紧随 `activationError?: string | null;` 新增：
     ```ts
     /** Semantic category for `activationError`; drives banner formatting without string matching. */
     activationErrorKind?: ActivationErrorKind | null;
     ```
   - 更新 `setRuntimeState`：
     ```ts
     /** 运行环境激活状态；`activationError` 省略表示保持现状。 */
     setRuntimeState(
       id: string,
       state: RuntimeState,
       activationError?: string | null,
       activationErrorKind?: ActivationErrorKind | null,
     ): void {
       const v = this.view(id);
       v.runtimeState = state;
       if (activationError !== undefined) {
         v.activationError = activationError;
         if (activationErrorKind !== undefined) {
           v.activationErrorKind = activationErrorKind;
         } else if (activationError === null) {
           v.activationErrorKind = null;
         }
       } else if (activationErrorKind !== undefined) {
         v.activationErrorKind = activationErrorKind;
       }
       this.emit(id);
     }
     ```
   - 更新 `resetAllRuntimeStates`：
     ```ts
     resetAllRuntimeStates(state: RuntimeState): void {
       this.batch(() => {
         for (const [id, v] of this.views) {
           if (
             v.runtimeState === state &&
             v.activationError === null &&
             v.activationErrorKind == null
           ) {
             continue;
           }
           v.runtimeState = state;
           v.activationError = null;
           v.activationErrorKind = null;
           this.emit(id);
         }
       });
     }
     ```

- [ ] **Step 4: 运行单测与 i18n 覆盖测试确认绿灯**

Run:
```bash
cd desktop && npx vitest run src/lib/errorMessage.test.ts src/lib/threadStore.test.ts src/lib/i18n/i18nCoverage.test.ts
```
Expected: 全部 PASS。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts \
        desktop/src/lib/i18n/messages/en/shell.ts \
        desktop/src/lib/errorMessage.ts \
        desktop/src/lib/errorMessage.test.ts \
        desktop/src/lib/threadStore.ts \
        desktop/src/lib/threadStore.test.ts
git commit -m "feat(desktop): add thread_busy error detection, i18n notice, and store kind"
```

---

### Task 3: 接入 `useThreadSelection`、`useComposerActions`、`App.tsx` 并补齐端到端单测

**Files:**
- Modify: `desktop/src/hooks/useThreadSelection.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `isThreadBusyError`, `formatActivationError`, `ActivationErrorKind`（来自 Task 2），`ThreadView.activationErrorKind`（来自 Task 2）。
- Produces: 桌面本地与远端在写锁占用时统一展示 `app.threadBusy`、保留历史与草稿，且所有清零路径同步清零 `activationErrorKind`。

- [ ] **Step 1: 在 `desktop/src/App.test.tsx` 编写失败测试**

紧随 `shows a fixed activation failure on the session and keeps the draft`（约第 9589 行之后），新增 3 个测试：
1. **桌面本地 `-32028 / thread_busy`**：
   - Mock `thread/resume` 先发 `thread/historyReady`（对应 `historyToken`）再 reject `{ code: -32028, message: "会话 t1 正被另一个 yi-agent 实例使用", data: { code: "thread_busy" } }`。
   - 断言页面展示 `此会话正在其他渠道或窗口中使用`（`app.threadBusy`），**不包含** `运行环境未就绪`，且**不包含** `激活失败`。
   - 输入草稿并点击发送，断言仍展示 `app.threadBusy`（不含 `运行环境未就绪`）、未发 `turn/start`、草稿完整保留。
2. **桌面本地旧服务端 `-32603` 文案兜底**：
   - Mock `thread/resume` 先发 `thread/historyReady` 再 reject `{ code: -32603, message: "会话 t1 正被另一个 yi-agent 实例使用" }`。
   - 断言页面展示 `app.threadBusy` 且不含 `运行环境未就绪`。
3. **远端冷开点击发送触发 `ensureRuntimeActive` 遇到 `thread_busy`**：
   - 参照 `App.test.tsx` 现有远端冷开用例（如 `ensureRuntimeActive` 失败保留草稿测试），让 `thread/resume({ threadId, skipHistory: true })` reject `{ code: -32028, message: "会话 t1 正被另一个 yi-agent 实例使用", data: { code: "thread_busy" } }`。
   - 断言页面展示 `app.threadBusy` 且不含 `运行环境未就绪`，草稿保留，未发 `turn/start`。

- [ ] **Step 2: 运行定向测试确认新用例红灯、旧用例绿灯**

Run:
```bash
cd desktop && npx vitest run src/App.test.tsx -t "fixed activation failure|thread_busy|another channel"
```
Expected: 原 `shows a fixed activation failure on the session and keeps the draft` 通过，新增用例失败（当前仍渲染 `"运行环境未就绪：激活失败；请重新选择此会话以重试"`）。

- [ ] **Step 3: 改造 `useThreadSelection.ts`、`useComposerActions.ts` 与 `App.tsx`**

1. **`desktop/src/hooks/useThreadSelection.ts`**：
   - 引入 `formatActivationError, isThreadBusyError, type ActivationErrorKind` from `"../lib/errorMessage"`。
   - 冷开清零（约第 705–710 行）：
     ```ts
     if (coldView.activationError || coldView.activationErrorKind) {
       store.mutateThread(id, (view) => {
         view.activationError = null;
         view.activationErrorKind = null;
       });
     }
     ```
   - `activationFailed`（约第 732–739 行）：
     ```ts
     const activationFailed = (reason: string, kind: ActivationErrorKind | null = null) => {
       if (!currentAttempt()) return;
       store.mutateThread(id, (view) => {
         view.activationError = reason;
         view.activationErrorKind = kind;
         view.session.lastError = formatActivationError(tr, reason, kind);
       });
       warm.current.delete(id);
     };
     ```
   - `selectThread` 的 `catch` 分支（约第 832–844 行）：
     ```ts
     if (reconciled || !replayStarted) {
       if (isThreadBusyError(e)) {
         activationFailed(tr("app.threadBusy"), "thread_busy");
       } else {
         activationFailed(
           localPreparation ? tr("app.activationFailed") : formatError(e),
         );
       }
     } else {
       failSync(id, formatError(e));
       if (localPreparation && e instanceof ConnectionError) {
         activationFailed(tr("app.activationFailed"));
       }
     }
     ```
   - `ensureRuntimeActive` 成功分支（约第 1060–1066 行）：
     ```ts
     store.mutateThread(id, (updated) => {
       updated.runtimeState = "active";
       updated.activationError = null;
       updated.activationErrorKind = null;
       if (fromResponse !== null) updated.mode = fromResponse;
       updated.reasoningEffort =
         typeof resumed.reasoning_effort === "string" ? resumed.reasoning_effort : null;
     });
     ```
   - `ensureRuntimeActive` 失败分支（约第 1075–1079 行）：
     ```ts
     const busy = !timedOut && isThreadBusyError(e);
     store.setRuntimeState(
       id,
       "cold",
       timedOut
         ? tr("app.activationTimeout")
         : busy
           ? tr("app.threadBusy")
           : formatError(e),
       busy ? "thread_busy" : null,
     );
     ```

2. **`desktop/src/hooks/useComposerActions.ts`**：
   - 引入 `formatActivationError` from `"../lib/errorMessage"`。
   - 发送前闸门（约第 565–572 行）：
     ```ts
     const currentView = store.peek(id);
     const activationError = currentView?.activationError;
     if (activationError) {
       store.setSessionError(
         id,
         formatActivationError(tr, activationError, currentView?.activationErrorKind),
       );
       return false;
     }
     ```
   - 等待在途激活失败分支（约第 629–635 行）：
     ```ts
     if (isStillWaiting() && target?.activationError) {
       store.setSessionError(
         id,
         formatActivationError(tr, target.activationError, target.activationErrorKind),
       );
     }
     ```

3. **`desktop/src/App.tsx`**（约第 2333 行）：
   - 连接重建覆盖 `v.activationError = tr("app.connectionRebuilt")` 时，同步加上 `v.activationErrorKind = null;`。

- [ ] **Step 4: 运行全量前端测试与类型检查**

Run:
```bash
cd desktop && npm test && npx tsc --noEmit
```
Expected: 全部 PASS，无 TypeScript 类型错误。

- [ ] **Step 5: 提交 Task 3**

```bash
git add desktop/src/hooks/useThreadSelection.ts \
        desktop/src/hooks/useComposerActions.ts \
        desktop/src/App.tsx \
        desktop/src/App.test.tsx
git commit -m "fix(desktop): show clear thread_busy notice instead of runtimeNotReady"
```

---

### Task 4: 全量 CI 验收与合并收尾

**Files:**
- 无新增代码修改（仅验证与必要格式化）

- [ ] **Step 1: 在 worktree 内跑格式化与完整 CI**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` 全绿退出 0。

- [ ] **Step 2: 合并到 `main` 并在 `main` 复跑 `just ci`**

按项目工作流回 `main` 执行 `git merge --no-ff <branch>`，确认无冲突后在 `yi-agent-rs/` 下再跑一次 `just ci` 全绿，随后清理分支与 worktree。
