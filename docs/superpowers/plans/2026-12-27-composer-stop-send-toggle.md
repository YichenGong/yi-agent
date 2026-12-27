# 主会话输入框运行中 Stop / Send 单按钮切换与图标改造 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在主会话 `turnActive` 期间将桌面与手机端右侧主动作区统一为单按钮槽位（无输入显示 Stop、有输入切换为 Send），并将 Stop 按钮改造为与发送按钮同尺寸的圆形实心方块图标按钮（浅色黑底白块、深色白底黑块）。

**Architecture:** 在纯函数策略层 `sideInputPolicy` 中将主会话运行中空输入返回 `stop` 的规则统一覆盖桌面端；在 `index.css` 中更新 `--stop-bg`/`--stop-hover`/`--stop-fg` 语义 token 并通过 `themeContrast.test.ts` 锁定深浅双主题对比度；在 `MessageInput.tsx` 中抽取统一的 `32×32` 圆形图标 `stopButton` 并在桌面与手机端复用单一动作槽位判定 `showStop`。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme` semantic tokens), Vitest + Testing Library (`desktop/`).

## Global Constraints

- 所有组件样式**严禁**使用字面 Tailwind `neutral` 色阶（如 `bg-neutral-900`），必须使用 `index.css` 中的语义 token，否则 `desktop/src/lib/themeTokens.test.ts` 会失败。
- `Stop` 按钮必须保持 `aria-label={t("input.stop")}` 与 `title={t("input.stop")}`，确保 `getByRole("button", { name: /^stop$/i })` 命中且无可见文本撑破圆形。
- `Stop` 按钮尺寸固定为 `h-8 w-8 shrink-0 rounded-full`，与 `sendButton` 完全一致，切换时不得引起工具栏抖动。
- 深色主题（`:root`）下 `--stop-bg: #f3f5f8`、`--stop-hover: #dce1e9`、`--stop-fg: #0e1013`；浅色主题（`[data-theme="light"]`）下 `--stop-bg: #111318`、`--stop-hover: #262b34`、`--stop-fg: #ffffff`。
- 不修改任何后端 Rust 代码、RPC 协议或快捷键（`Cmd+.` 中断行为保持不变）；旁支会话（`view: "side"`）运行中仍保持仅显示 Stop。

---

### Task 1: 统一 `sideInputPolicy` 主会话运行中空输入策略

**Files:**
- Modify: `desktop/src/lib/sideCommands.ts:153-162`
- Test: `desktop/src/lib/sideCommands.test.ts:87-130`

**Interfaces:**
- Consumes: `SideInputPolicyInput` / `SideInputDecision` (`desktop/src/lib/sideCommands.ts`)
- Produces: `sideInputPolicy(input)` 在 `input.view === "main" && input.running` 且 `input.text.trim() === "" && input.attachmentCount === 0` 时，无论 `platform` 为 `"desktop"` 还是 `"mobile"`，均返回 `{ action: "stop" }`。

- [ ] **Step 1: 在 `sideCommands.test.ts` 中为桌面主会话运行中空稿/纯空格/附件补充失败测试**

在 `desktop/src/lib/sideCommands.test.ts` 的 `describe("sideInputPolicy: main view", ...)` 中，将 `sends ordinary text to the parent on desktop while running` 后新增以下用例：

```ts
  it("returns stop on a running desktop parent when input is empty or whitespace without attachments", () => {
    const desktop = base({ platform: "desktop", view: "main", running: true });
    expect(sideInputPolicy({ ...desktop, text: "" })).toEqual({ action: "stop" });
    expect(sideInputPolicy({ ...desktop, text: "   \n\t  " })).toEqual({ action: "stop" });
  });

  it("allows mid-turn main send on desktop when attachments are pending with empty text", () => {
    expect(
      sideInputPolicy(
        base({ platform: "desktop", view: "main", running: true, text: "", attachmentCount: 1 }),
      ),
    ).toEqual({ action: "sendMain" });
  });
```

- [ ] **Step 2: 运行策略测试确认新用例失败**

Run: `cd desktop && npx vitest run src/lib/sideCommands.test.ts`
Expected: FAIL — `returns stop on a running desktop parent when input is empty or whitespace without attachments` 期望 `{ action: "stop" }` 但得到 `{ action: "sendMain" }`。

