# 桌面端 `/compact` 交互体验与输入清稿 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为桌面端 `/compact` 增加对话流内就地演进的 `CompactCard`（进行中实时耗时 + 完成后量化对比 / 无需压缩 / 失败重试）、后端统计字段与受理即刻清稿机制。

**Architecture:** 后端 `yi-agent-app-server` 在 `CompactOutcome::Compacted` 携带压缩前后消息数与估算 token 并在 `thread/compact` 响应中增量返回（完全向后兼容）；前端通过 `Session.updateNoticeBody` 支持同一张 `CompactCard` 从 `running` 原地演进到终态，同时在 `App` 受理 `/compact` 前置检查通过的瞬间立即清稿并按会话隔离 `compacting` 发送锁。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`), TypeScript / React (`desktop`), Vitest + Testing Library, Tailwind CSS, headless Chrome (`ui-screenshot`).

## Global Constraints

- 禁止 emoji：所有 UI 文案、注释、测试断言均只使用纯文本。
- 遵循既有卡片视觉体系：`CompactCard` 复用 `border-line` / `bg-panel` / `bg-raised` / `text-fg` / `text-fg-muted` / `text-fg-subtle` 语义色 token，深浅主题可读，数字使用 `tabular-nums`。
- 协议向后兼容：`thread/compact` 响应只新增可选字段 `beforeMessages` / `afterMessages` / `beforeTokens` / `afterTokens`，保留既有 `status` / `error`；前端在老服务端未返回统计字段时优雅降级，绝不输出 `NaN`。
- 提交与验证：Rust 改动前需跑 `cargo fmt --all` 与 crate 测试；前端改动需跑 `npm test` 与 `npm run build`；UI 完成后需用 `ui-screenshot` 对 `CompactCard` 四态（浅/深主题）截图复核。

---

### Task 1: 后端 `thread/compact` 响应增量返回压缩前后统计

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs:162-169,300-310`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs:204-245`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs:418-427`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs:1248-1261,2360-2370`

**Interfaces:**
- Consumes: `yi_agent_core::estimate_messages_tokens(&[Message]) -> usize`
- Produces:
  - `CompactStats { pub before_messages: usize, pub after_messages: usize, pub before_tokens: usize, pub after_tokens: usize }`
  - `CompactOutcome::Compacted(CompactStats)`
  - JSON-RPC `thread/compact` result shape when `status == "compacted"`: `{"status": "compacted", "beforeMessages": usize, "afterMessages": usize, "beforeTokens": usize, "afterTokens": usize}`

- [ ] **Step 1: Write the failing test in `thread_lifecycle.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs` 的 `thread_compact_reports_compacted_when_history_shrinks` 中增加对四个统计字段的断言：

```rust
#[tokio::test(flavor = "multi_thread")]
async fn thread_compact_reports_compacted_when_history_shrinks() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let mut h = Harness::with_config(cfg, compactable_factory, PERMISSION_TIMEOUT);
    let tid = start_thread(&mut h).await;
    let v = compact_thread(&mut h, &tid).await;
    assert_eq!(
        v["result"]["status"], "compacted",
        "expected compaction: {v}"
    );
    let before_messages = v["result"]["beforeMessages"]
        .as_u64()
        .expect("beforeMessages must be a u64");
    let after_messages = v["result"]["afterMessages"]
        .as_u64()
        .expect("afterMessages must be a u64");
    let before_tokens = v["result"]["beforeTokens"]
        .as_u64()
        .expect("beforeTokens must be a u64");
    let after_tokens = v["result"]["afterTokens"]
        .as_u64()
        .expect("afterTokens must be a u64");
    assert!(
        after_messages < before_messages,
        "compaction must shrink message count: {v}"
    );
    assert!(before_tokens > 0, "beforeTokens must be positive: {v}");
    assert!(after_tokens > 0, "afterTokens must be positive: {v}");
    h.shutdown().await;
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server thread_compact_reports_compacted_when_history_shrinks`
Expected: FAIL with `beforeMessages must be a u64`

- [ ] **Step 3: Implement `CompactStats` and wire RPC response**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/session.rs` 定义 `CompactStats` 并更新 `CompactOutcome::Compacted(CompactStats)`：

