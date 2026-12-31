/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RuntimeField } from "../lib/runtimeSettings";
import { RuntimeFieldRow } from "./RuntimeFieldRow";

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
  max: null,
  ...over,
});

const labelFor = (_key: string, raw: string) => (raw === "" ? "—" : raw);

describe("RuntimeFieldRow", () => {
  it("shows default text and omits restore button when field value is null", () => {
    render(
      <RuntimeFieldRow
        field={makeField({ value: null, default: "200" })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("默认 200")).toBeTruthy();
    expect(screen.queryByText(/已设为/)).toBeNull();
    expect(screen.queryByRole("button", { name: "恢复默认" })).toBeNull();
  });

  it("shows customised badge, dirty badge, host override badge and restore button", () => {
    const onRestore = vi.fn();
    const { container } = render(
      <RuntimeFieldRow
        field={makeField({
          value: 500,
          host_source: "override",
          host_value: 999,
        })}
        value="600"
        isDirty={true}
        saving={false}
        onChange={vi.fn()}
        onRestore={onRestore}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("已设为 500")).toBeTruthy();
    const dirty = screen.getByText("未保存");
    expect(dirty).toBeTruthy();
    // 未保存徽标走语义警示色：字面色阶（`bg-amber-500/15`）在亮/暗主题下失控。
    expect(dirty.className).toContain("text-trace-warning");
    expect(dirty.className).toContain("bg-trace-warning/15");
    expect(container.innerHTML).not.toMatch(/(bg|text|border)-(emerald|red|amber)-/);
    expect(screen.getByText("宿主启动覆盖：999")).toBeTruthy();

    const restoreBtn = screen.getByRole("button", { name: "恢复默认" });
    fireEvent.click(restoreBtn);
    expect(onRestore).toHaveBeenCalledTimes(1);
  });

  it("shows environment badge when host_source is environment", () => {
    render(
      <RuntimeFieldRow
        field={makeField({
          value: null,
          host_source: "environment",
          host_value: 120,
        })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("宿主环境变量：120")).toBeTruthy();
  });

  it("renders full-width vertical layout for agent.system_prompt", () => {
    const { container } = render(
      <RuntimeFieldRow
        field={makeField({
          key: "agent.system_prompt",
          label: "系统提示词",
          type: "text",
          default: "",
        })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    const row = container.firstElementChild as HTMLElement;
    expect(row.getAttribute("data-layout")).toBe("full-width");
    expect(screen.getByLabelText("系统提示词").tagName).toBe("TEXTAREA");
  });
});