- [ ] **Step 3: 修改 `desktop/src/lib/sideCommands.ts` 统一主会话运行中空输入策略**

将 `desktop/src/lib/sideCommands.ts` 第 153-161 行修改为：

```ts
  if (input.running) {
    // 主视图运行中（桌面与手机统一）：没有有效输入（空或纯空格且无附件）时显示 Stop；
    // 一旦有文字或附件就切换为发送——上层按既有 `turn/interject` 投递。
    if (input.text.trim() === "" && input.attachmentCount === 0) {
      return { action: "stop" };
    }
  }
  return { action: "sendMain" };
```

同时更新顶部 `SideInputAction` 注释（第 44 行）中 `stop` 的说明，去除「或手机主视图」的平台限定。

- [ ] **Step 4: 重新运行策略测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/sideCommands.test.ts`
Expected: PASS（所有用例通过）。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/lib/sideCommands.ts desktop/src/lib/sideCommands.test.ts
git commit -m "feat(desktop): return stop action for empty desktop mid-turn input"
```

---

### Task 2: 更新 Stop 按钮深浅主题语义 Token 与对比度门禁

**Files:**
- Modify: `desktop/src/index.css:93-95,180-182,237-239`
- Test: `desktop/src/themeContrast.test.ts:136-140`

**Interfaces:**
- Consumes: `desktop/src/index.css` 中 `:root`、`[data-theme="light"]`、`@theme` 区块
- Produces: Tailwind 工具类 `bg-stop-bg`、`hover:bg-stop-hover`、`text-stop-fg`（深色主题白底黑块、浅色主题黑底白块）

- [ ] **Step 1: 在 `desktop/src/themeContrast.test.ts` 中编写深浅主题 Stop 按钮对比度测试**

将 `desktop/src/themeContrast.test.ts` 第 136-140 行替换为：

```ts
  it("light: YOLO pill foreground/background reaches 4.5:1", () => {
    expect(contrast(light["--yolo-fg"], light["--yolo-bg"])).toBeGreaterThanOrEqual(FLOOR);
  });

  for (const theme of themes) {
    it(`${theme.name}: Stop icon button reaches ${FLOOR}:1 on bg, hover, and --surface`, () => {
      const bg = theme.tokens["--stop-bg"];
      const hover = theme.tokens["--stop-hover"];
      const fg = theme.tokens["--stop-fg"];
      expect(bg, `${theme.name} missing --stop-bg`).toMatch(/^#[0-9a-f]{6}$/);
      expect(hover, `${theme.name} missing --stop-hover`).toMatch(/^#[0-9a-f]{6}$/);
      expect(fg, `${theme.name} missing --stop-fg`).toMatch(/^#[0-9a-f]{6}$/);
      expect(contrast(fg, bg)).toBeGreaterThanOrEqual(FLOOR);
      expect(contrast(fg, hover)).toBeGreaterThanOrEqual(FLOOR);
      expect(contrast(bg, theme.tokens["--surface"])).toBeGreaterThanOrEqual(FLOOR);
    });
  }
```

- [ ] **Step 2: 运行对比度测试确认失败**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL — `dark missing --stop-bg` / `light missing --stop-hover`（旧 `--stop-bg` 在深色主题为 `rgb(...)` 且缺少 `--stop-hover`）。

- [ ] **Step 3: 更新 `desktop/src/index.css` 中的 Stop 语义 Token**

1. `:root` 块（约第 93-95 行）改为：
```css
  /* Stop 圆形图标按钮：深色主题白底黑方块，浅色主题黑底白方块 */
  --stop-bg: #f3f5f8;
  --stop-hover: #dce1e9;
  --stop-fg: #0e1013;
```

2. `[data-theme="light"]` 块（约第 180-182 行）改为：
```css
  --stop-bg: #111318;
  --stop-hover: #262b34;
  --stop-fg: #ffffff;
```

3. `@theme` 块（约第 237-239 行）改为：
```css
  --color-stop-bg: var(--stop-bg);
  --color-stop-hover: var(--stop-hover);
  --color-stop-fg: var(--stop-fg);
```

- [ ] **Step 4: 运行主题与语义 Token 测试确认全绿**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts src/lib/themeTokens.test.ts`
Expected: PASS（两个测试文件全部通过）。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts
git commit -m "style(desktop): add high-contrast light/dark semantic tokens for stop icon button"
```