```rust
/// 一次成功压缩前后的消息数与估算 token 数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactStats {
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_tokens: usize,
    pub after_tokens: usize,
}

/// `/compact` 的三种结果。`NotReduced` 是"历史太短、无需压缩"，**不是错误**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactOutcome {
    Compacted(CompactStats),
    NotReduced,
    Failed(String),
}
```

同步更新 `session.rs` 末尾单测里对 `CompactOutcome::Compacted` 的构造：

```rust
assert_ne!(
    CompactOutcome::Compacted(CompactStats {
        before_messages: 6,
        after_messages: 2,
        before_tokens: 1200,
        after_tokens: 300,
    }),
    CompactOutcome::NotReduced
);
```

2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs` 引入 `CompactStats` 并采集前后统计：

```rust
        SessionCommand::Compact { reply } => {
            let session = agent.session();
            let before_messages = session.messages().len();
            let before_tokens = yi_agent_core::estimate_messages_tokens(session.messages());
            let live_source = agent.live_settings_source();
            let gate = agent.provider_turn_gate();
            let outcome = match yi_agent_core::compact::compact_session_with_live_settings(
                provider,
                config,
                &session,
                live_source.as_deref(),
                gate.as_deref(),
            )
            .await
            {
                Ok(Some(compacted)) => {
                    let after_messages = compacted.messages().len();
                    let after_tokens =
                        yi_agent_core::estimate_messages_tokens(compacted.messages());
                    agent.set_session_messages(compacted.messages().to_vec());
                    agent
                        .session_handle()
                        .lock()
                        .unwrap()
                        .clear_token_tracking();
                    CompactOutcome::Compacted(CompactStats {
                        before_messages,
                        after_messages,
                        before_tokens,
                        after_tokens,
                    })
                }
                Ok(None) => CompactOutcome::NotReduced,
                Err(e) => CompactOutcome::Failed(e.to_string()),
            };
```

3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs` 序列化四个统计字段：

```rust
                    Ok(CompactOutcome::Compacted(stats)) => json!({
                        "status": "compacted",
                        "beforeMessages": stats.before_messages,
                        "afterMessages": stats.after_messages,
                        "beforeTokens": stats.before_tokens,
                        "afterTokens": stats.after_tokens,
                    }),
```

4. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs` 约 2366 行适配 `CompactOutcome::Compacted(_)` 匹配：

```rust
            assert!(
                matches!(
                    answer
                        .await
                        .expect("the compact reply channel must be fulfilled"),
                    CompactOutcome::Compacted(_)
                ),
                "{label} must compact the two-user-turn history"
            );
```

- [ ] **Step 4: Format and run Rust tests**

Run: `cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server compact`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/session.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs
git commit -m "feat(app-server): include before/after stats in thread/compact response"
```

---

### Task 2: 前端协议类型、`Session` 就地更新 notice 与 `ThreadView.compacting`

**Files:**
- Modify: `desktop/src/lib/protocol.ts:318-331`
- Modify: `desktop/src/lib/session.ts:64-97,571-590`
- Modify: `desktop/src/lib/threadStore.ts:55-65,149-173`
- Test: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Produces:
  - `ThreadCompactResult` with optional `beforeMessages?`, `afterMessages?`, `beforeTokens?`, `afterTokens?`
  - `CompactStats` and `CompactNoticeBody` exported from `desktop/src/lib/session.ts`
  - `Session.noticeBody(body: NoticeBody): string` (returns local notice id)
  - `Session.updateNoticeBody(id: string, body: NoticeBody): boolean` (replaces notice object in place & bumps `structuralVersion`)
  - `ThreadView.compacting: boolean` (default `false`)

- [ ] **Step 1: Write failing tests in `desktop/src/lib/session.test.ts`**

在 `desktop/src/lib/session.test.ts` 的 `notice` 相关 `describe` 块中新增测试：

```ts
    it("updates a structured notice body in place and bumps structuralVersion", () => {
      const s = new Session();
      const id = s.noticeBody({
        kind: "compact",
        phase: "running",
        startedAt: 1000,
      });
      const beforeRef = s.items[0];
      const beforeVer = s.structuralVersion;

      const updated = s.updateNoticeBody(id, {
        kind: "compact",
        phase: "compacted",
        startedAt: 1000,
        finishedAt: 4200,
        stats: {
          beforeMessages: 20,
          afterMessages: 4,
          beforeTokens: 12000,
          afterTokens: 3000,
        },
      });

      expect(updated).toBe(true);
      expect(s.items).toHaveLength(1);
      expect(s.items[0]).not.toBe(beforeRef);
      expect(s.items[0].id).toBe(id);
      expect(s.structuralVersion).toBe(beforeVer + 1);
      expect(s.items[0].type === "notice" && s.items[0].body?.kind === "compact" && s.items[0].body.phase).toBe("compacted");
    });

    it("returns false when updateNoticeBody targets a missing notice id", () => {
      const s = new Session();
      const beforeVer = s.structuralVersion;
      expect(
        s.updateNoticeBody("local-missing", {
          kind: "compact",
          phase: "not_reduced",
          startedAt: 1000,
          finishedAt: 1200,
        }),
      ).toBe(false);
      expect(s.structuralVersion).toBe(beforeVer);
    });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: FAIL with `s.updateNoticeBody is not a function` / type error

- [ ] **Step 3: Implement protocol, `Session`, and `ThreadStore` changes**

1. `desktop/src/lib/protocol.ts`:

```ts
export interface ThreadCompactResult {
  status: "compacted" | "not_reduced" | "failed";
  error?: string;
  beforeMessages?: number;
  afterMessages?: number;
  beforeTokens?: number;
  afterTokens?: number;
}
```

2. `desktop/src/lib/session.ts`:

```ts
export interface CompactStats {
  beforeMessages: number;
  afterMessages: number;
  beforeTokens: number;
  afterTokens: number;
}

export type CompactNoticeBody =
  | { kind: "compact"; phase: "running"; startedAt: number }
  | {
      kind: "compact";
      phase: "compacted";
      startedAt: number;
      finishedAt: number;
      stats?: CompactStats;
    }
  | { kind: "compact"; phase: "not_reduced"; startedAt: number; finishedAt: number }
  | {
      kind: "compact";
      phase: "failed";
      startedAt: number;
      finishedAt: number;
      error: string;
    };

export type NoticeBody =
  | { kind: "config"; data: Record<string, unknown> | null; error: string | null }
  | { kind: "help"; target: string | null; error: string | null }
  | { kind: "usage"; report: UsageReport }
  | { kind: "context"; data: ThreadContextStatus | null; error: string | null }
  | CompactNoticeBody;

const CARD_KINDS: Record<NoticeBody["kind"], true> = {
  config: true,
  help: true,
  usage: true,
  context: true,
  compact: true,
};
```

更新 `noticeBody` 返回 `id` 并新增 `updateNoticeBody`：

```ts
  noticeBody(body: NoticeBody): string {
    this.breakReasoningRun();
    const id = nextLocalId();
    this.items.push({ type: "notice", id, text: "", body });
    return id;
  }

  /**
   * 就地替换指定 notice 的结构化载荷（例如 `/compact` 卡片从 `running` 演进到
   * `compacted` / `not_reduced` / `failed`）。替换对象引用并推进
   * `structuralVersion`，确保 `ChatView` 的 memo 项重绘；若期间被 `/clear` 清空，
   * 静默返回 `false`。
   */
  updateNoticeBody(id: string, body: NoticeBody): boolean {
    const index = this.items.findIndex((i) => i.type === "notice" && i.id === id);
    if (index < 0) return false;
    const prev = this.items[index] as NoticeItem;
    this.items[index] = { ...prev, body };
    this.structuralVersion += 1;
    return true;
  }
```

3. `desktop/src/lib/threadStore.ts`:
在 `ThreadView` 接口增加：

```ts
  /** 本会话是否正在执行 `/compact`（按会话隔离，不阻塞其他会话）。 */
  compacting: boolean;
```

在 `create()` 返回对象中初始化 `compacting: false`。

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/protocol.ts desktop/src/lib/session.ts desktop/src/lib/threadStore.ts desktop/src/lib/session.test.ts
git commit -m "feat(desktop): add compact notice body, in-place notice update, and per-thread compacting flag"
```

---

### Task 3: 实现 `CompactCard` 四态组件与动画样式

**Files:**
- Create: `desktop/src/components/CompactCard.tsx`
- Create: `desktop/src/components/CompactCard.test.tsx`
- Modify: `desktop/src/index.css`（新增 indeterminate 进度条 `@keyframes compact-indeterminate`）

**Interfaces:**
- Consumes: `CompactNoticeBody`, `CompactStats` from `../lib/session`
- Produces:
  - `export function CompactCard({ body, onRetry, retryDisabled }: { body: CompactNoticeBody; onRetry?: () => void; retryDisabled?: boolean })`

- [ ] **Step 1: Write failing tests in `desktop/src/components/CompactCard.test.tsx`**

```tsx
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { CompactCard } from "./CompactCard";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("CompactCard", () => {
  it("renders running state with live elapsed timer", () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_000);
    render(<CompactCard body={{ kind: "compact", phase: "running", startedAt: 10_000 }} />);
    expect(screen.getByText("正在压缩上下文")).toBeTruthy();
    expect(screen.getByText("0s")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    expect(screen.getByText("3s")).toBeTruthy();
  });

  it("renders compacted state with token and message reduction stats", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "compacted",
          startedAt: 1_000,
          finishedAt: 7_200,
          stats: {
            beforeMessages: 36,
            afterMessages: 4,
            beforeTokens: 48_200,
            afterTokens: 12_400,
          },
        }}
      />,
    );
    expect(screen.getByText("上下文已压缩")).toBeTruthy();
    expect(screen.getByText("6.2s")).toBeTruthy();
    expect(screen.getByText("48,200 → 12,400")).toBeTruthy();
    expect(screen.getByText("-74%")).toBeTruthy();
    expect(screen.getByText("36 条 → 4 条")).toBeTruthy();
  });

  it("degrades gracefully when legacy server omits stats", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "compacted",
          startedAt: 1_000,
          finishedAt: 1_040,
        }}
      />,
    );
    expect(screen.getByText("上下文已压缩")).toBeTruthy();
    expect(screen.getByText("<0.1s")).toBeTruthy();
    expect(screen.getByText("已完成历史摘要整理")).toBeTruthy();
  });

  it("renders not_reduced state", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "not_reduced",
          startedAt: 1_000,
          finishedAt: 1_500,
        }}
      />,
    );
    expect(screen.getByText("无需压缩")).toBeTruthy();
    expect(screen.getByText("当前对话历史较短，压缩不会减少上下文体积")).toBeTruthy();
  });

  it("renders failed state with error and working retry button", () => {
    const onRetry = vi.fn();
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "failed",
          startedAt: 1_000,
          finishedAt: 2_000,
          error: "provider timeout",
        }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText("压缩失败")).toBeTruthy();
    expect(screen.getByText("provider timeout")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("disables retry button when retryDisabled is true", () => {
    const onRetry = vi.fn();
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "failed",
          startedAt: 1_000,
          finishedAt: 2_000,
          error: "boom",
        }}
        onRetry={onRetry}
        retryDisabled
      />,
    );
    const btn = screen.getByRole("button", { name: "重试" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/CompactCard.test.tsx`
Expected: FAIL because `CompactCard.tsx` does not exist yet

- [ ] **Step 3: Add indeterminate animation to `desktop/src/index.css` and implement `desktop/src/components/CompactCard.tsx`**

在 `desktop/src/index.css` 末尾追加：

```css
@keyframes compact-indeterminate {
  0% {
    transform: translateX(-100%);
  }
  100% {
    transform: translateX(350%);
  }
}

.compact-progress-bar {
  animation: compact-indeterminate 1.4s ease-in-out infinite;
}
```

创建 `desktop/src/components/CompactCard.tsx`：

```tsx
import { useEffect, useState } from "react";
import type { CompactNoticeBody } from "../lib/session";

function thousands(n: number): string {
  return Number.isFinite(n) ? n.toLocaleString("en-US") : "0";
}

function formatDuration(startedAt: number, finishedAt: number): string {
  const ms = Math.max(0, finishedAt - startedAt);
  if (ms < 100) return "<0.1s";
  return `${(ms / 1000).toFixed(1)}s`;
}

function reductionBadge(beforeTokens: number, afterTokens: number): string | null {
  if (!(beforeTokens > 0) || !Number.isFinite(afterTokens) || afterTokens > beforeTokens) {
    return null;
  }
  const pct = Math.round(((beforeTokens - afterTokens) / beforeTokens) * 100);
  return `-${pct}%`;
}

export function CompactCard({
  body,
  onRetry,
  retryDisabled = false,
}: {
  body: CompactNoticeBody;
  onRetry?: () => void;
  retryDisabled?: boolean;
}) {
  const [elapsedSec, setElapsedSec] = useState(() =>
    body.phase === "running" ? Math.max(0, Math.floor((Date.now() - body.startedAt) / 1000)) : 0,
  );

  useEffect(() => {
    if (body.phase !== "running") return;
    const sync = () => {
      setElapsedSec(Math.max(0, Math.floor((Date.now() - body.startedAt) / 1000)));
    };
    sync();
    const timer = window.setInterval(sync, 1000);
    return () => window.clearInterval(timer);
  }, [body.phase, body.startedAt]);

  if (body.phase === "running") {
    return (
      <div
        data-testid="compact-card"
        data-compact-phase="running"
        role="status"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="flex items-center gap-2 font-medium text-fg">
            <span aria-hidden="true" className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-sky-500" />
            正在压缩上下文
          </span>
          <span className="tabular-nums text-fg-subtle">{elapsedSec}s</span>
        </div>
        <p className="mt-1.5 text-fg-muted">
          正在整理历史对话并生成摘要，期间可继续输入下一条消息
        </p>
        <div className="mt-2 h-0.5 w-full overflow-hidden rounded-full bg-raised">
          <div className="compact-progress-bar h-full w-1/3 rounded-full bg-sky-500/80" />
        </div>
      </div>
    );
  }

  if (body.phase === "compacted") {
    const stats = body.stats;
    const badge = stats ? reductionBadge(stats.beforeTokens, stats.afterTokens) : null;
    const ratioPct =
      stats && stats.beforeTokens > 0
        ? Math.min(100, Math.max(0, (stats.afterTokens / stats.beforeTokens) * 100))
        : null;

    return (
      <div
        data-testid="compact-card"
        data-compact-phase="compacted"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="flex items-center gap-2 font-medium text-fg">
            <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-emerald-500" />
            上下文已压缩
          </span>
          <span className="tabular-nums text-fg-subtle">
            {formatDuration(body.startedAt, body.finishedAt)}
          </span>
        </div>
        {stats ? (
          <div className="mt-2 flex flex-col gap-1.5">
            <div className="flex items-baseline justify-between gap-2">
              <span className="text-fg-muted">估算 Token</span>
              <span className="flex items-baseline gap-1.5 tabular-nums text-fg">
                <span>
                  {thousands(stats.beforeTokens)} → {thousands(stats.afterTokens)}
                </span>
                {badge !== null && (
                  <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[11px] font-medium text-[var(--trace-success)]">
                    {badge}
                  </span>
                )}
              </span>
            </div>
            {ratioPct !== null && (
              <div
                data-testid="compact-ratio-bar"
                className="h-1.5 w-full overflow-hidden rounded-full bg-raised"
              >
                <div
                  className="h-full rounded-full bg-emerald-500/80"
                  style={{ width: `${ratioPct}%` }}
                />
              </div>
            )}
            <div className="flex items-baseline justify-between gap-2">
              <span className="text-fg-muted">消息条数</span>
              <span className="tabular-nums text-fg">
                {stats.beforeMessages} 条 → {stats.afterMessages} 条
              </span>
            </div>
          </div>
        ) : (
          <p className="mt-1.5 text-fg-muted">已完成历史摘要整理</p>
        )}
        <p className="mt-2 text-fg-subtle">后续对话将基于压缩后的摘要继续</p>
      </div>
    );
  }

  if (body.phase === "not_reduced") {
    return (
      <div
        data-testid="compact-card"
        data-compact-phase="not_reduced"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center gap-2 font-medium text-fg">
          <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-fg-subtle" />
          无需压缩
        </div>
        <p className="mt-1.5 text-fg-muted">当前对话历史较短，压缩不会减少上下文体积</p>
      </div>
    );
  }

  return (
    <div
      data-testid="compact-card"
      data-compact-phase="failed"
      role="alert"
      className="my-2 w-full max-w-md self-center rounded-lg border border-red-500/35 bg-panel/80 px-3.5 py-2.5 text-xs"
    >
      <div className="flex items-center gap-2 font-medium text-fg">
        <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-red-500" />
        压缩失败
      </div>
      <p className="mt-1.5 whitespace-pre-wrap break-words text-[var(--trace-danger)]">
        {body.error}
      </p>
      {onRetry && (
        <div className="mt-2 flex justify-end">
          <button
            type="button"
            disabled={retryDisabled}
            onClick={onRetry}
            className="rounded-md border border-line-strong px-2.5 py-1 text-xs text-fg hover:bg-raised disabled:opacity-50"
          >
            重试
          </button>
        </div>
      )}
    </div>
  );
}
```

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/components/CompactCard.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/CompactCard.tsx desktop/src/components/CompactCard.test.tsx desktop/src/index.css
git commit -m "feat(desktop): add CompactCard four-state component"
```

---

### Task 4: `MessageInput` 压缩锁定状态与 `ChatView` 渲染/自动滚动接线

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:25-170,308-321,366-418,625-640`
- Modify: `desktop/src/components/MessageInput.test.tsx`
- Modify: `desktop/src/components/ChatView.tsx:144-215,280-350,700-760,1075-1095,1200-1225`
- Modify: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `CompactCard` from `./CompactCard`
- Produces:
  - `MessageInput` prop `compacting?: boolean` (disables click & Enter submit, shows `"压缩中…"`, keeps textarea editable)
  - `ChatView` props `onRetryCompact?: (noticeId: string) => void`, `compactRetryDisabled?: boolean`

- [ ] **Step 1: Write failing tests in `MessageInput.test.tsx` and `ChatView.test.tsx`**

在 `desktop/src/components/MessageInput.test.tsx` 增加：

```tsx
  it("disables submit and shows 压缩中… while compacting, keeping textarea editable", () => {
    const onSend = vi.fn(() => true);
    const onDraftChange = vi.fn();
    renderInput({ compacting: true, value: "next message", onSend, onDraftChange });

    const btn = screen.getByRole("button", { name: "压缩中…" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.disabled).toBe(false);
    fireEvent.change(textarea, { target: { value: "still typing" } });
    expect(onDraftChange).toHaveBeenCalledWith("still typing");

    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).not.toHaveBeenCalled();
  });
```

在 `desktop/src/components/ChatView.test.tsx` 增加：

```tsx
  it("renders compact notice body as CompactCard and forwards retry callback", () => {
    const onRetryCompact = vi.fn();
    const item: NoticeItem = {
      type: "notice",
      id: "local-c1",
      text: "",
      body: {
        kind: "compact",
        phase: "failed",
        startedAt: 1000,
        finishedAt: 2000,
        error: "upstream error",
      },
    };
    render(<ChatView items={[item]} onRetryCompact={onRetryCompact} />);
    expect(screen.getByText("压缩失败")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(onRetryCompact).toHaveBeenCalledWith("local-c1");
  });
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/ChatView.test.tsx`
Expected: FAIL

- [ ] **Step 3: Update `MessageInput.tsx` and `ChatView.tsx`**

1. `desktop/src/components/MessageInput.tsx`:
   - props 增加 `compacting?: boolean`（默认 `false`）。
   - `runSlash` 在调用 `onSlashCommand` 之前先执行 `setPopupOpen(false)`，避免长命令执行期间补全菜单停留在屏幕上。
   - `handleSendClick` 顶部增加 `if (compacting) return;`。
   - `sendDisabled` 增加 `compacting ||`。
   - Send 按钮文字改为 `{compacting ? "压缩中…" : "Send"}`。
2. `desktop/src/components/ChatView.tsx`:
   - 导入 `CompactCard`。
   - `ChatView`、`HistoryWindow`、`LiveTail`、`ChatItem` 透传 `onRetryCompact?: (noticeId: string) => void` 和 `compactRetryDisabled?: boolean`；`ChatItem` 的 memo comparator 加入 `prev.onRetryCompact === next.onRetryCompact && prev.compactRetryDisabled === next.compactRetryDisabled`。
   - `ChatItem` 的 `case "notice"` switch 增加：
     ```tsx
     case "compact":
       return (
         <CompactCard
           body={body}
           onRetry={onRetryCompact ? () => onRetryCompact(item.id) : undefined}
           retryDisabled={compactRetryDisabled}
         />
       );
     ```
   - 自动滚动 `useEffect` 中的 `sentByUser` 扩展为：
     ```ts
     const sentByUser =
       !threadChanged &&
       !firstRun &&
       grew &&
       ((newest?.type === "userMessage" &&
         typeof newest.id === "string" &&
         newest.id.startsWith("local-")) ||
         (newest?.type === "notice" && newest.body?.kind === "compact"));
     ```

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/ChatView.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx \
        desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): wire CompactCard into ChatView and compacting lock into MessageInput"
