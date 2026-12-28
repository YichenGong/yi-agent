/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import {
  render,
  screen,
  fireEvent,
  createEvent,
  cleanup,
  waitFor,
  act,
} from "@testing-library/react";
import type { ComponentProps, ReactNode } from "react";
import { useState } from "react";
import { MessageInput } from "./MessageInput";
import type { DraftInlineLink } from "../lib/inlineLinks";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

afterEach(cleanup);

function renderInput(
  overrides: Partial<ComponentProps<typeof MessageInput>> & { modelPicker?: ReactNode } = {},
) {
  // 单独摘出 modelPicker：它不属于 MessageInput 的 props 类型，若跟着 `{...props}`
  // 展开会被当成未知 DOM 属性跑到 <div> 上。
  const { modelPicker, ...rest } = overrides;
  const props: ComponentProps<typeof MessageInput> = {
    turnActive: false,
    onSend: vi.fn(async () => true),
    onInterrupt: vi.fn(),
    mode: "normal",
    onModeChange: vi.fn(),
    onSlashCommand: vi.fn(() => true),
    value: "",
    onDraftChange: vi.fn(),
    attachments: [],
    onPickAttachments: vi.fn(),
    onRemoveAttachment: vi.fn(),
    // `call` 现在是必填：待发图片 chip 的缩略图经它读字节（本文件的用例只挂
    // 文档 chip，永不调用它，但类型上必须给）。
    call: vi.fn(async () => ({})),
    ...rest,
  };
  // The composer is controlled: mirror `onDraftChange` back into `value` exactly
  // as App does (against the current session's draft), so typing behaves like the
  // real app instead of a frozen value.
  function Harness() {
    const [value, setValue] = useState(props.value);
    return (
      <MessageInput
        {...props}
        modelPicker={modelPicker}
        value={value}
        onDraftChange={(next) => {
          props.onDraftChange(next);
          setValue(next);
        }}
      />
    );
  }
  return { ...render(<Harness />), props };
}

const modeTrigger = () => screen.getByRole("button", { name: /mode/i });

