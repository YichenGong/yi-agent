/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RuntimeField } from "../lib/runtimeSettings";
import {
  RuntimeFieldControl,
  isBinarySelectField,
  isFullWidthField,
} from "./RuntimeFieldControl";

afterEach(cleanup);

const makeField = (over: Partial<RuntimeField> = {}): RuntimeField => ({
  key: "agent.max_turns",
  group: "agent",
  label: "最大轮次",
  type: "number",
  value: null,
  default: "5000",
  description: "一次对话里 agent 最多执行的轮数",
  options: [],
  min: 1,
  max: 100000,
  ...over,
});

const labelFor = (key: string, raw: string) => {
  if (raw === "") return "—";
  if (key === "power.prevent_idle_sleep") {
    return raw === "true" ? "开" : raw === "false" ? "关" : raw;
  }
  if (key === "startup.sandbox") {
    const map: Record<string, string> = {
      "read-only": "只读",
      "workspace-write": "工作区可写",
      "danger-full-access": "完全访问",
    };
    return map[raw] ?? raw;
  }
  return raw;
};

describe("RuntimeFieldControl helpers", () => {
  it("classifies 2-option select as binary segmented control and 3-option select as dropdown", () => {
    expect(
      isBinarySelectField(
        makeField({
          key: "power.prevent_idle_sleep",
          type: "select",
          options: ["true", "false"],
          default: "true",
        }),
      ),
    ).toBe(true);
    expect(
      isBinarySelectField(
        makeField({
          key: "startup.sandbox",
          type: "select",
          options: ["read-only", "workspace-write", "danger-full-access"],
          default: "workspace-write",
        }),
      ),
    ).toBe(false);
    expect(isBinarySelectField(makeField({ type: "number" }))).toBe(false);
  });

  it("marks agent.system_prompt as full-width field", () => {
    expect(isFullWidthField(makeField({ key: "agent.system_prompt", type: "text" }))).toBe(true);
    expect(isFullWidthField(makeField({ key: "agent.max_turns", type: "number" }))).toBe(false);
  });
});

describe("RuntimeFieldControl rendering & interaction", () => {
  it("renders a 3-segment radiogroup for 2-option select and emits raw option values or empty string", () => {
    const onChange = vi.fn();
    const powerField = makeField({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      options: ["true", "false"],
      default: "true",
    });

    render(
      <>
        <span id="lbl-power">{powerField.label}</span>
        <RuntimeFieldControl
          field={powerField}
          value=""
          inputId="runtime-power.prevent_idle_sleep"
          labelId="lbl-power"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const group = screen.getByRole("radiogroup", { name: "干活期间防止休眠" });
    expect(group).toBeTruthy();

    const defaultRadio = screen.getByRole("radio", { name: "默认（开）" });
    const onRadio = screen.getByRole("radio", { name: "开" });
    const offRadio = screen.getByRole("radio", { name: "关" });

    expect(defaultRadio.getAttribute("aria-checked")).toBe("true");
    expect(onRadio.getAttribute("aria-checked")).toBe("false");
    expect(offRadio.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(offRadio);
    expect(onChange).toHaveBeenCalledWith("false");

    fireEvent.click(defaultRadio);
    expect(onChange).toHaveBeenCalledWith("");
  });

  it("renders a styled native select for 3-option enum with Chinese labels", () => {
    const onChange = vi.fn();
    const sandboxField = makeField({
      key: "startup.sandbox",
      group: "startup",
      label: "默认沙箱档位",
      type: "select",
      options: ["read-only", "workspace-write", "danger-full-access"],
      default: "workspace-write",
    });

    render(
      <>
        <label htmlFor="runtime-startup.sandbox">{sandboxField.label}</label>
        <RuntimeFieldControl
          field={sandboxField}
          value=""
          inputId="runtime-startup.sandbox"
          labelId="lbl-sandbox"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const select = screen.getByLabelText("默认沙箱档位") as HTMLSelectElement;
    expect(select.tagName).toBe("SELECT");
    expect(select.options[0].textContent).toBe("未设置（默认 工作区可写）");
    fireEvent.change(select, { target: { value: "read-only" } });
    expect(onChange).toHaveBeenCalledWith("read-only");
  });

  it("renders number input with default placeholder and tabular-nums", () => {
    const onChange = vi.fn();
    const turnsField = makeField();
    render(
      <>
        <label htmlFor="runtime-agent.max_turns">{turnsField.label}</label>
        <RuntimeFieldControl
          field={turnsField}
          value=""
          inputId="runtime-agent.max_turns"
          labelId="lbl-turns"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const input = screen.getByLabelText("最大轮次") as HTMLInputElement;
    expect(input.type).toBe("number");
    expect(input.placeholder).toBe("默认 5000");
    fireEvent.change(input, { target: { value: "300" } });
    expect(onChange).toHaveBeenCalledWith("300");
  });

  it("renders full-width textarea for agent.system_prompt", () => {
    const onChange = vi.fn();
    const promptField = makeField({
      key: "agent.system_prompt",
      label: "系统提示词",
      type: "text",
      default: "",
    });
    render(
      <>
        <label htmlFor="runtime-agent.system_prompt">{promptField.label}</label>
        <RuntimeFieldControl
          field={promptField}
          value=""
          inputId="runtime-agent.system_prompt"
          labelId="lbl-prompt"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const box = screen.getByLabelText("系统提示词") as HTMLTextAreaElement;
    expect(box.tagName).toBe("TEXTAREA");
    expect(box.placeholder).toBe("留空表示使用默认系统提示词");
    fireEvent.change(box, { target: { value: "你是助手" } });
    expect(onChange).toHaveBeenCalledWith("你是助手");
  });
});