```

---

### Task 5: `App.tsx` 受理即刻清稿、卡片生命周期管理与端到端测试

**Files:**
- Modify: `desktop/src/App.tsx:3421-3466,4960-5130`
- Modify: `desktop/src/App.test.tsx:2038-2093`

**Interfaces:**
- Consumes: `ThreadCompactResult`, `Session.noticeBody`, `Session.updateNoticeBody`, `ThreadView.compacting`, `ChatView.onRetryCompact`, `MessageInput.compacting`
- Produces: 完整的桌面 `/compact` 端到端行为（立即清稿、卡片就地演进、失败重试、按会话隔离锁）

- [ ] **Step 1: Write/update failing tests in `desktop/src/App.test.tsx`**

在 `desktop/src/App.test.tsx` 中更新并新增 `/compact` 相关测试：

```tsx
  it("clears /compact immediately on submit, renders running card, protects new draft, and updates in place", async () => {
    let resolveCompact!: (value: unknown) => void;
    state.dataSources["thread/compact"] = () =>
      new Promise<unknown>((resolve) => {
        resolveCompact = resolve;
      });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // 请求尚未返回时：输入框已立即清空、对话流已出现压缩中卡片、按钮变为「压缩中…」
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(true),
    );
    expect(textarea.value).toBe("");
    expect(screen.getByText("正在压缩上下文")).toBeTruthy();
    const compactBtn = screen.getByRole("button", { name: "压缩中…" }) as HTMLButtonElement;
    expect(compactBtn.disabled).toBe(true);

    // 压缩期间用户在输入框草拟下一条消息
    fireEvent.change(textarea, { target: { value: "压缩后要问的问题" } });
    expect(textarea.value).toBe("压缩后要问的问题");

    // 服务端返回带量化统计的结果
    await act(async () => {
      resolveCompact({
        status: "compacted",
        beforeMessages: 24,
        afterMessages: 4,
        beforeTokens: 32000,
        afterTokens: 8000,
      });
    });

    await screen.findByText("上下文已压缩");
    expect(screen.getByText("32,000 → 8,000")).toBeTruthy();
    expect(screen.getByText("-75%")).toBeTruthy();
    expect(screen.getByText("24 条 → 4 条")).toBeTruthy();
    // 只有同一张卡片原地更新，不残留 running 态
    expect(screen.queryByText("正在压缩上下文")).toBeNull();
    // 压缩期间的新草稿完好保留
    expect(textarea.value).toBe("压缩后要问的问题");
    // 按钮恢复为 Send
    expect((screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("retries compact in place from a failed CompactCard", async () => {
    let callCount = 0;
    state.dataSources["thread/compact"] = () => {
      callCount += 1;
      if (callCount === 1) return { status: "failed", error: "temporary outage" };
      return {
        status: "compacted",
        beforeMessages: 10,
        afterMessages: 2,
        beforeTokens: 5000,
        afterTokens: 1000,
      };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByText("压缩失败");
    expect(screen.getByText("temporary outage")).toBeTruthy();
    expect(textarea.value).toBe("");

    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    await screen.findByText("上下文已压缩");
    expect(screen.getAllByTestId("compact-card")).toHaveLength(1);
    expect(screen.getByText("5,000 → 1,000")).toBeTruthy();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "clears /compact immediately|retries compact in place"`
Expected: FAIL

- [ ] **Step 3: Implement `runCompact` and wire `App.tsx`**

在 `desktop/src/App.tsx` 中：
1. 定义辅助函数 `extractCompactStats(r: ThreadCompactResult): CompactStats | undefined`，校验四个字段均为 `typeof v === "number" && Number.isFinite(v) && v >= 0`。
2. 抽出 `runCompact = useCallback(async (id: string, opts?: { submittedDraft?: string; retryNoticeId?: string }): Promise<boolean> => { ... }, [...])`：
   - 取 `c = clientRef.current`、`view = store.view(id)`、`session = view.session`。
   - 若 `!c || view.compacting` 返回 `false`。
   - 若当前 turn 运行中（`session.turnActive || view.status === "running" || view.status === "awaiting_approval"`），在非重试路径提示 `/compact 需等待当前任务结束或先 Stop`，返回 `false`。
   - 若远端 `isRemoteClient() && !(await ensureRuntimeActive(id))`：若为重试则更新卡片为 `failed`，否则 `session.notice("运行环境尚未就绪，压缩已取消")`，返回 `false`。
   - **受理即刻清稿**：若 `opts?.submittedDraft !== undefined && store.peek(id)?.draft === opts.submittedDraft`，立即 `store.setDraft(id, "")`。
   - `view.compacting = true`。
   - `const startedAt = Date.now();`
   - 若 `opts?.retryNoticeId` 存在且 `session.updateNoticeBody(opts.retryNoticeId, { kind: "compact", phase: "running", startedAt })` 成功，则复用该 `noticeId`；否则 `noticeId = session.noticeBody({ kind: "compact", phase: "running", startedAt })`。
   - 立即 `force((v) => v + 1)`。
   - `try` 请求 `thread/compact` 并按 `compacted` / `not_reduced` / `failed` / `catch` 调用 `session.updateNoticeBody(noticeId, ...)`；`compacted` 时调用 `store.resetPagination(id)`。
   - `finally` 中 `view.compacting = false; force((v) => v + 1);`。
3. `onSlashCommand` 的 `case "compact"` 直接委托 `runCompact(id, { submittedDraft })`，并在末尾跳过二次清稿（或直接 `return await runCompact(id, { submittedDraft })`）。
4. 传给 `ChatView`：`onRetryCompact={handleRetryCompact}`、`compactRetryDisabled={Boolean(current?.compacting || current?.session.turnActive)}`。
5. 传给 `MessageInput`：`compacting={conversation.kind === "main" ? (current?.compacting ?? false) : false}`。

- [ ] **Step 4: Run full frontend test suite & build**

Run: `cd desktop && npm test && npm run build`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): clear /compact immediately and drive in-place CompactCard lifecycle"
```

---

### Task 6: 视觉截图验收（`ui-screenshot`）与项目进度同步

**Files:**
- Modify: `desktop/src/shots/`（按现有 shot fixture 模式增加 `compact-card` fixture 或在现有 `session-view` 覆盖四态）
- Modify: `docs/project-management/desktop.md`（若该模块文件记录了 `/compact` 或卡片条目则同步更新）

- [ ] **Step 1: Add screenshot fixture for `CompactCard` four states**

查看 `desktop/src/shots/` 现有 fixture 登记方式，新增包含 `running`、`compacted`（带量化统计）、`not_reduced`、`failed` 四态的展示页，并分别在浅色和深色主题下运行：

Run:
```bash
cd desktop && npm run shot -- --page compact-card --theme dark --viewport 700x900
cd desktop && npm run shot -- --page compact-card --theme light --viewport 700x900
```

- [ ] **Step 2: Visually inspect screenshots via `view_image`**

确认：
- 深色与浅色主题下四态卡片文字对比度清晰；
- 量化数字右对齐、比例条与徽标无错位或换行溢出；
- 失败态长错误信息正常折行、重试按钮位置协调。

- [ ] **Step 3: Run final verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server compact
cd ../desktop && npm test && npm run build
```
Expected: 全部 PASS

- [ ] **Step 4: Commit**

```bash
git add desktop/src/shots/ docs/project-management/
git commit -m "test(desktop): add CompactCard screenshot fixture and verify four states"
```
