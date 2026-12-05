# 手机端顶部安全区配色对齐正文与菜单按钮去衬底 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让手机端顶部安全区背景色与正文一致（`var(--surface)`，同时底部安全区保持 `var(--panel)`），并去掉左上角浮层菜单按钮的衬底色块（`bg-panel/80`）。

**Architecture:** 仅修改 `desktop/src/index.css` 的手机端 `body` 背景规则与 `desktop/src/App.tsx` 中手机端抽屉开关按钮的 className，并同步更新对应的静态布局门禁测试和组件单测。不改动 DOM 结构、盒模型几何或桌面端样式。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Vite

## Global Constraints

- 所有 CSS 改动必须严格限定在 `[data-mobile="true"]` 选择器下，桌面端布局与配色逐字节不变。
- 不改动 `body` / `#root` / `.app-shell` 的高度与安全区 `padding` 盒模型几何，不影响抽屉（`.app-sidebar`）、设置全屏页、扫码/配对页等 `position: fixed` 浮层。
- 不修改 `desktop/index.html`。
- 不引入新依赖、不新增 CSS token。

---

### Task 1: 手机端顶部安全区背景色对齐正文、底部保持面板色

**Files:**
- Modify: `desktop/src/index.css:258-271`
- Test: `desktop/src/mobileLayout.test.ts:76-81`

**Interfaces:**
- Consumes: CSS 变量 `--surface`、`--panel`（定义于 `desktop/src/index.css`）
- Produces: `[data-mobile="true"] body` 的 `background: linear-gradient(to bottom, var(--surface) 50%, var(--panel) 50%);`

- [ ] **Step 1: 更新 `mobileLayout.test.ts` 中的测试断言（TDD 红灯）**

在 `desktop/src/mobileLayout.test.ts:76-81`，将原有测试：

```ts
  it("tints the safe-area bands so they read as panel, not as a void", () => {
    // 上下两条安全区留白必须由 `body` 自己铺色。不铺色时它们是**没有背景**的区域，
    // 深色主题下就是两条很长的黑边——正是用户报的「上下黑边太长」。`--panel` 与
    // 底部 `MessageInput` / `StatusBar` 同色，留白与面板接成一片，看不出边界。
    expect(css()).toMatch(/\[data-mobile="true"\]\s+body\s*\{[^}]*background:\s*var\(--panel\)/);
  });
```

替换为：

```ts
  it("matches top safe area to surface and keeps bottom safe area as panel", () => {
    // 上下两条安全区留白由 `body` 自己铺色：上半部分与正文 `.app-shell` 的 `--surface`
    // 对齐，避免顶部出现一条与正文断层的色带；下半部分保持 `--panel`，与底部
    // `MessageInput` / `StatusBar` 接成一片。50% 处的分界线完全被满屏 `.app-shell` 遮住。
    expect(css()).toMatch(
      /\[data-mobile="true"\]\s+body\s*\{[^}]*background:\s*linear-gradient\(\s*to bottom,\s*var\(--surface\)\s+50%,\s*var\(--panel\)\s+50%\s*\)/,
    );
  });
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop && npx vitest run src/mobileLayout.test.ts`
Expected: FAIL，`matches top safe area to surface and keeps bottom safe area as panel` 不匹配（当前 CSS 仍是 `background: var(--panel);`）。

- [ ] **Step 3: 修改 `desktop/src/index.css` 的手机端 `body` 背景**

在 `desktop/src/index.css:258-271`，将：

```css
[data-mobile="true"] body {
  /* 先给旧 webview 一个 `100vh` 回退，再让支持 `dvh` 的用动态可视高度覆盖：只写
   * `100dvh` 时，Safari < 15.4 会因不认识该单位而落到 `height: auto`，比原来更糟。 */
  height: 100vh;
  height: 100dvh;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  overflow: hidden;
  /* 上下两条安全区留白由 `body` 自己铺色，而不是露出透明的空洞：iPhone 上
   * 那 59pt / 34pt 才会呈现为与底部面板同色的连续区域，而不是"两条黑边"。
   * `background-color` 默认铺满整个 border-box（含 padding 区），`--panel`
   * 与 `MessageInput` / `StatusBar` 的底色一致，接缝因此不可见。 */
  background: var(--panel);
}
```