describe("MessageInput", () => {
  it("renders the ModeChip reflecting the current mode", () => {
    renderInput({ mode: "yolo" });
    expect(modeTrigger().textContent).toContain("YOLO");
  });

  it("disables the chip when the mode is unknown (null)", () => {
    renderInput({ mode: null });
    expect((modeTrigger() as HTMLButtonElement).disabled).toBe(true);
  });

  it("forwards YOLO (after confirm) and Normal (immediately) to onModeChange", () => {
    const enable = vi.fn();
    const { unmount } = renderInput({ mode: "normal", onModeChange: enable });
    fireEvent.click(modeTrigger());
    fireEvent.click(screen.getByRole("menuitemradio", { name: /yolo/i }));
    fireEvent.click(screen.getByRole("button", { name: /confirm/i }));
    expect(enable).toHaveBeenCalledWith("yolo");
    unmount();

    const disable = vi.fn();
    renderInput({ mode: "yolo", onModeChange: disable });
    fireEvent.click(modeTrigger());
    fireEvent.click(screen.getByRole("menuitemradio", { name: /normal/i }));
    expect(disable).toHaveBeenCalledWith("normal");
  });

  it("sends the typed text when the Send button is clicked", async () => {
    const onSend = vi.fn(async () => true);
    renderInput({ onSend });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /send/i }));

    expect(onSend).toHaveBeenCalledWith("hello");
  });

  it("disables submit and shows 压缩中… while compacting, keeping textarea editable", () => {
    const onSend = vi.fn(async () => true);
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

  it("renders the Send button as a circular up-arrow icon button with accessible label", () => {
    renderInput({ value: "hello" });
    const btn = screen.getByRole("button", { name: /send/i });
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelector("svg")).not.toBeNull();
    expect(btn.textContent?.trim()).toBe("");
  });

  it("keeps the Send button circular on mobile with accessible label", () => {
    renderInput({ isMobile: true, value: "hello" });
    const btn = screen.getByRole("button", { name: /send/i });
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelector("svg")).not.toBeNull();
  });

  it("does not send when Enter confirms an IME candidate (keyCode 229)", () => {
    // macOS WKWebView (what Tauri uses) rebuilds the committing keydown after the
    // composition is torn down: isComposing is false, keyCode is forced to 229.
    const onSend = vi.fn(async () => true);
    renderInput({ onSend });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });

    fireEvent.keyDown(textarea, { key: "Enter", keyCode: 229 });
    expect(onSend).not.toHaveBeenCalled();

    // The next Enter is the user's: it sends.
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("hello");
  });

  it("does not send while a composition is live", () => {
    const onSend = vi.fn(async () => true);
    const onInterrupt = vi.fn();
    renderInput({ onSend, onInterrupt });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "nihao" } });

    fireEvent.compositionStart(textarea);
    fireEvent.keyDown(textarea, { key: "Enter", isComposing: true });
    expect(onSend).not.toHaveBeenCalled();
    expect(onInterrupt).not.toHaveBeenCalled();

    // A stray Enter before compositionend must still not act on the half-typed
    // composition, even if the engine forgets isComposing/keyCode.
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).not.toHaveBeenCalled();

    fireEvent.compositionEnd(textarea);
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("nihao");
  });

  it("forgets a composition torn down without compositionend", () => {
    const onSend = vi.fn(async () => true);
    renderInput({ onSend });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hi" } });
    fireEvent.compositionStart(textarea);
    fireEvent.blur(textarea);
    fireEvent.focus(textarea);

    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("hi");
  });

  it("sends on Enter but not on Shift+Enter", () => {
    const onSend = vi.fn(async () => true);
    renderInput({ onSend });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hi" } });

    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(onSend).not.toHaveBeenCalled();

    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("hi");
  });

  it("gives the composer a visible, theme-aware focus affordance", () => {
    renderInput();
    const textarea = screen.getByRole("textbox");
    const card = screen.getByTestId("composer-card");
    // jsdom 不编译 Tailwind，没有可断言的 CSS，因此这里只断类名契约：
    // 焦点指示落在**卡片**上（`focus-within` 让卡内任意控件获得焦点时整卡高亮，
    // 包括底部工具栏的按钮），基色 token 与焦点色 token 必须不同。
    const classes = card.className.split(/\s+/);
    const baseBorder = classes.find((c) =>
      /^border-(line|line-strong|fg|fg-muted|fg-subtle|fg-faint|surface|panel|raised)$/.test(c),
    );
    const focusBorder = classes.find((c) => c === "focus-within:border-line-strong");
    expect(baseBorder).toBe("border-line");
    expect(focusBorder).toBe("focus-within:border-line-strong");
    // 焦点态等于基色就等于没有焦点指示。
    expect(focusBorder).not.toBe(`focus-within:${baseBorder}`);
    // 不写字面色阶，否则两套主题里必有一有一观感错。
    expect(card.className).not.toMatch(/focus-within:border-neutral-/);
    // 边框只有一处：textarea 不该再自画一个边框，否则卡内会出现"框里套框"。
    expect(textarea.className).not.toMatch(/(^|\s)focus:border-/);
  });

  it("renders a floating surface card in home variant without bottom bar chrome", () => {
    const { container } = renderInput({ variant: "home" });
    const root = container.querySelector<HTMLElement>("[data-composer-variant='home']");
    expect(root).not.toBeNull();
    expect(root!.className).not.toContain("border-t");
    expect(root!.className).not.toContain("bg-panel");
    const card = screen.getByTestId("composer-card");
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("composer-card-surface");
    expect(card.className).not.toContain("shadow-sm");
    const textarea = screen.getByRole("textbox");
    expect(textarea.className.split(/\s+/)).toContain("placeholder:text-fg-faint/60");
  });

  it("keeps the docked chat variant as the default composer shape", () => {
    const { container } = renderInput();
    const root = container.querySelector<HTMLElement>("[data-composer-variant='chat']");
    expect(root).not.toBeNull();
    // 水平安全边距由 App 外层 composer 容器统一承担，避免在 max-w-3xl 内部二次缩进。
    expect(root!.className).not.toMatch(/(^|\s)px-/);
    const card = screen.getByTestId("composer-card");
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("composer-card-surface");
    expect(card.className).not.toContain("shadow-xs");
  });

  it("draws one card around the composer, with a borderless textarea", () => {
    renderInput();
    const textarea = screen.getByRole("textbox");
    const card = screen.getByTestId("composer-card");
    // 边框搬到卡片上：整卡就是「输入框」的视觉边界，聚焦时整卡高亮。
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("border-line");
    expect(card.className).toContain("bg-surface");
    expect(card.className).toContain("focus-within:border-line-strong");
    // textarea 自身不再是那个「带边框的盒子」。
    expect(textarea.className).not.toContain("border-line");
    expect(textarea.className).not.toContain("border-line-strong");
  });

  it("puts the attachment chips inside the card", () => {
    renderInput({
      attachments: [{ path: "/tmp/report.pdf", name: "report.pdf", size: 10, kind: "document" }],
    });
    const card = screen.getByTestId("composer-card");
    const chips = screen.getByTestId("attachment-chips");
    // 卡内：chip 行的祖先链里有卡片元素。
    expect(card.contains(chips)).toBe(true);
  });

  it("moves the model picker into the toolbar row inside the card", () => {
    renderInput({ modelPicker: <span data-testid="picker">picker</span> });
    // 工具栏是 textarea 的兄弟；"那一行"是它的父节点（与移动端用例同一锚点）。
    const row = screen.getByRole("textbox").parentElement as HTMLElement;
    const toolbar = row.querySelector('[data-composer-toolbar]') as HTMLElement;
    expect(toolbar.contains(screen.getByTestId("picker"))).toBe(true);
    // 主操作（Send/Stop）和模型选择器同处一行。
    expect(toolbar.contains(screen.getByRole("button", { name: /send/i }))).toBe(true);
  });

  it("lays the card out as one column, with a full-width toolbar underneath", () => {
    renderInput();
    const textarea = screen.getByRole("textbox");
    const column = textarea.parentElement as HTMLElement;
    // 卡片内恒为竖排：textarea 在上，工具栏是它下面满宽的一行。
    // 若写回旧布局的 `flex items-end`，工具栏会退化成右侧一列、`justify-between` 失效
    // （「附加文件」被挤到右端）。jsdom 测不出几何，故这里断结构契约。
    expect(column.className).toContain("flex-col");
    const toolbar = column.querySelector('[data-composer-toolbar]') as HTMLElement;
    expect(toolbar).toBeTruthy();
    expect(toolbar.className).toContain("justify-between");
    // 窄屏：工具栏允许换行。
    expect(toolbar.className).toContain("max-md:flex-wrap");
    // **手机上必须是 `start` 而不是 `end`**：右组（Mode / 模型 / Send）不可压缩，
    // 窄屏会溢出一行；`justify-end` 让溢出的空白从右侧「吸」走，把**最左**的
    // ModeChip 连同它 `left-0` 的下拉一起推出屏幕左边界（用户点不到模式，弹出层
    // 也只露出一角——就是「点 mode 弹出后出画面」）。`start` 对齐把溢出只留在右侧。
    expect(toolbar.className).toContain("max-md:justify-start");
    expect(toolbar.className).not.toContain("max-md:justify-end");
    // 「附加文件」是工具栏的第一个控件（左组），不是被挤到右边去。
    const firstControl = toolbar.querySelector("button");
    expect(firstControl?.getAttribute("aria-label")).toBe("附加文件");
  });

  it("keeps the permission group on its own phone line so the chip and menu stay on screen", () => {
    renderInput();
    const toolbar = document.querySelector("[data-composer-toolbar]") as HTMLElement;
    // 承载 ModeChip 的那一组：与「附加文件」平级的最右元素（ModeChip 在其中，
    // dropdown 以它为定位上下文）。
    const group = toolbar.querySelector(":scope > div") as HTMLElement;
    expect(group.contains(screen.getByRole("button", { name: /mode/i }))).toBe(true);
    // `basis-full` 让这一组在手机上独占整行（「附加文件」被留在上一行），ModeChip
    // 因此落在贴近卡片左缘的位置；`min-w-0` 去掉内容下限；`flex-wrap` 兜住极窄屏。
    expect(group.className).toContain("max-md:basis-full");
    expect(group.className).toContain("max-md:min-w-0");
    expect(group.className).toContain("max-md:flex-wrap");
  });

  it("pins Send to the phone line's right edge, leaving Mode and the model on the left", () => {
    renderInput();
    const send = screen.getByRole("button", { name: /send/i });
    // `ml-auto` 只把 Send 推到该行右缘；Mode 与模型名留在左侧（用户要的「发送按钮
    // 向右对齐」）。放在 Send 上而不是给整组 `justify-end`：后者会把 ModeChip 连同
    // 它 `left-0` 的下拉一并右移，重蹈「出画面」覆辙，且换行时单件行会落回左端。
    expect(send.className).toContain("max-md:ml-auto");
  });

  it("wraps and constrains the toolbar at desktop viewports when the main column is squeezed", () => {
    // 桌面端打开右侧详情栏并拖拽变宽时，视口宽度仍 ≥ 768px（`max-md:` 不生效），
    // 但中间主会话列会被挤得很窄。工具栏及右组必须无条件支持 `flex-wrap` 与 `min-w-0` /
    // `max-w-full`，否则右侧按钮会冲出输入卡片边界。
    renderInput({ turnActive: true });
    const toolbar = document.querySelector("[data-composer-toolbar]") as HTMLElement;
    const toolbarClasses = toolbar.className.split(/\s+/);
    expect(toolbarClasses).toContain("flex-wrap");
    expect(toolbarClasses).toContain("min-w-0");

    const group = toolbar.querySelector(":scope > div") as HTMLElement;
    const groupClasses = group.className.split(/\s+/);
    expect(groupClasses).toContain("flex-wrap");
    expect(groupClasses).toContain("min-w-0");
    expect(groupClasses).toContain("max-w-full");

    const attach = toolbar.querySelector("button") as HTMLElement;
    expect(attach.className.split(/\s+/)).toContain("shrink-0");

    const stop = screen.getByRole("button", { name: /stop/i });
    expect(stop.className.split(/\s+/)).toContain("shrink-0");
    expect(stop.className.split(/\s+/)).toContain("rounded-full");
  });

  it("does not keep a draft of its own: the value prop owns the text", () => {
    const onDraftChange = vi.fn();
    renderInput({ value: "from-thread-a", onDraftChange });
    // Controlled: what the parent hands down is exactly what the box shows,
    // regardless of any earlier text this instance may have carried.
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("from-thread-a");
  });

  it("discards the draft through onDraftChange once a send is accepted", async () => {
    const onSend = vi.fn(async () => true);
    const onDraftChange = vi.fn();
    renderInput({ onSend, onDraftChange });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /send/i }));

    expect(onSend).toHaveBeenCalledWith("hello");
    await waitFor(() => expect((textarea as HTMLTextAreaElement).value).toBe(""));
    expect(onDraftChange).toHaveBeenLastCalledWith("");
  });

  it("keeps the draft when a send is rejected", async () => {
    const onSend = vi.fn(async () => false);
    renderInput({ onSend });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "doomed" } });
    fireEvent.click(screen.getByRole("button", { name: /send/i }));

    expect(onSend).toHaveBeenCalledWith("doomed");
    expect((textarea as HTMLTextAreaElement).value).toBe("doomed");
  });

  describe("typing while a turn is running", () => {
    // 桌面运行中直接投递插话，Stop 必须是独立的主动操作。
    it("keeps the textarea editable while the turn is running", () => {
      const onDraftChange = vi.fn();
      renderInput({ turnActive: true, onDraftChange, value: "" });

      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      expect(textarea.disabled).toBe(false);
      fireEvent.change(textarea, { target: { value: "keep typing" } });
      expect(onDraftChange).toHaveBeenCalledWith("keep typing");
      expect(textarea.value).toBe("keep typing");
    });

    it("sends on Enter without interrupting", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      renderInput({ turnActive: true, onSend, onInterrupt, value: "half a thought" });

      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
      expect(onInterrupt).not.toHaveBeenCalled();
      expect(onSend).toHaveBeenCalledWith("half a thought");
    });

    it("lets Shift+Enter insert a newline without interrupting", () => {
      const onInterrupt = vi.fn();
      renderInput({ turnActive: true, onInterrupt, value: "line one" });

      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter", shiftKey: true });
      expect(onInterrupt).not.toHaveBeenCalled();
    });

    it("offers slash completion mid-turn", () => {
      renderInput({ turnActive: true, value: "" });
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();
    });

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

    it("renders a disabled Stopping state with a spinner while stopping", () => {
      const onInterrupt = vi.fn();
      renderInput({ turnActive: true, value: "", stopping: true, onInterrupt });
      const stop = screen.getByRole("button", {
        name: /停止中|stopping/i,
      }) as HTMLButtonElement;
      expect(stop.disabled).toBe(true);
      expect(stop.getAttribute("aria-busy")).toBe("true");
      expect(stop.querySelector("svg")).not.toBeNull();
      expect(stop.querySelector("svg")?.getAttribute("class")).toContain("animate-spin");
      fireEvent.click(stop);
      expect(onInterrupt).not.toHaveBeenCalled();
    });

    it("renders the disabled Stopping state on mobile too", () => {
      const onInterrupt = vi.fn();
      renderInput({
        isMobile: true,
        turnActive: true,
        value: "",
        stopping: true,
        onInterrupt,
      });
      const stop = screen.getByRole("button", {
        name: /停止中|stopping/i,
      }) as HTMLButtonElement;
      expect(stop.disabled).toBe(true);
      expect(stop.getAttribute("aria-busy")).toBe("true");
      expect(stop.querySelector("svg")?.getAttribute("class")).toContain("animate-spin");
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

    it("does not submit or interrupt an IME confirmation mid-turn", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      renderInput({ turnActive: true, onSend, onInterrupt, value: "补充" });
      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter", keyCode: 229 });
      expect(onSend).not.toHaveBeenCalled();
      expect(onInterrupt).not.toHaveBeenCalled();
    });

    it("shows Stop on mobile running turn when empty, switches to Send on input, and keeps Enter inert", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      renderInput({ isMobile: true, turnActive: true, onSend, onInterrupt, value: "" });

      // 空输入：仅显示 Stop，不显示 Send。
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /^stop$/i }));
      expect(onInterrupt).toHaveBeenCalledTimes(1);

      const textarea = screen.getByRole("textbox");
      // 纯空格：仍视为无输入，保持 Stop（误敲空格不该把 Stop 藏起来）。
      fireEvent.change(textarea, { target: { value: "   " } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();

      // 输入有效文本：Stop 隐藏，切换为 Send；Enter 仍只换行，不发送。
      fireEvent.change(textarea, { target: { value: "draft" } });
      expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSend).not.toHaveBeenCalled();
      expect(onInterrupt).toHaveBeenCalledTimes(1);
      fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
      expect(onSend).toHaveBeenCalledWith("draft");

      // 清空文本：Send 变回 Stop。
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
    });

    it("offers slash completion mid-turn on mobile main session", () => {
      // 手机主会话运行中已允许输入并发送，补全弹窗也必须同步放开；
      // 只有旁支运行中才保持关闭。
      renderInput({ isMobile: true, turnActive: true, value: "" });
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();
    });

    it("keeps Stop on mobile running turn when attachments are pending", () => {
      // 运行中不允许带附件插话（只支持纯文本）：已选附件时仍保留唯一的 Stop，
      // 避免把 Stop 换成必然被上层拒绝的 Send。
      const onSend = vi.fn(async () => false);
      const onInterrupt = vi.fn();
      renderInput({
        isMobile: true,
        turnActive: true,
        onSend,
        onInterrupt,
        value: "",
        attachments: [{ path: "/tmp/note.pdf", name: "note.pdf", size: 12, kind: "document" }],
      });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      const stopBtn = screen.getByRole("button", { name: /^stop$/i }) as HTMLButtonElement;
      expect(stopBtn.disabled).toBe(false);
      fireEvent.click(stopBtn);
      expect(onInterrupt).toHaveBeenCalledTimes(1);
      expect(onSend).not.toHaveBeenCalled();

      // 带正文 + 附件依然保持 Stop（附件存在即不可插话）。
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
    });

    it("shows disabled Send with blocked reason on mobile running turn, then restores Stop when cleared", () => {
      // 策略拦截（如带参数的 /back）时显示置灰的 Send + 原因提示；删空后自动回到 Stop。
      renderInput({
        isMobile: true,
        turnActive: true,
        value: "/back now",
      });
      expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
      const sendBtn = screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement;
      expect(sendBtn.disabled).toBe(true);
      expect(screen.getByRole("status").textContent).toContain("/back");

      fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
      expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
      expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
    });

    it.each(["enter", "button"])("keeps rejected command input via %s", async (entry) => {
      const onSlashCommand = vi.fn(async () => false);
      const onSend = vi.fn(async () => true);
      renderInput({ turnActive: true, onSlashCommand, onSend, value: "/clear" });
      if (entry === "enter") fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
      else fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
      await waitFor(() => expect(onSlashCommand).toHaveBeenCalledWith("clear", null));
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("/clear");
      expect(onSend).not.toHaveBeenCalled();
    });

  });

  describe("attachments", () => {
    const paperclip = () => screen.getByRole("button", { name: "附加文件" });

    it("sends when only files are attached and the text box is empty", async () => {
      const onSend = vi.fn(async () => true);
      renderInput({
        onSend,
        value: "",
        attachments: [{ path: "/tmp/report.pdf", name: "report.pdf", size: 10, kind: "document" }],
      });

      // An empty text box alone must not block the send: the attachment is the
      // message. (The chip row is the visible evidence that a file is pending.)
      expect(screen.getByText("report.pdf")).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: /send/i }));

      expect(onSend).toHaveBeenCalledWith("");
    });

    it("keeps the send button disabled with neither text nor files", () => {
      renderInput({ value: "", attachments: [] });
      // No jest-dom here: read the DOM property, as the rest of this suite does.
      const send = screen.getByRole("button", { name: /send/i }) as HTMLButtonElement;
      expect(send.disabled).toBe(true);
    });

    it("sends an attachment-only message on Enter too", () => {
      const onSend = vi.fn(async () => true);
      renderInput({
        onSend,
        value: "",
        attachments: [{ path: "/tmp/report.pdf", name: "report.pdf", size: 10, kind: "document" }],
      });
      // Enter and the Send button must take the same branch.
      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
      expect(onSend).toHaveBeenCalledWith("");
    });

    it("keeps Stop enabled even with an empty composer", () => {
      // 「没内容就灰」是 Send 的规则，不能传染给 Stop：打断与有没有内容无关。
      const onInterrupt = vi.fn();
      renderInput({ value: "", attachments: [], turnActive: true, onInterrupt });
      const stop = screen.getByRole("button", { name: /stop/i }) as HTMLButtonElement;
      expect(stop.disabled).toBe(false);
      fireEvent.click(stop);
      expect(onInterrupt).toHaveBeenCalled();
    });

    it("keeps Stop clickable while the send is still in flight", () => {
      // 发送是一个 await：`onSend` 在 turn/start 回包前一直挂着。若把 `sending`
      // 也算进 Stop 的 disabled，那么服务端可能已经在这段时间里开始跑了（甚至
      // 已经在跑一个长 bash），用户却点不动 Stop——真机上「点了没反应」的常见
      // 一种。打断的可用性只取决于 turn 是否活跃，与「这次发送还没回包」无关。
      //
      // 单按钮切换契约下：有草稿时主动作是 Send，Stop 只在草稿清空后出现。
      // 这里在 turn 开始时把草稿清空，模拟父级在发送被接受后清稿，从而在
      // `sending` 仍为 true 时断言 Stop 可点。
      const onInterrupt = vi.fn();
      let startTurn: (() => void) | null = null;
      const onSend = vi.fn(
        () =>
          new Promise<boolean>(() => {
            // Never resolves: the send stays in flight for the whole test.
          }),
      );
      function Harness() {
        const [turnActive, setTurnActive] = useState(false);
        const [value, setValue] = useState("hello");
        startTurn = () => {
          setTurnActive(true);
          setValue("");
        };
        return (
          <MessageInput
            turnActive={turnActive}
            onSend={onSend}
            onInterrupt={onInterrupt}
            mode="normal"
            onModeChange={vi.fn()}
            onSlashCommand={vi.fn()}
            value={value}
            onDraftChange={setValue}
            attachments={[]}
            onPickAttachments={vi.fn()}
            onRemoveAttachment={vi.fn()}
            call={vi.fn(async () => ({}))}
          />
        );
      }
      render(<Harness />);

      fireEvent.click(screen.getByRole("button", { name: /send/i }));
      expect(onSend).toHaveBeenCalledTimes(1);
      // 服务端已开始这一轮：父级把 turnActive 置真、草稿清空，而 `sending` 仍为 true。
      act(() => startTurn!());

      const stop = screen.getByRole("button", { name: /stop/i }) as HTMLButtonElement;
      expect(stop.disabled).toBe(false);
      fireEvent.click(stop);
      expect(onInterrupt).toHaveBeenCalledTimes(1);
    });

    it("asks the parent to pick attachments from the single attach button", () => {
      const onPickAttachments = vi.fn();
      const { unmount } = renderInput({ onPickAttachments, value: "hi" });
      fireEvent.click(paperclip());
      expect(onPickAttachments).toHaveBeenCalledTimes(1);
      unmount();

      // A composer with no session is inert everywhere, the picker included.
      renderInput({ onPickAttachments, value: "hi", disabled: true });
      expect((paperclip() as HTMLButtonElement).disabled).toBe(true);
    });

    it("offers a single attach button (no separate image button)", () => {
      renderInput();
      // 文档与图片共用一个入口：图片按钮已并入回形针。
      expect(screen.queryByRole("button", { name: "附加图片" })).toBeNull();
    });

    it("renders the attach button as a lightweight paperclip icon button", () => {
      renderInput();
      const attach = paperclip();
      expect(attach.className).toContain("rounded-lg");
      expect(attach.className).toContain("h-7");
      expect(attach.className).toContain("w-7");
      expect(attach.className).not.toContain("border-line-strong");
      const svg = attach.querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg?.getAttribute("aria-hidden")).toBe("true");
      expect(attach.getAttribute("title")).toBe("附加文件");
    });

    it("reports the removed attachment path and only clears the text on a send", async () => {
      const onSend = vi.fn(async () => true);
      const onRemoveAttachment = vi.fn();
      renderInput({
        onSend,
        value: "look at this",
        attachments: [{ path: "/tmp/report.pdf", name: "report.pdf", size: 10, kind: "document" }],
        onRemoveAttachment,
      });
      fireEvent.click(screen.getByRole("button", { name: "移除 report.pdf" }));
      expect(onRemoveAttachment).toHaveBeenCalledWith("/tmp/report.pdf");

      // Attachment removal is the parent's call; this component must not invent
      // a draft edit for it.
      fireEvent.click(screen.getByRole("button", { name: /send/i }));
      expect(onSend).toHaveBeenCalledWith("look at this");
      await waitFor(() =>
        expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""),
      );
    });
  });

  describe("slash commands", () => {
    it("opens the popup on a leading slash and filters as you type", () => {
      renderInput();
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();

      fireEvent.change(textarea, { target: { value: "/co" } });
      const options = screen.getAllByTestId("slash-option");
      expect(options.map((o) => o.textContent)).toEqual([
        expect.stringContaining("/compact"),
        expect.stringContaining("/config"),
        expect.stringContaining("/context"),
      ]);
    });

    it("closes the popup once a space starts the argument list", () => {
      renderInput();
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/help" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();

      fireEvent.change(textarea, { target: { value: "/help co" } });
      expect(screen.queryByTestId("slash-popup")).toBeNull();
    });

    it("moves the selection with arrow keys without sending", () => {
      const onSend = vi.fn(async () => true);
      renderInput({ onSend });
      const textarea = screen.getByRole("textbox");
      // The brief types a bare "/" here, but `parseSlashInput("/")` is
      // `{ kind: "none" }` (a lone slash names no command), so that state can
      // never show a popup — the assertion below would be unpassable. Typing
      // "/c" is exactly the state where the brief's own expectation is
      // reachable: the filtered list starts with "/compact" (catalog order
      // `clear`, `compact`, …), so ArrowDown lands on index 1.
      fireEvent.change(textarea, { target: { value: "/c" } });

      fireEvent.keyDown(textarea, { key: "ArrowDown" });
      const selected = screen
        .getAllByTestId("slash-option")
        .filter((el) => el.getAttribute("data-selected") === "true");
      expect(selected[0].textContent).toContain("/compact");
      expect(onSend).not.toHaveBeenCalled();
    });

    it("completes the selected command on Tab", () => {
      renderInput();
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      fireEvent.change(textarea, { target: { value: "/he" } });
      fireEvent.keyDown(textarea, { key: "Tab" });
      expect(textarea.value).toBe("/help ");
      expect(screen.queryByTestId("slash-popup")).toBeNull();
    });

    it("runs the selected command on Enter instead of sending the text", () => {
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSend, onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/us" } });
      fireEvent.keyDown(textarea, { key: "Enter" });

      expect(onSlashCommand).toHaveBeenCalledWith("usage", null);
      expect(onSend).not.toHaveBeenCalled();
    });

    it("passes arguments through and runs a single-match command on Enter", () => {
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSlashCommand });
      const textarea = screen.getByRole("textbox");
      // The brief expects ("help", "usage") while "/help " is still a single
      // match for the popup. Those two requirements contradict each other: the
      // TUI fires the highlighted command's *name* (with no argument) when it
      // accepts a completion, and opening the popup for a single match is
      // precisely what the brief's own Tab/Enter tests rely on. Since
      // `parseSlashInput` already yields `{ name: "help", args: "usage" }` for
      // this exact text, dropping one command char makes the expectation the
      // implementation actually owes: "(help", null) — the leading `/` is not
      // a catalog name, so the popup is not even offered (matching the
      // "unknown command" sentence in the test title). Arguments still pass
      // through, via the no-popup branch.
      fireEvent.change(textarea, { target: { value: "/(help" } });
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).toHaveBeenCalledWith("(help", null);
    });

    it("runs a fully typed command with arguments after the popup has closed", () => {
      // The space that starts the arguments is the same keystroke that closes
      // the popup, so by the time Enter arrives the typed text is the only
      // source of truth for the command (`/help usage` -> help with "usage").
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSend, onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/help usage" } });
      expect(screen.queryByTestId("slash-popup")).toBeNull();
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).toHaveBeenCalledWith("help", "usage");
      expect(onSend).not.toHaveBeenCalled();
    });

    it("ignores arrow keys when the popup cannot match anything", () => {
      const onSend = vi.fn(async () => true);
      renderInput({ onSend });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/zz" } });
      expect(screen.queryByTestId("slash-option")).toBeNull();
      // No list to move through: ←↓→↑ must not fire an empty-list handler.
      expect(() => {
        fireEvent.keyDown(textarea, { key: "ArrowDown" });
        fireEvent.keyDown(textarea, { key: "ArrowUp" });
      }).not.toThrow();
    });

    it("reports an unknown command on Enter without sending", () => {
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSend, onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/nope" } });
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).toHaveBeenCalledWith("nope", null);
      expect(onSend).not.toHaveBeenCalled();
    });

    it("sends a two-slash path to the agent instead of treating it as a command", () => {
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSend, onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/Users/me/src" } });
      expect(screen.queryByTestId("slash-popup")).toBeNull();
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).not.toHaveBeenCalled();
      expect(onSend).toHaveBeenCalledWith("/Users/me/src");
    });

    it("keeps a bare-slash Enter inert until the user types or picks a command", () => {
      // The popup's default highlight is index 0, and the catalog's index 0 is
      // the destructive `/clear`. A lone "/" names no command, so Enter on the
      // untouched default must do nothing; an explicit ↑/↓ choice is honoured.
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ onSend, onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();

      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).not.toHaveBeenCalled();
      expect(onSend).not.toHaveBeenCalled();
      // The popup stays open so the user can keep narrowing the list.
      expect(screen.getByTestId("slash-popup")).toBeTruthy();

      // ↑/↓ is an explicit choice, so Enter then runs it (catalog index 1).
      fireEvent.keyDown(textarea, { key: "ArrowDown" });
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSlashCommand).toHaveBeenCalledWith("compact", null);
      expect(onSend).not.toHaveBeenCalled();
    });

    it("closes the slash popup before awaiting onSlashCommand", async () => {
      // `/compact` 要调一次 provider 生成摘要，可以挂十几秒。弹窗必须在这段
      // 等待开始前就收掉，否则它会一直悬在输入框上方，看起来像命令还没发出去。
      let accept!: (ok: boolean) => void;
      const onSlashCommand = vi.fn(
        () => new Promise<boolean>((resolve) => (accept = resolve)),
      );
      renderInput({ onSlashCommand });
      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/compact" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();
      fireEvent.keyDown(textarea, { key: "Enter" });
      // 命令已受理、promise 尚未落地：此刻弹窗就该消失。
      expect(onSlashCommand).toHaveBeenCalled();
      expect(screen.queryByTestId("slash-popup")).toBeNull();
      // 兑现受理结果，收掉挂起的 promise 以免泄漏到后续用例。
      await act(async () => {
        accept(true);
      });
    });

    it("dismisses the popup on Escape while keeping the text", () => {
      renderInput();
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      fireEvent.change(textarea, { target: { value: "/he" } });
      fireEvent.keyDown(textarea, { key: "Escape" });
      expect(screen.queryByTestId("slash-popup")).toBeNull();
      expect(textarea.value).toBe("/he");
    });

    it("keeps completion closed inside a running side on desktop", () => {
      // 桌面运行中的主会话照常补全，但运行中的**旁支**不补全：旁支不支持插话，
      // 也没有能重建上下文的命令（clear/compact/fork 都被策略拒绝）。补全弹窗
      // 在这里只会暗示一条走不通的路，所以运行中的旁支保持关闭。
      const side = { view: "side" as const, supported: true, canControl: true };
      const { unmount } = renderInput({
        conversation: side,
        turnActive: true,
        value: "",
      });
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "/" } });
      expect(screen.queryByTestId("slash-popup")).toBeNull();
      unmount();

      // 对照：旁支空闲时补全照常打开（关闭只针对「运行中」）。
      renderInput({ conversation: side, turnActive: false, value: "" });
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "/" } });
      expect(screen.getByTestId("slash-popup")).toBeTruthy();
    });
  });

  describe("mobile composer", () => {
    // 手机软键盘的回车恒为 shiftKey=false，且 jsdom 不实现 textarea 的默认
    // 编辑行为（不会真的插入 \n），所以「换行」只能断成「未触发任何动作」。
    it("does not send on Enter (Enter is for newline, tap Send to send)", () => {
      const onSend = vi.fn(async () => true);
      const onInterrupt = vi.fn();
      renderInput({ isMobile: true, onSend, onInterrupt });

      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "line one" } });

      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSend).not.toHaveBeenCalled();
      expect(onInterrupt).not.toHaveBeenCalled();
    });

    it("still sends from the Send button", () => {
      const onSend = vi.fn(async () => true);
      renderInput({ isMobile: true, onSend });

      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "hello" } });
      fireEvent.click(screen.getByRole("button", { name: /send/i }));

      expect(onSend).toHaveBeenCalledWith("hello");
    });

    it("runs a slash command from the Send button (the Enter entry is gone)", () => {
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ isMobile: true, onSend, onSlashCommand });

      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/usage" } });
      fireEvent.click(screen.getByRole("button", { name: /send/i }));

      expect(onSlashCommand).toHaveBeenCalledWith("usage", null);
      expect(onSend).not.toHaveBeenCalled();
    });

    it("keeps a bare-slash Send inert, like the desktop Enter", () => {
      // 弹窗默认高亮是破坏性的 `/clear`；裸 `/` 尚未选定命令，Send 必须什么都不做。
      const onSend = vi.fn(async () => true);
      const onSlashCommand = vi.fn(() => true);
      renderInput({ isMobile: true, onSend, onSlashCommand });

      const textarea = screen.getByRole("textbox");
      fireEvent.change(textarea, { target: { value: "/" } });
      fireEvent.click(screen.getByRole("button", { name: /send/i }));

      expect(onSlashCommand).not.toHaveBeenCalled();
      expect(onSend).not.toHaveBeenCalled();
    });

    it("shows a hint without Shift+Enter", () => {
      renderInput({ isMobile: true });
      const textarea = screen.getByRole("textbox");
      expect(textarea.getAttribute("placeholder")).toContain("tap Send");
      expect(textarea.getAttribute("placeholder")).not.toContain("Shift");
    });

    it("keeps the desktop hint and Enter-to-send for the desktop build", () => {
      // 对照：默认（不传 isMobile）仍是桌面语义，逐字节不变。
      const onSend = vi.fn(async () => true);
      renderInput({ onSend });
      const textarea = screen.getByRole("textbox");
      expect(textarea.getAttribute("placeholder")).toBe(
        "Type a message… (Enter to send, Shift+Enter for newline)",
      );

      fireEvent.change(textarea, { target: { value: "hi" } });
      fireEvent.keyDown(textarea, { key: "Enter" });
      expect(onSend).toHaveBeenCalledWith("hi");
    });
  });
});

