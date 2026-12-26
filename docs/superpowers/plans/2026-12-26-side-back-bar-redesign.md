# `/side` 返回栏重设计 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `SideBackBar` 从绑定侧栏宽度的左上角矩形块重设计为与聊天正文 `max-w-3xl` 对齐的轻量顶部上下文栏（SVG 返回按钮 + 面包屑父标题 + 右侧 `/side` 徽标）。

**Architecture:** 仅改造 `desktop/src/components/SideBackBar.tsx` 及其单测 `desktop/src/components/SideBackBar.test.tsx`，移除对 `sidebarWidth` 外部 store 的订阅，保持 `SideBackBar` 对外 props（`parentTitle`、`onBack`）与 `MainLayout.tsx` 集成契约不变。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (语义色 token), Vitest + Testing Library.

## Global Constraints

- 保持 `SideBackBar` props 签名 `{ parentTitle: string | null; onBack: () => void }` 不变。
- 复用现有 i18n key：`chat.side.back`、`chat.side.backTitle`、`chat.side.backTitleNoParent`，不新增 i18n key。
- 仅使用语义色 token（`border-line`、`bg-panel`、`bg-raised`、`text-fg`、`text-fg-muted`、`text-fg-subtle`、`text-fg-faint`、`ring-line-strong`），不写字面色阶，确保深浅双主题可用。
- 返回按钮的 `aria-label` 必须恒为 `t("chat.side.back")`（不拼接父标题），保证 `App.test.tsx` 与无障碍定位稳定。
- 不修改 `desktop/src/lib/sidebarWidth.ts` 及其导出。
- 提交前在 `yi-agent-rs/` 下跑通 `cargo fmt --all` 与 `just ci`。

---

### Task 1: 重构 `SideBackBar` 单元测试与组件实现

**Files:**
- Modify: `desktop/src/components/SideBackBar.test.tsx`
- Modify: `desktop/src/components/SideBackBar.tsx`

**Interfaces:**
- Consumes: `useI18n` from `../lib/i18n`
- Produces: `export function SideBackBar({ parentTitle, onBack }: { parentTitle: string | null; onBack: () => void })`

- [ ] **Step 1: 更新 `desktop/src/components/SideBackBar.test.tsx` 以覆盖新设计契约**

将 `desktop/src/components/SideBackBar.test.tsx` 替换为：

```tsx
/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, cleanup, act } from "@testing-library/react";
import { SideBackBar } from "./SideBackBar";
import {
  MAX_SIDEBAR_WIDTH,
  publishSidebarWidth,
  resetSidebarWidthForTest,
} from "../lib/sidebarWidth";

afterEach(() => {
  cleanup();
  resetSidebarWidthForTest();
});

describe("SideBackBar", () => {
  it("is a real, clickable control with an accessible name and SVG icon", () => {
    const onBack = vi.fn();
    render(<SideBackBar parentTitle={null} onBack={onBack} />);

    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.querySelector("svg")).not.toBeNull();
    expect(button.textContent).not.toContain("←");
    expect(button.getAttribute("title")).toBe("退出旁问并回到主会话");

    button.click();
    expect(onBack).toHaveBeenCalledTimes(1);
  });

  it("renders a full-width context bar aligned to max-w-3xl with a /side badge", () => {
    const { container } = render(<SideBackBar parentTitle={null} onBack={() => {}} />);

    const header = container.querySelector("[data-side-back-bar]");
    expect(header?.tagName).toBe("HEADER");
    expect(header?.className).toContain("border-b");
    expect(header?.querySelector(".max-w-3xl")).not.toBeNull();

    const badge = container.querySelector("[data-side-badge]");
    expect(badge?.textContent).toBe("/side");
  });

  it("shows the parent title as a breadcrumb item when known, and omits it when null", () => {
    const { container, rerender } = render(
      <SideBackBar parentTitle={null} onBack={() => {}} />,
    );
    expect(container.querySelector("[data-side-parent-title]")).toBeNull();

    rerender(<SideBackBar parentTitle="修复登录超时" onBack={() => {}} />);
    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.getAttribute("title")).toBe(
      "退出旁问并回到主会话：修复登录超时",
    );

    const parentTitle = container.querySelector("[data-side-parent-title]");
    expect(parentTitle?.textContent).toBe("修复登录超时");
    expect(parentTitle?.getAttribute("title")).toBe("修复登录超时");
    expect(parentTitle?.className).toContain("truncate");
  });

  it("keeps a stable accessible name even when the parent title is long", () => {
    const long = "一条非常非常长的父会话标题".repeat(6);
    render(<SideBackBar parentTitle={long} onBack={() => {}} />);

    expect(screen.getByRole("button", { name: "返回主会话" })).toBeTruthy();
    expect(screen.getByText(long)).toBeTruthy();
  });

  it("decouples button width from sidebar resizing", () => {
    render(<SideBackBar parentTitle={null} onBack={() => {}} />);

    act(() => publishSidebarWidth(MAX_SIDEBAR_WIDTH));

    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.style.width).toBe("");
  });
});
```