替换为：

```css
[data-mobile="true"] body {
  /* 先给旧 webview 一个 `100vh` 回退，再让支持 `dvh` 的用动态可视高度覆盖：只写
   * `100dvh` 时，Safari < 15.4 会因不认识该单位而落到 `height: auto`，比原来更糟。 */
  height: 100vh;
  height: 100dvh;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  overflow: hidden;
  /* 上下两条安全区留白由 `body` 自己铺色，而不是露出透明的空洞：
   * 上半部分取 `--surface` 与正文 `.app-shell` 融为一体，下半部分取 `--panel`
   * 与底部 `MessageInput` / `StatusBar` 接成一片；50% 处的交界线完全被满屏
   * `.app-shell` 盖住，不可见。 */
  background: linear-gradient(to bottom, var(--surface) 50%, var(--panel) 50%);
}
```

- [ ] **Step 4: 运行单测确认通过**

Run: `cd desktop && npx vitest run src/mobileLayout.test.ts`
Expected: PASS，全部用例通过。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/index.css desktop/src/mobileLayout.test.ts
git commit -m "fix(desktop): match mobile top safe-area background to surface"
```

---

### Task 2: 手机端左上角菜单按钮去掉衬底色块

**Files:**
- Modify: `desktop/src/App.tsx:5478-5483`
- Test: `desktop/src/App.test.tsx:4165-4176`

**Interfaces:**
- Consumes: `App.tsx` 中 `aria-label="会话列表"` 按钮
- Produces: 无背景填充类（无 `bg-*`）的透明浮层抽屉开关按钮

- [ ] **Step 1: 在 `App.test.tsx` 补充菜单按钮无衬底色块断言（TDD 红灯）**

在 `desktop/src/App.test.tsx:4165-4176` 的 `floats the toggle over the chat column instead of a fixed rail` 用例末尾增加断言：

```tsx
  it("floats the toggle over the chat column instead of a fixed rail", async () => {
    asRemote();
    render(<App />);
    const toggle = await screen.findByLabelText("会话列表");
    // 浮在主列内（.app-main），而不是一条 in-flow、通栏高的竖条列。
    expect(toggle.closest(".app-main")).not.toBeNull();
    expect(toggle.className).toContain("absolute");
    // 手机端唯一会话入口：44px 触控目标（Apple HIG）不能丢。
    expect(toggle.className).toContain("size-11");
    // 菜单按钮不带衬底色块，直接透明浮在正文背景上。
    expect(toggle.className).not.toMatch(/\bbg-/);
    // 收起态：抽屉未打开时按钮必须报 aria-expanded="false"。
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "floats the toggle over the chat column"`
Expected: FAIL，`toggle.className` 仍包含 `bg-panel/80`。

- [ ] **Step 3: 修改 `desktop/src/App.tsx` 移除 `bg-panel/80`**

在 `desktop/src/App.tsx:5482`，将：

```tsx
                className="absolute left-1 top-1 z-10 flex size-11 items-center justify-center rounded-md bg-panel/80 text-fg-muted hover:text-fg"
```

替换为：

```tsx
                className="absolute left-1 top-1 z-10 flex size-11 items-center justify-center rounded-md text-fg-muted hover:text-fg"
```

- [ ] **Step 4: 运行单测与前端构建确认通过**

Run: `cd desktop && npx vitest run src/mobileLayout.test.ts src/App.test.tsx -t "floats the toggle over the chat column|matches top safe area" && npm run build`
Expected: 全部测试 PASS，且 `tsc && vite build` 成功退出码 0。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "fix(desktop): remove background fill from mobile menu toggle button"
```

---

### Task 3: 全量桌面单测验证

**Files:**
- 无文件修改

- [ ] **Step 1: 运行 `desktop` 全量单测**

Run: `cd desktop && npm test`
Expected: 全部单测通过，0 failures。