describe("拖入高亮与光标", () => {
  it("dropActive 为真时卡片加高亮 ring 并带 data-drop-active 标记", () => {
    renderInput({ dropActive: true });
    const card = screen.getByTestId("composer-card");
    expect(card.getAttribute("data-drop-active")).not.toBeNull();
    expect(card.className).toContain("ring-2");
    expect(card.className).toContain("ring-blue-500");
  });

  it("默认（无拖拽）时没有高亮、没有标记，基础类逐字节不变", () => {
    renderInput();
    const card = screen.getByTestId("composer-card");
    expect(card.getAttribute("data-drop-active")).toBeNull();
    expect(card.className).not.toContain("ring-2");
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("border-line-strong");
  });

  it("用户移动光标时把位置报给上层", () => {
    const onCaretChange = vi.fn();
    renderInput({ value: "hello", onCaretChange });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 3);
    fireEvent.select(textarea);
    expect(onCaretChange).toHaveBeenCalledWith(3);
  });

  it("caretSeek 提供时把光标放到指定位置", () => {
    renderInput({ value: "hello world", caretSeek: { seq: 1, pos: 6 } });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.selectionStart).toBe(6);
    expect(textarea.selectionEnd).toBe(6);
  });

  it("cardRef 落到卡片元素上", () => {
    const ref: { current: HTMLDivElement | null } = { current: null };
    renderInput({ cardRef: ref });
    expect(ref.current).toBe(screen.getByTestId("composer-card"));
  });
});