- [ ] **Step 2: 运行单测确认按预期失败（TDD 红灯）**

Run: `cd desktop && npx vitest run src/components/SideBackBar.test.tsx`
Expected: FAIL（旧实现仍渲染 `←`、无 `header[data-side-back-bar]`、无 `[data-side-badge]` 且设置了 `button.style.width`）。

- [ ] **Step 3: 实现新版 `desktop/src/components/SideBackBar.tsx`**

将 `desktop/src/components/SideBackBar.tsx` 替换为：

```tsx
/**
 * 旁支视图顶部的轻量上下文返回栏。
 *
 * 为什么需要它：旁支曾经只有 `/back` 这一个出口，提示只写在
 * `MessageInput` 的 placeholder 与状态栏文本里——placeholder 一被用户打字就
 * 盖住，GUI 上等于没有出口。
 *
 * 视觉语言：与正文 `ChatView` 的 `max-w-3xl` 列宽左右对齐，采用与子 agent /
 * 进程详情页一致的轻量顶部上下文栏（细底边 + 左侧 ghost 返回按钮与面包屑父标题 +
 * 右侧 `/side` 语境徽标），不再绑定侧栏宽度。
 *
 * 它**只**表达一件事：退出旁支、回到父会话。退出就是销毁：这一轮回答会被
 * 取消，本次旁问的正文、草稿与用量随之丢弃，下次进入是全新环境
 * （spec §4.3）。/back 与 /side-close 是同一件事，没有「返回但保留」。
 */
import { useI18n } from "../lib/i18n";

export function SideBackBar({
  parentTitle,
  onBack,
}: {
  /** 父会话标题；未知（列表还没到）时传 `null`，此时只显示返回动作与 `/side` 标识。 */
  parentTitle: string | null;
  /**
   * 退出旁支、回到父视图。
   *
   * 本地视图立刻切走（不等网络），并补发一次精确的 `side/exit` 请宿主销毁
   * 这一代；发不出去就留成待补发的退出意图，不会把正文带回来。
   */
  onBack: () => void;
}) {
  const { t } = useI18n();

  return (
    <header
      data-side-back-bar=""
      className="shrink-0 border-b border-line/70 px-4 py-2"
    >
      <div className="mx-auto flex w-full max-w-3xl items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-1.5">
          <button
            type="button"
            // 无障碍名只用动作本身，不含父标题：读屏念出「返回主会话：某个标题」
            // 太长，而标题在右侧面包屑与悬停提示里可见。
            aria-label={t("chat.side.back")}
            title={
              parentTitle
                ? t("chat.side.backTitle", { title: parentTitle })
                : t("chat.side.backTitleNoParent")
            }
            onClick={onBack}
            className="inline-flex shrink-0 -ml-2 items-center gap-1.5 rounded-lg px-2 py-1 text-sm font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-line-strong"
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.75"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="size-4 shrink-0"
              aria-hidden="true"
            >
              <path d="M9.75 3.75 5.5 8l4.25 4.25" />
            </svg>
            <span className="shrink-0">{t("chat.side.back")}</span>
          </button>
          {parentTitle ? (
            <>
              <span aria-hidden="true" className="shrink-0 text-xs text-fg-faint">
                /
              </span>
              <span
                data-side-parent-title=""
                title={parentTitle}
                className="min-w-0 truncate text-xs text-fg-subtle"
              >
                {parentTitle}
              </span>
            </>
          ) : null}
        </div>
        <span
          data-side-badge=""
          className="shrink-0 rounded-full border border-line bg-panel/80 px-2 py-0.5 font-mono text-[11px] leading-4 text-fg-subtle"
        >
          /side
        </span>
      </div>
    </header>
  );
}
```

- [ ] **Step 4: 运行单测确认全部通过（TDD 绿灯）**

Run: `cd desktop && npx vitest run src/components/SideBackBar.test.tsx`
Expected: PASS（5 passed）。

- [ ] **Step 5: 提交组件改造**

```bash
git add desktop/src/components/SideBackBar.tsx desktop/src/components/SideBackBar.test.tsx
git commit -m "feat(desktop): redesign /side back bar as lightweight context header"
```

---

### Task 2: 回归验证与类型/CI 检查

**Files:**
- Verify: `desktop/src/components/SideBackBar.tsx`
- Verify: `desktop/src/App.test.tsx`

- [ ] **Step 1: 运行桌面端类型检查与相关测试**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/components/SideBackBar.test.tsx src/App.test.tsx`
Expected: 0 TypeScript errors，全部测试通过。

- [ ] **Step 2: 运行仓库统一 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全绿通过。