---

### Task 3: 在 `MessageInput` 中实现单按钮切换与圆形方块 Stop 按钮

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:940-986,1372-1444`
- Test: `desktop/src/components/MessageInput.test.tsx:334-356,429-468`

**Interfaces:**
- Consumes: `sideInputPolicy`（Task 1）、`bg-stop-bg` / `hover:bg-stop-hover` / `text-stop-fg`（Task 2）
- Produces: `MessageInput` 在桌面与手机端共享 `stopButton` 与 `showStop = turnActive && (isSideView || policy.action === "stop")`

- [ ] **Step 1: 更新并补充 `desktop/src/components/MessageInput.test.tsx` 中的断言与单按钮切换用例**

1. 第 353-356 行（`wraps and constrains the toolbar at desktop viewports when the main column is squeezed`）：圆形图标按钮无文字，去掉对 `whitespace-nowrap` 的旧断言，保留 `shrink-0` 并校验 `rounded-full`：
```ts
    const stop = screen.getByRole("button", { name: /stop/i });
    expect(stop.className.split(/\s+/)).toContain("shrink-0");
    expect(stop.className.split(/\s+/)).toContain("rounded-full");
```

2. 第 429-468 行（`describe("typing while a turn is running", ...)`）替换为以下测试，覆盖桌面端单按钮切换（空稿 -> Stop、纯空格 -> Stop、输入 -> Send、点击 Send -> 触发 `onSend` 且不触发 `onInterrupt`、清稿 -> 回到 Stop、附件 -> Send、空稿 Enter -> 无操作）以及新圆形方块 Stop 图标样式（桌面与手机）：

```tsx
    it("toggles between Stop and Send on desktop running turn based on input", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      renderInput({ turnActive: true, onSend, onInterrupt, value: "" });

      // 无输入：只显示 Stop，不显示 Send。
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /^stop$/i }));
      expect(onInterrupt).toHaveBeenCalledTimes(1);

      const textarea = screen.getByRole("textbox");
      // 纯空格：仍视为无输入，保持 Stop。
      fireEvent.change(textarea, { target: { value: "   " } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();

      // 输入内容：Stop 切换为 Send，点击发送不触发中断。
      fireEvent.change(textarea, { target: { value: "additional detail" } });
      expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
      expect(onSend).toHaveBeenCalledWith("additional detail");
      expect(onInterrupt).toHaveBeenCalledTimes(1);

      // 删空内容：Send 切回 Stop。
      fireEvent.change(textarea, { target: { value: "" } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
    });

    it("switches Stop to Send on desktop running turn when attachments are pending with empty text", () => {
      const onSend = vi.fn(async () => false);
      renderInput({
        turnActive: true,
        onSend,
        value: "",
        attachments: [{ path: "/tmp/note.pdf", name: "note.pdf", size: 12, kind: "document" }],
      });
      expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
      const sendBtn = screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement;
      expect(sendBtn.disabled).toBe(false);
      fireEvent.click(sendBtn);
      expect(onSend).toHaveBeenCalledWith("");
    });

    it("styles the Stop button as a circular square-icon button on desktop", () => {
      renderInput({ turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.className).toContain("rounded-full");
      expect(stop.className).toContain("h-8");
      expect(stop.className).toContain("w-8");
      expect(stop.className).toContain("bg-stop-bg");
      expect(stop.className).toContain("hover:bg-stop-hover");
      expect(stop.className).toContain("text-stop-fg");
      expect(stop.textContent).toBe("");
      expect(stop.getAttribute("aria-label")).toBe("Stop");
      expect(stop.getAttribute("title")).toBe("Stop");
      expect(stop.querySelector("svg rect")).not.toBeNull();
    });

    it("uses the same circular square-icon Stop button on mobile", () => {
      renderInput({ isMobile: true, turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.className).toContain("rounded-full");
      expect(stop.className).toContain("bg-stop-bg");
      expect(stop.className).toContain("text-stop-fg");
      expect(stop.className).toContain("max-md:ml-auto");
      expect(stop.textContent).toBe("");
      expect(stop.querySelector("svg rect")).not.toBeNull();
    });

    it("does nothing on an empty Enter mid-turn and keeps only Stop enabled", () => {
      const onInterrupt = vi.fn();
      const onSend = vi.fn(async () => true);
      renderInput({ turnActive: true, onInterrupt, onSend });
      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
      expect(onInterrupt).not.toHaveBeenCalled();
      expect(onSend).not.toHaveBeenCalled();
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect((screen.getByRole("button", { name: /^stop$/i }) as HTMLButtonElement).disabled).toBe(false);
    });
```

- [ ] **Step 2: 运行 `MessageInput.test.tsx` 确认新测试失败**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL — 桌面运行中同时渲染了 Send 与 Stop，且 Stop 仍为旧胶囊样式带文字。

- [ ] **Step 3: 修改 `desktop/src/components/MessageInput.tsx`**

1. 在 `sendButton` 之后（约第 985 行后）定义共用的 `stopButton` 与 `showStop`：

```tsx
  // 停止按钮与发送按钮共享同一 32×32 圆形槽位，仅绘制居中圆角实心方块（浅色黑底白块、
  // 深色自动反色为白底黑块），通过 `aria-label` / `title` 保留 `"Stop"` 可访问名称。
  const stopLabel = t("input.stop");
  const stopButton = (
    <button
      type="button"
      onClick={onInterrupt}
      disabled={stopDisabled}
      aria-label={stopLabel}
      title={stopLabel}
      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-stop-bg text-stop-fg transition-colors hover:bg-stop-hover disabled:cursor-not-allowed disabled:opacity-50 max-md:ml-auto"
    >
      <svg
        viewBox="0 0 16 16"
        aria-hidden="true"
        className="h-3.5 w-3.5 shrink-0"
      >
        <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
      </svg>
    </button>
  );
  const showStop = turnActive && (isSideView || policy.action === "stop");
```

2. 将第 1372-1443 行的主动作按钮渲染替换为：

```tsx
              {/*
               * 主动作槽位（桌面与手机统一）：
               * 1. 旁支运行中 → Stop（旁支不插话、不排队）。
               * 2. 主会话运行中且无有效输入（空稿/纯空格且无附件）→ Stop。
               * 3. 手机端且有一条可执行旁支命令 → 「执行命令」。
               * 4. 其余情况 → Send（主会话运行中有输入即切换为 Send，走 turn/interject；
               *    发送清稿或删空后自动切回 Stop）。
               */}
              {showStop ? (
                stopButton
              ) : isMobile && hasSideCommand ? (
                <button
                  type="button"
                  onClick={handleSendClick}
                  disabled={disabled || compacting}
                  className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50 max-md:ml-auto"
                >
                  {t("input.runCommand")}
                </button>
              ) : (
                sendButton
              )}
```

- [ ] **Step 4: 运行 `MessageInput.test.tsx` 确认通过**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: PASS（全部通过）。

- [ ] **Step 5: 提交 Task 3**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): toggle composer stop/send in single circular icon slot"
```

---

### Task 4: 全量前端回归验证与构建检查

**Files:**
- Verify: `desktop/src/App.test.tsx` 及 `desktop` 全量测试与 `tsc && vite build`

**Interfaces:**
- Consumes: Task 1–3 的全部改动
- Produces: 经过完整单元测试、集成测试与构建校验的可交付分支

- [ ] **Step 1: 运行 `desktop` 全量测试**

Run: `cd desktop && npm test`
Expected: PASS（所有测试套件全绿；若 `App.test.tsx` 中有旧测试在 `turnActive: true` 且空稿时断言同时存在 Send，按新契约修正并在本步复跑至全绿）。

- [ ] **Step 2: 运行前端类型检查与生产构建**

Run: `cd desktop && npm run build`
Expected: PASS（`tsc && vite build` 零错误）。

- [ ] **Step 3: 核对 `git status` 与改动范围**

Run: `git status --short && git diff --stat main...HEAD`
Expected: 仅包含 `desktop/src/lib/sideCommands.ts`、`desktop/src/lib/sideCommands.test.ts`、`desktop/src/index.css`、`desktop/src/themeContrast.test.ts`、`desktop/src/components/MessageInput.tsx`、`desktop/src/components/MessageInput.test.tsx`（及若需同步调整的 `desktop/src/App.test.tsx`），无多余变更。