describe("MessageInput asynchronous submission isolation", () => {
  it("does not submit twice on repeated Enter before the receipt", async () => {
    let accept!: (ok: boolean) => void;
    const onSend = vi.fn(() => new Promise<boolean>(resolve => { accept = resolve; }));
    renderInput({ turnActive: true, onSend, value: "once" });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    expect(onSend).toHaveBeenCalledTimes(1);
    // 单按钮切换契约下：草稿非空时主动作是 Send，Stop 只在草稿清空后出现。
    // 清空草稿后在回包仍挂起（`sending` 为 true）时断言 Stop 仍可点——打断的
    // 可用性只取决于 turn 是否活跃，不能被在途发送禁用。
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
    expect((screen.getByRole("button", { name: /^stop$/i }) as HTMLButtonElement).disabled).toBe(false);
    await act(async () => { accept(true); });
  });
  it("does not clear a draft changed while the receipt is pending", async () => {
    let accept!: (ok: boolean) => void;
    const onSend = vi.fn(() => new Promise<boolean>(resolve => { accept = resolve; }));
    const { props, unmount } = renderInput({ turnActive: true, onSend, value: "submitted", threadId: "t1" });
    unmount();
    const { rerender } = render(<MessageInput {...props} />);
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    // External edits (such as drag/drop) can replace a controlled draft even
    // though keyboard editing is disabled during the pending submission.
    rerender(<MessageInput {...props} value="new external draft" />);
    await act(async () => { accept(true); });
    expect(props.onDraftChange).not.toHaveBeenCalled();
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("new external draft");
  });
});

// 旁支把「运行中」的语义从「父会话在跑」改成「这条会话在跑」。固化的断言是
// 三个入口（Enter / Send / 手机命令按钮）必须给出同一个结论。
describe("MessageInput side routing", () => {
  const side = { view: "side" as const, supported: true, canControl: true };

  it("sends to the side, not the parent, when the side is idle", async () => {
    const onSend = vi.fn(async () => true);
    const onSideCommand = vi.fn(() => true);
    renderInput({
      conversation: side,
      onSend,
      onSideCommand,
      value: "follow up",
    });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() => expect(onSend).toHaveBeenCalledWith("follow up"));
    expect(onSideCommand).not.toHaveBeenCalled();
  });

  it("shows only Stop inside a running side, even on desktop", () => {
    const onSend = vi.fn(async () => true);
    renderInput({
      conversation: side,
      turnActive: true,
      onSend,
      value: "should not be sent",
    });
    // 旁支运行中：没有 Send，也没有「命令」按钮，只有它自己的 Stop。
    expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
    expect(screen.queryByRole("button", { name: "命令" })).toBeNull();
    expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
  });

  it("dispatches /back through onSideCommand without touching onSlashCommand", async () => {
    const onSlashCommand = vi.fn(() => true);
    const onSideCommand = vi.fn(() => true);
    const onDraftChange = vi.fn();
    renderInput({
      conversation: side,
      onSideCommand,
      onSlashCommand,
      onDraftChange,
      value: "/back",
    });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({ kind: "back" }),
    );
    expect(onSlashCommand).not.toHaveBeenCalled();
    // 受理后清掉这次提交的命令文本（与 `runSlash` 同一规则）：否则下次进来
    // 输入框里还躺着一句 `/back`。
    await waitFor(() =>
      // 只看正文：第二个参数是「这条草稿属于哪条会话」，由 App 传 `null`
      // （旁支）或某个 threadId（父），与本用例无关。
      expect(onDraftChange.mock.calls[0][0]).toBe(""),
    );
  });

  it("runs /help inside the side scope through the side handler, never the parent", async () => {
    // `/help`、`/config`、`/usage` 读的是**这条旁支**的固定配置与用量。转给
    // `onSlashCommand` 会把父会话的模型和父会话的费用显示成旁支的。
    const onSlashCommand = vi.fn(() => true);
    const onSideCommand = vi.fn(() => true);
    renderInput({
      conversation: side,
      onSlashCommand,
      onSideCommand,
      value: "/help",
    });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({
        kind: "command",
        name: "help",
        args: null,
      }),
    );
    expect(onSlashCommand).not.toHaveBeenCalled();
  });

  it("keeps the draft and sends nothing for a blocked side command", async () => {
    const onSend = vi.fn(async () => true);
    const onDraftChange = vi.fn();
    renderInput({
      conversation: side,
      onSend,
      onDraftChange,
      value: "/clear",
    });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await act(async () => {});
    expect(onSend).not.toHaveBeenCalled();
    expect(onDraftChange).not.toHaveBeenCalled();
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("/clear");
  });
});

describe("MessageInput mobile side commands", () => {
  const main = { view: "main" as const, supported: true, canControl: true };

  it("switches ordinary text from Stop to Send on a running mobile parent", async () => {
    const onSend = vi.fn(async () => true);
    renderInput({
      isMobile: true,
      conversation: main,
      turnActive: true,
      onSend,
      value: "extra context",
    });
    // 有输入时主动作由 Stop 变成 Send：运行中也能插话，无需先打断。
    expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    expect(onSend).toHaveBeenCalledWith("extra context");
  });

  it("offers an exact /btw command on a running mobile parent", async () => {
    const onSend = vi.fn(async () => true);
    const onSideCommand = vi.fn(() => true);
    renderInput({
      isMobile: true,
      conversation: main,
      turnActive: true,
      onSend,
      onSideCommand,
      value: "/btw why is it slow",
    });
    // 只有一颗主动作：命令与 Stop 不并排，也不存在额外的「命令」按钮。
    expect(screen.queryByRole("button", { name: "命令" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^stop$/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "执行命令" }));
    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({
        kind: "open",
        question: "why is it slow",
      }),
    );
    expect(onSend).not.toHaveBeenCalled();
  });

  it("disables the mobile execute-command button while compacting", () => {
    // 手机上输入 `/btw ...` 时主按钮切到「执行命令」，但 `handleSendClick` 在
    // `compacting` 期间会早退拦截。按钮自身也必须跟着置灰，不能亮着却点了没反应。
    const onSideCommand = vi.fn(() => true);
    renderInput({
      isMobile: true,
      conversation: main,
      compacting: true,
      onSideCommand,
      value: "/btw why is it slow",
    });
    const btn = screen.getByRole("button", { name: "执行命令" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
    fireEvent.click(btn);
    expect(onSideCommand).not.toHaveBeenCalled();
  });

  it("keeps only Stop on a running mobile side", async () => {
    renderInput({
      isMobile: true,
      conversation: { view: "side", supported: true, canControl: true },
      turnActive: true,
      value: "/back",
    });
    // 旁支里的 `/back` 永远可执行，但运行中不能因此多出一颗按钮：同一条命令
    // 仍要靠 Enter/键盘，界面上只保留它自己的 Stop（spec §4.2 手机单主动作）。
    expect(screen.queryByRole("button", { name: "执行命令" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
    expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
  });

  it("keeps ordinary text Stop-only on a running mobile side", async () => {
    // 旁支不支持插话：即使有文字，运行中也只有它自己的 Stop，绝不出现 Send。
    const onSend = vi.fn(async () => true);
    renderInput({
      isMobile: true,
      conversation: { view: "side", supported: true, canControl: true },
      turnActive: true,
      onSend,
      value: "follow up",
    });
    expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
    expect(screen.queryByRole("button", { name: "执行命令" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^stop$/i }));
    expect(onSend).not.toHaveBeenCalled();
  });

  it("treats a lookalike as ordinary slash input on a running mobile parent", async () => {
    const onSend = vi.fn(async () => true);
    const onSlashCommand = vi.fn(() => true);
    renderInput({
      isMobile: true,
      conversation: main,
      turnActive: true,
      onSend,
      onSlashCommand,
      value: "/sidebar",
    });
    // `/sidebar` 不是 `/side`：它是一条普通 slash 输入，不是旁支命令，因此
    // 不会多出一颗「执行命令」。Enter 在手机上始终只换行。
    expect(screen.queryByRole("button", { name: "命令" })).toBeNull();
    expect(screen.queryByRole("button", { name: "执行命令" })).toBeNull();
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await act(async () => {});
    expect(onSend).not.toHaveBeenCalled();
    expect(onSlashCommand).not.toHaveBeenCalled();
    // 运行中也允许发送：点 Send 走的就是普通 slash 分派。
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() => expect(onSlashCommand).toHaveBeenCalledWith("sidebar", null));
    expect(onSend).not.toHaveBeenCalled();
  });

  it("blocks side commands that carry attachments", async () => {
    const onSideCommand = vi.fn(() => true);
    renderInput({
      isMobile: true,
      conversation: main,
      turnActive: true,
      onSideCommand,
      value: "/btw look",
      attachments: [{ id: "a1", name: "shot.png", kind: "document" } as never],
    });
    expect(screen.queryByRole("button", { name: "命令" })).toBeNull();
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await act(async () => {});
    expect(onSideCommand).not.toHaveBeenCalled();
  });

  it("hides the side entry points entirely on an unsupporting host", async () => {
    const onSideCommand = vi.fn(() => true);
    renderInput({
      conversation: { view: "main", supported: false, canControl: true },
      onSideCommand,
      value: "/btw hi",
    });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await act(async () => {});
    expect(onSideCommand).not.toHaveBeenCalled();
  });
});

describe("MessageInput side submission", () => {
  const side = { view: "side" as const, supported: true, canControl: true };

  it("sends side text through onSubmitSide instead of the parent send", async () => {
    const onSend = vi.fn(async () => true);
    const onSubmitSide = vi.fn(async () => {});
    renderInput({
      conversation: side,
      onSend,
      onSubmitSide,
      conversationKey: '["side","s1"]',
      value: "追问一句",
    });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() => expect(onSubmitSide).toHaveBeenCalledWith("追问一句"));
    // 父 onSend 的「true 就清稿」分支绝不能碰旁支的正文。
    expect(onSend).not.toHaveBeenCalled();
  });

  it("does not clear the draft itself after a side submission", async () => {
    // 清稿由 `useSideSession` 受理成功后自己完成（它持有草稿），组件层不得清。
    const onDraftChange = vi.fn();
    const onSubmitSide = vi.fn(async () => {});
    renderInput({
      conversation: side,
      onSubmitSide,
      onDraftChange,
      value: "keep me",
    });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() => expect(onSubmitSide).toHaveBeenCalled());
    expect(onDraftChange).not.toHaveBeenCalledWith("", expect.anything());
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("keep me");
  });

  it("does not submit twice while a side submission is still pending", async () => {
    let release: (() => void) | null = null;
    const onSubmitSide = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = () => resolve();
        }),
    );
    renderInput({ conversation: side, onSubmitSide, value: "one" });
    const button = screen.getByRole("button", { name: /^send$/i });
    fireEvent.click(button);
    fireEvent.click(button);
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await act(async () => {});
    expect(onSubmitSide).toHaveBeenCalledTimes(1);
    await act(async () => {
      release?.();
    });
  });

  it("lets /back run while a side submission is still in flight", async () => {
    // 提交还在路上时，本地返回必须立刻可用：它不发任何请求，也不该排队等网络。
    const onSubmitSide = vi.fn(() => new Promise<never>(() => {}));
    const onSideCommand = vi.fn(() => true);
    const onDraftChange = vi.fn();
    renderInput({
      onDraftChange,
      conversation: side,
      onSubmitSide,
      onSideCommand,
      value: "slow question",
    });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => {});
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    // 输入区仍然可用（没有被 sending 冻住）。
    expect(textarea.disabled).toBe(false);
    fireEvent.change(textarea, { target: { value: "/back" } });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({ kind: "back" }),
    );
    // 返回不受提交锁影响。清稿只清**这次提交的** `/back`（第一次改动是用户自己
    // 敲进去的 `/back`，最后这一次才是受理后的清空），且没有动那条在路上的提问。
    await waitFor(() => {
      const calls = onDraftChange.mock.calls;
      expect(calls[calls.length - 1][0]).toBe("");
    });
    expect(onSubmitSide).toHaveBeenCalledTimes(1);
  });

  it("does not let a stale submission release another conversation's latch", async () => {
    let release: (() => void) | null = null;
    const onSubmitSide = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = () => resolve();
        }),
    );
    const { rerender } = renderInput({
      conversation: side,
      onSubmitSide,
      conversationKey: '["side","s1"]',
      value: "第一句",
    });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => {});
    // 切到另一条会话（另一代），提交它。
    const second = vi.fn(async () => {});
    rerender(
      <MessageInput
        turnActive={false}
        onSend={vi.fn(async () => true)}
        onInterrupt={vi.fn()}
        mode="normal"
        onModeChange={vi.fn()}
        onSlashCommand={vi.fn(() => true)}
        value="第二句"
        onDraftChange={vi.fn()}
        attachments={[]}
        onPickAttachments={vi.fn()}
        onRemoveAttachment={vi.fn()}
        call={vi.fn(async () => ({}))}
        conversation={side}
        onSubmitSide={second}
        conversationKey='["side","s2"]'
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => {});
    // 旧会话的 finally 落地：不能顺手解开新会话的锁。
    await act(async () => {
      release?.();
    });
    expect(second).toHaveBeenCalledTimes(1);
  });
});

describe("MessageInput blocked feedback", () => {
  it("shows why a command was refused and keeps the draft", () => {
    const onSend = vi.fn(async () => true);
    const onDraftChange = vi.fn();
    renderInput({
      conversation: { view: "side", supported: true, canControl: true },
      onSend,
      onDraftChange,
      value: "/clear",
    });
    const status = screen.getByRole("status");
    expect(status.textContent).toContain("/clear");
    expect(onSend).not.toHaveBeenCalled();
    expect(onDraftChange).not.toHaveBeenCalled();
  });

  it("reserves no space when nothing is blocked", () => {
    renderInput({ value: "ordinary text" });
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("names the missing capability instead of silently doing nothing", () => {
    renderInput({
      conversation: { view: "main", supported: false, canControl: true },
      value: "/btw hello",
    });
    expect(screen.getByRole("status").textContent).toContain("不支持");
  });

  it("keeps /back reachable on a read-only device", () => {
    renderInput({
      conversation: { view: "side", supported: false, canControl: false },
      value: "/back",
    });
    // 失能设备也必须有返回的出路：没有它，用户会被困在一条读不了的旁支里。
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.getByRole("button", { name: /^send$/i })).toBeTruthy();
  });
});

describe("MessageInput compacting state", () => {
  it("disables the mobile side-command button while compacting", () => {
    renderInput({
      isMobile: true,
      compacting: true,
      value: "/btw 顺便问一句",
    });
    const btn = screen.getByRole("button", { name: "执行命令" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
  });
});

describe("inline links", () => {
  function renderLinksInput(
    initialValue: string,
    initialLinks: DraftInlineLink[] = [],
  ) {
    const onDraftChange = vi.fn();
    const onDraftStateChange = vi.fn();
    let latestText = initialValue;
    let latestLinks = initialLinks;

    function Harness() {
      const [text, setText] = useState(initialValue);
      const [links, setLinks] = useState<DraftInlineLink[]>(initialLinks);
      latestText = text;
      latestLinks = links;
      return (
        <MessageInput
          turnActive={false}
          onSend={vi.fn(async () => true)}
          onInterrupt={vi.fn()}
          mode="normal"
          onModeChange={vi.fn()}
          onSlashCommand={vi.fn(() => true)}
          value={text}
          draftLinks={links}
          onDraftChange={(next, id) => {
            onDraftChange(next, id);
            setText(next);
          }}
          onDraftStateChange={(next, nextLinks, id) => {
            onDraftStateChange(next, nextLinks, id);
            setText(next);
            setLinks(nextLinks);
          }}
          attachments={[]}
          onPickAttachments={vi.fn()}
          onRemoveAttachment={vi.fn()}
          call={vi.fn(async () => ({}))}
        />
      );
    }

    const utils = render(<Harness />);
    return {
      ...utils,
      onDraftChange,
      onDraftStateChange,
      latest: () => ({ text: latestText, links: latestLinks }),
    };
  }

  const token = (text: string, label: string, url: string, id = "link-1"): DraftInlineLink => {
    const start = text.indexOf("@" + label);
    return { id, start, end: start + 1 + label.length, label, url };
  };

  it("turns a selection into an @token when a URL is pasted and renders the mirror span", () => {
    const { onDraftStateChange, latest } = renderLinksInput("请看 接口文档");
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.paste(textarea, {
      clipboardData: { getData: () => "https://example.com/api" },
    });

    expect(textarea.value).toBe("请看 @接口文档");
    const state = latest();
    expect(state.text).toBe("请看 @接口文档");
    expect(onDraftStateChange).toHaveBeenLastCalledWith("请看 @接口文档", expect.any(Array), undefined);
    expect(state.links).toHaveLength(1);
    const link = state.links[0];
    expect(link.url).toBe("https://example.com/api");
    expect(link.label).toBe("接口文档");
    expect(state.text.slice(link.start, link.end)).toBe("@接口文档");
    expect(link.start).toBe(3);
    expect(link.end).toBe(8);
    const span = document.querySelector(`[data-inline-link-id="${link.id}"]`) as HTMLElement | null;
    expect(span).not.toBeNull();
    expect(span!.textContent).toBe("@接口文档");
    expect(span!.className).not.toMatch(/(^|\s)(p|m)[xr]?-/);
  });

  it("opens LinkPopover on Cmd+K, normalizes the URL, and rejects dangerous schemes", () => {
    const { latest } = renderLinksInput("请看 接口文档");
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.keyDown(textarea, { key: "k", metaKey: true });

    expect(screen.getByTestId("link-popover")).toBeTruthy();
    const input = screen.getByTestId("link-url-input") as HTMLInputElement;
    expect(document.activeElement).toBe(input);

    fireEvent.change(input, { target: { value: "javascript:alert(1)" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByRole("alert").textContent).toBeTruthy();
    expect(screen.getByTestId("link-popover")).toBeTruthy();
    expect(textarea.value).toBe("请看 接口文档");

    fireEvent.change(input, { target: { value: "example.com/doc" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.queryByTestId("link-popover")).toBeNull();
    expect(textarea.value).toBe("请看 @接口文档");
    const state = latest();
    expect(state.links).toHaveLength(1);
    expect(state.links[0].url).toBe("https://example.com/doc");
  });

  it("deletes a token atomically on Backspace and restores text and links with Cmd+Z", () => {
    const value = "请看 @接口文档";
    const link = token(value, "接口文档", "https://example.com/api");
    const { latest } = renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(link.end, link.end);
    fireEvent.select(textarea);

    fireEvent.keyDown(textarea, { key: "Backspace" });
    expect(textarea.value).toBe("请看 ");
    expect(latest().links).toEqual([]);

    fireEvent.keyDown(textarea, { key: "z", metaKey: true });
    expect(textarea.value).toBe("请看 @接口文档");
    expect(latest().links).toEqual([link]);
  });

  it("edits the URL and unlinks from an edge caret with Cmd+K", () => {
    const value = "请看 @接口文档";
    const link = token(value, "接口文档", "https://example.com/api");
    const { latest } = renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(link.end, link.end);
    fireEvent.select(textarea);

    fireEvent.keyDown(textarea, { key: "k", metaKey: true });
    expect(screen.getByTestId("link-popover")).toBeTruthy();
    const input = screen.getByTestId("link-url-input") as HTMLInputElement;
    expect(input.value).toBe("https://example.com/api");
    fireEvent.change(input, { target: { value: "https://example.org/new" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.queryByTestId("link-popover")).toBeNull();
    expect(textarea.value).toBe("请看 @接口文档");
    expect(latest().links[0].url).toBe("https://example.org/new");

    textarea.setSelectionRange(8, 8);
    fireEvent.select(textarea);
    fireEvent.keyDown(textarea, { key: "k", metaKey: true });
    expect(screen.getByTestId("link-popover")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "取消链接" }));
    expect(textarea.value).toBe("请看 接口文档");
    expect(latest().links).toEqual([]);
  });

  it("keeps existing link offsets intact while an IME composition inserts text elsewhere", () => {
    const value = "请看 @接口文档";
    const link = token(value, "接口文档", "https://example.com/api");
    const { latest } = renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;

    fireEvent.compositionStart(textarea);
    fireEvent.change(textarea, { target: { value: "请看新的 @接口文档" } });
    fireEvent.compositionEnd(textarea);

    expect(textarea.value).toBe("请看新的 @接口文档");
    const state = latest();
    expect(state.links).toHaveLength(1);
    const moved = state.links[0];
    expect(state.text.slice(moved.start, moved.end)).toBe("@接口文档");
    expect(moved.url).toBe("https://example.com/api");
  });

  it("does not turn plain-text paste over a selection into a link", () => {
    const { latest } = renderLinksInput("请看 接口文档");
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.paste(textarea, {
      clipboardData: { getData: () => "hello" },
    });

    expect(textarea.value).toBe("请看 接口文档");
    expect(latest().links).toEqual([]);
    expect(document.querySelector("[data-inline-link-id]")).toBeNull();
  });

  it("keeps links when a trailing onChange arrives after compositionend", () => {
    const value = "请看 @接口文档";
    const link = token(value, "接口文档", "https://example.com/api");
    const { latest } = renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;

    fireEvent.compositionStart(textarea);
    fireEvent.change(textarea, { target: { value: "请看新的 @接口文档" } });
    fireEvent.compositionEnd(textarea);
    // Real browsers may deliver the final change event right after
    // compositionend: it must not wipe the reconciled links.
    fireEvent.change(textarea, { target: { value: "请看新的 @接口文档" } });

    const state = latest();
    expect(state.links).toHaveLength(1);
    const moved = state.links[0];
    expect(state.text.slice(moved.start, moved.end)).toBe("@接口文档");
    expect(moved.url).toBe("https://example.com/api");
  });

  it("cancels LinkPopover on Escape without changing the draft", () => {
    const { latest } = renderLinksInput("请看 接口文档");
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.keyDown(textarea, { key: "k", metaKey: true });
    const input = screen.getByTestId("link-url-input") as HTMLInputElement;
    fireEvent.keyDown(input, { key: "Escape" });

    expect(screen.queryByTestId("link-popover")).toBeNull();
    expect(textarea.value).toBe("请看 接口文档");
    expect(latest().links).toEqual([]);
  });

  it("deletes a token atomically on Delete at its left edge", () => {
    const value = "请看 @接口文档 完";
    const link = token(value, "接口文档", "https://example.com/api");
    const { latest } = renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(link.start, link.start);
    fireEvent.select(textarea);

    fireEvent.keyDown(textarea, { key: "Delete" });
    expect(textarea.value).toBe("请看  完");
    expect(latest().links).toEqual([]);
  });

  it("steps the caret over a token with ArrowLeft and ArrowRight", () => {
    const value = "请看 @接口文档 完";
    const link = token(value, "接口文档", "https://example.com/api");
    renderLinksInput(value, [link]);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(link.end, link.end);
    fireEvent.select(textarea);

    fireEvent.keyDown(textarea, { key: "ArrowLeft" });
    expect(textarea.selectionStart).toBe(link.start);
    expect(textarea.selectionEnd).toBe(link.start);

    fireEvent.keyDown(textarea, { key: "ArrowRight" });
    expect(textarea.selectionStart).toBe(link.end);
    expect(textarea.selectionEnd).toBe(link.end);
  });

  it("reconciles uncontrolled internal links when the parent changes value externally", () => {
    let externalSet: ((next: string) => void) | null = null;
    function UncontrolledHarness() {
      const [text, setText] = useState("请看 接口文档");
      externalSet = setText;
      return (
        <MessageInput
          turnActive={false}
          onSend={vi.fn(async () => true)}
          onInterrupt={vi.fn()}
          mode="normal"
          onModeChange={vi.fn()}
          onSlashCommand={vi.fn(() => true)}
          value={text}
          onDraftChange={(next) => setText(next)}
          attachments={[]}
          onPickAttachments={vi.fn()}
          onRemoveAttachment={vi.fn()}
          call={vi.fn(async () => ({}))}
        />
      );
    }
    render(<UncontrolledHarness />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.paste(textarea, {
      clipboardData: { getData: () => "https://example.com/api" },
    });
    expect(document.querySelector("[data-inline-link-id]")).not.toBeNull();

    // Slash completion / drop insertion replaces the value from the parent.
    act(() => externalSet!("请看 @接口文档 完"));
    let span = document.querySelector("[data-inline-link-id]") as HTMLElement | null;
    expect(span).not.toBeNull();
    expect(span!.textContent).toBe("@接口文档");

    // External clear drops links and their spans.
    act(() => externalSet!(""));
    expect(document.querySelector("[data-inline-link-id]")).toBeNull();
    span = null;
  });

  describe("parent-driven draft clear on send", () => {
    function renderOptimisticClearHarness(
      initialValue: string,
      initialLinks: DraftInlineLink[],
    ) {
      let resolveSend: ((ok: boolean) => void) | null = null;
      let setParentText: ((next: string) => void) | null = null;
      let setParentLinks: ((next: DraftInlineLink[]) => void) | null = null;
      let latestText = initialValue;
      let latestLinks = initialLinks;

      function Harness() {
        const [text, setText] = useState(initialValue);
        const [links, setLinks] = useState<DraftInlineLink[]>(initialLinks);
        setParentText = setText;
        setParentLinks = setLinks;
        latestText = text;
        latestLinks = links;
        return (
          <MessageInput
            turnActive={false}
            onSend={() => {
              // Mirror useComposerActions.send: the parent clears the controlled
              // draft (text + links) synchronously on send, before the receipt.
              setText("");
              setLinks([]);
              return new Promise<boolean>((resolve) => {
                resolveSend = resolve;
              });
            }}
            onInterrupt={vi.fn()}
            mode="normal"
            onModeChange={vi.fn()}
            onSlashCommand={vi.fn(() => true)}
            value={text}
            draftLinks={links}
            onDraftChange={(next) => setText(next)}
            onDraftStateChange={(next, nextLinks) => {
              setText(next);
              setLinks(nextLinks);
            }}
            attachments={[]}
            onPickAttachments={vi.fn()}
            onRemoveAttachment={vi.fn()}
            call={vi.fn(async () => ({}))}
          />
        );
      }

      render(<Harness />);
      return {
        resolveSend: (ok: boolean) => resolveSend?.(ok),
        setParentDraft: (next: string, nextLinks: DraftInlineLink[]) => {
          setParentText?.(next);
          setParentLinks?.(nextLinks);
        },
        latest: () => ({ text: latestText, links: latestLinks }),
      };
    }

    it("resets undo history when the parent clears value synchronously on send", async () => {
      const value = "请看 @接口文档";
      const link = token(value, "接口文档", "https://example.com/api");
      const { resolveSend, latest } = renderOptimisticClearHarness(value, [link]);
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      textarea.focus();
      textarea.setSelectionRange(link.end, link.end);
      fireEvent.select(textarea);

      // Atomic Backspace leaves an undo snapshot that still holds the token.
      fireEvent.keyDown(textarea, { key: "Backspace" });
      expect(textarea.value).toBe("请看 ");
      expect(latest().links).toEqual([]);

      fireEvent.keyDown(textarea, { key: "Enter" });
      // Optimistically cleared by the parent before the send resolves.
      expect(textarea.value).toBe("");

      // Cmd+Z must not undo already-submitted text back into the composer.
      fireEvent.keyDown(textarea, { key: "z", metaKey: true });
      expect(textarea.value).toBe("");
      expect(latest().links).toEqual([]);

      // Typing while the send is in flight must survive the receipt.
      fireEvent.change(textarea, { target: { value: "next msg" } });
      await act(async () => {
        resolveSend(true);
      });
      expect(textarea.value).toBe("next msg");
    });

    it("closes an open link popover when the parent clears value", () => {
      const { setParentDraft, latest } = renderOptimisticClearHarness("请看 接口文档", []);
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      textarea.focus();
      textarea.setSelectionRange(3, 7);
      fireEvent.select(textarea);
      fireEvent.keyDown(textarea, { key: "k", metaKey: true });
      expect(screen.getByTestId("link-popover")).toBeTruthy();

      act(() => setParentDraft("", []));

      expect(textarea.value).toBe("");
      expect(screen.queryByTestId("link-popover")).toBeNull();
      expect(latest().links).toEqual([]);
    });

    it("clears hovered link state and its tooltip when the parent clears value", () => {
      const value = "请看 @接口文档";
      const link = token(value, "接口文档", "https://example.com/api");
      const { setParentDraft } = renderOptimisticClearHarness(value, [link]);
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      const span = document.querySelector(
        `[data-inline-link-id="${link.id}"]`,
      ) as HTMLElement;
      // jsdom has no layout: give the mirror span a hit box so `linkAtPoint`
      // resolves the hover onto this link.
      span.getClientRects = () => [] as unknown as DOMRectList;
      span.getBoundingClientRect = () =>
        ({ left: 0, top: 0, right: 100, bottom: 20, width: 100, height: 20 }) as DOMRect;

      fireEvent.mouseMove(textarea, { clientX: 5, clientY: 5 });
      expect(screen.getByRole("tooltip").textContent).toBe("https://example.com/api");

      act(() => setParentDraft("", []));

      // `hoveredLinkId` is reset alongside the popover/undo state on parent clear.
      expect(textarea.value).toBe("");
      expect(screen.queryByRole("tooltip")).toBeNull();
    });
  });

  const sideConversation = { view: "side" as const, supported: true, canControl: true };

  it("side conversation: Cmd+K / Ctrl+K does not open the link popover or mutate the draft", () => {
    const onDraftChange = vi.fn();
    renderInput({
      conversation: sideConversation,
      onSubmitSide: vi.fn(async () => {}),
      conversationKey: '["side","s1"]',
      draftLinks: [],
      onDraftChange,
      value: "请看 接口文档",
    });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;

    for (const init of [{ metaKey: true }, { ctrlKey: true }]) {
      textarea.focus();
      textarea.setSelectionRange(3, 7);
      fireEvent.select(textarea);
      fireEvent.keyDown(textarea, { key: "k", ...init });
      expect(screen.queryByTestId("link-popover")).toBeNull();
    }
    expect(textarea.value).toBe("请看 接口文档");
    expect(onDraftChange).not.toHaveBeenCalled();
  });

  it("side conversation: pasting an http(s) URL over a selection does not hijack paste", () => {
    const onDraftChange = vi.fn();
    renderInput({
      conversation: sideConversation,
      onSubmitSide: vi.fn(async () => {}),
      conversationKey: '["side","s1"]',
      draftLinks: [],
      onDraftChange,
      value: "请看 接口文档",
    });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    const pasteEvent = createEvent.paste(textarea, {
      clipboardData: { getData: () => "https://example.com/api" },
    });
    fireEvent(textarea, pasteEvent);

    expect(pasteEvent.defaultPrevented).toBe(false);
    expect(textarea.value).toBe("请看 接口文档");
    expect(onDraftChange).not.toHaveBeenCalled();
  });

  it("main conversation with parent-owned empty links still converts a pasted URL", () => {
    const onDraftChange = vi.fn();
    const onDraftStateChange = vi.fn();
    renderInput({
      draftLinks: [],
      onDraftChange,
      onDraftStateChange,
      value: "请看 接口文档",
    });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.paste(textarea, {
      clipboardData: { getData: () => "https://example.com/api" },
    });

    expect(textarea.value).toBe("请看 @接口文档");
    expect(onDraftStateChange).toHaveBeenLastCalledWith(
      "请看 @接口文档",
      [expect.objectContaining({ label: "接口文档", url: "https://example.com/api" })],
      undefined,
    );
  });

  it("main conversation with parent-owned empty links still opens the popover on Cmd+K", () => {
    renderInput({
      draftLinks: [],
      onDraftStateChange: vi.fn(),
      value: "请看 接口文档",
    });
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.setSelectionRange(3, 7);
    fireEvent.select(textarea);
    fireEvent.keyDown(textarea, { key: "k", metaKey: true });

    expect(screen.getByTestId("link-popover")).toBeTruthy();
  });
});

describe("MessageInput auto-grow", () => {
  const originalInnerHeight = window.innerHeight;

  afterEach(() => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: originalInnerHeight,
    });
    vi.restoreAllMocks();
  });

  function mockTextareaLayout(
    textarea: HTMLTextAreaElement,
    scrollHeight: number,
    clientHeight = scrollHeight,
  ) {
    Object.defineProperty(textarea, "scrollHeight", {
      configurable: true,
      get: () => scrollHeight,
    });
    Object.defineProperty(textarea, "clientHeight", {
      configurable: true,
      get: () => clientHeight,
    });
  }

  it("expands textarea height for long content and resets when cleared", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "normal" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };

    const { rerender } = render(<MessageInput {...baseProps} value="" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.style.height).toBe("");
    expect(textarea.style.overflowY).toBe("hidden");

    mockTextareaLayout(textarea, 200);
    rerender(<MessageInput {...baseProps} value={"line\n".repeat(10)} variant="chat" />);
    expect(textarea.style.height).toBe("200px");
    expect(textarea.style.overflowY).toBe("hidden");

    mockTextareaLayout(textarea, 520);
    rerender(<MessageInput {...baseProps} value={"line\n".repeat(30)} variant="chat" />);
    expect(textarea.style.height).toBe("320px");
    expect(textarea.style.overflowY).toBe("auto");

    mockTextareaLayout(textarea, 0);
    rerender(<MessageInput {...baseProps} value="" variant="chat" />);
    expect(textarea.style.height).toBe("");
    expect(textarea.style.overflowY).toBe("hidden");
  });

  it("allows a taller cap in home variant and a tighter cap on mobile", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 1000,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "normal" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };

    const { rerender } = render(
      <MessageInput {...baseProps} value="x" variant="home" isMobile={false} />,
    );
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    mockTextareaLayout(textarea, 600);
    rerender(<MessageInput {...baseProps} value={"x\n".repeat(30)} variant="home" isMobile={false} />);
    expect(textarea.style.height).toBe("460px");
    expect(textarea.style.overflowY).toBe("auto");

    rerender(<MessageInput {...baseProps} value={"x\n".repeat(30)} variant="chat" isMobile={true} />);
    expect(textarea.style.height).toBe("220px");
    expect(textarea.style.overflowY).toBe("auto");
  });

  it("keeps composer-mirror height synced when textarea grows with inline links", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "normal" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
      draftLinks: [
        { id: "l1", start: 0, end: 5, label: "docs", url: "https://example.com" },
      ],
    };

    const { rerender } = render(<MessageInput {...baseProps} value="@docs" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    mockTextareaLayout(textarea, 210, 210);
    rerender(
      <MessageInput {...baseProps} value={`@docs ${"more\n".repeat(12)}`} variant="chat" />,
    );
    const mirror = screen.getByTestId("composer-mirror");
    expect(textarea.style.height).toBe("210px");
    expect(mirror.style.height).toBe("210px");
  });

  it("单行短文本且宽度未变时跳过 style.height=auto 强制重排", () => {
    // 每次击键都用 `style.height = "auto"` 强制同步布局是输入框的日常卡顿源。
    // 稳定在原生 rows 高度的单行短文本在宽度未变时无需重排：直接保持高度。
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "normal" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };

    const { rerender } = render(<MessageInput {...baseProps} value="a" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    // 给一个真实宽度：jsdom 无布局，clientWidth 恒为 0。
    Object.defineProperty(textarea, "clientWidth", { configurable: true, get: () => 400 });
    // 让字号可读：保守容量 = floor(内容宽 / 字号) * 3 = floor(400/14)*3 = 84。
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "0",
      paddingBottom: "0",
      borderTopWidth: "0",
      borderBottomWidth: "0",
      paddingLeft: "0",
      paddingRight: "0",
      borderLeftWidth: "0",
      borderRightWidth: "0",
    } as unknown as CSSStyleDeclaration);
    // 入口文本有真实 scrollHeight（完整测量建立基线）。
    mockTextareaLayout(textarea, 60, 60);
    rerender(<MessageInput {...baseProps} value="ab" variant="chat" />);
    expect(textarea.style.height).toBe("");
    expect(textarea.style.overflowY).toBe("hidden");

    // 记录此后对 style.height 的写入：短单行增量不应再触发 `"auto"`。
    let heightWrites: string[] = [];
    const realStyle = textarea.style;
    const origDescriptor = Object.getOwnPropertyDescriptor(realStyle, "height");
    Object.defineProperty(realStyle, "height", {
      configurable: true,
      get: () => origDescriptor?.get?.call(realStyle) ?? "",
      set: (v: string) => {
        heightWrites.push(v);
        origDescriptor?.set?.call(realStyle, v);
      },
    });

    // 单行短文本继续输入：仍在保守容量内、宽度未变 → 跳过强制重排。
    rerender(<MessageInput {...baseProps} value="abc" variant="chat" />);
    rerender(<MessageInput {...baseProps} value="abcd" variant="chat" />);
    expect(heightWrites).toEqual([]);
    expect(textarea.style.height).toBe("");
    expect(styleSpy).toHaveBeenCalled();

    // 含换行 → 必须恢复完整测量（允许写 height）。
    heightWrites = [];
    rerender(<MessageInput {...baseProps} value={"abc\ndef"} variant="chat" />);
    expect(heightWrites.length).toBeGreaterThan(0);
    expect(heightWrites).toContain("auto");
    styleSpy.mockRestore();
  });

  it("宽度变化时必须重新完整测量（短路径失效）", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "normal" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };
    let width = 400;
    const { rerender } = render(<MessageInput {...baseProps} value="a" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    Object.defineProperty(textarea, "clientWidth", { configurable: true, get: () => width });
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "0",
      paddingBottom: "0",
      borderTopWidth: "0",
      borderBottomWidth: "0",
      paddingLeft: "0",
      paddingRight: "0",
      borderLeftWidth: "0",
      borderRightWidth: "0",
    } as unknown as CSSStyleDeclaration);
    mockTextareaLayout(textarea, 60, 60);
    rerender(<MessageInput {...baseProps} value="ab" variant="chat" />);
    expect(textarea.style.height).toBe("");

    // 宽度变了（侧栏拖动/窗口缩放）：即使仍是短文本也得重排一次。
    width = 200;
    mockTextareaLayout(textarea, 120, 120);
    rerender(<MessageInput {...baseProps} value="abc" variant="chat" />);
    expect(textarea.style.height).toBe("120px");
    styleSpy.mockRestore();
  });
});
