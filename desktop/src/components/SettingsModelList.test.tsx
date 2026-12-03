/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { SettingsModelList } from "./SettingsModelList";
import type { ModelEntryView } from "../lib/models";

afterEach(cleanup);

function makeEntry(overrides: Partial<ModelEntryView> = {}): ModelEntryView {
  return {
    name: "Claude",
    provider: "anthropic",
    api_url: "https://api.anthropic.com",
    model: "claude-sonnet-4-5",
    has_key: true,
    api_key_masked: "••••1234",
    ...overrides,
  };
}

describe("SettingsModelList", () => {
  it("renders concise rows with badges and omits raw URL and key mask", () => {
    const models = [
      makeEntry({
        name: "Primary",
        model: "claude-sonnet-4-5",
        provider: "anthropic",
        api_url: "https://secret-gateway.example/anthropic",
        api_key_masked: "••••9876",
        reasoning_capabilities: {
          anthropic: { supported: ["low", "medium", "high", "max"], probed_at: 1 },
        },
      }),
      makeEntry({
        name: "Worker",
        model: "gpt-4.1-mini",
        provider: "openai",
        api_url: "https://gateway.example",
        has_key: false,
        api_key_masked: "",
      }),
    ];

    const { container } = render(
      <SettingsModelList
        models={models}
        defaultModel="Primary"
        subagentModel="Worker"
        probing={new Set()}
        isMobile={false}
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    expect(container.querySelector("table")).toBeNull();
    expect(container.querySelectorAll("[data-model-row]")).toHaveLength(2);

    // Status badges
    expect(screen.getByText("默认")).toBeTruthy();
    expect(screen.getByText("子代理")).toBeTruthy();
    expect(screen.getByText("缺 /v1?")).toBeTruthy();
    expect(screen.getByText("未设密钥")).toBeTruthy();

    // Effort summary capped at 3 chips + +1
    expect(screen.getByText("low")).toBeTruthy();
    expect(screen.getByText("medium")).toBeTruthy();
    expect(screen.getByText("high")).toBeTruthy();
    expect(screen.getByText("+1")).toBeTruthy();
    expect(screen.getByText("未探测")).toBeTruthy();

    // URL and masked key are intentionally hidden from the main list
    expect(screen.queryByText(/secret-gateway\.example/)).toBeNull();
    expect(screen.queryByText("••••9876")).toBeNull();

    // 桌面端溢出防护：名称与模型标识必须截断，且全文留在 title 里。
    const nameSpan = container.querySelector('[title="Primary"]') as HTMLElement;
    expect(nameSpan.className).toContain("truncate");
    expect(nameSpan.className).not.toContain("break-all");
    const modelSpan = container.querySelector('[title="claude-sonnet-4-5"]') as HTMLElement;
    expect(modelSpan.className).toContain("truncate");
  });

  it("wires edit, reprobe, delete callbacks and disables reprobe while probing", () => {
    const onEdit = vi.fn();
    const onReprobe = vi.fn();
    const onDelete = vi.fn();
    const entry = makeEntry({ name: "A" });

    const { rerender } = render(
      <SettingsModelList
        models={[entry]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set()}
        isMobile={false}
        onEdit={onEdit}
        onReprobe={onReprobe}
        onDelete={onDelete}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    expect(onEdit).toHaveBeenCalledWith(entry);

    fireEvent.click(screen.getByRole("button", { name: "重新探测 A" }));
    expect(onReprobe).toHaveBeenCalledWith("A");

    fireEvent.click(screen.getByRole("button", { name: "删除 A" }));
    expect(onDelete).toHaveBeenCalledWith("A");

    rerender(
      <SettingsModelList
        models={[entry]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set(["A"])}
        isMobile={false}
        onEdit={onEdit}
        onReprobe={onReprobe}
        onDelete={onDelete}
      />,
    );

    const probeBtn = screen.getByRole("button", { name: "重新探测 A" }) as HTMLButtonElement;
    expect(probeBtn.disabled).toBe(true);
    expect(probeBtn.textContent).toBe("探测中…");
  });

  it("uses mobile card markers and 44px-friendly buttons when isMobile is true", () => {
    const { container } = render(
      <SettingsModelList
        models={[makeEntry({ name: "A" })]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set()}
        isMobile
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    expect(container.querySelector("[data-model-card]")).toBeTruthy();
    const probeBtn = screen.getByRole("button", { name: "重新探测 A" });
    expect(probeBtn.textContent).toBe("重新探测");
    expect(probeBtn.className).toContain("py-2");

    // 手机端不能靠省略号藏名称：名称与模型标识都完整换行。
    const nameSpan = container.querySelector('[title="A"]') as HTMLElement;
    expect(nameSpan.className).toContain("break-all");
    expect(nameSpan.className).not.toContain("truncate");
    const modelSpan = container.querySelector('[title="claude-sonnet-4-5"]') as HTMLElement;
    expect(modelSpan.className).toContain("break-all");
    expect(modelSpan.className).not.toContain("truncate");
  });
});

describe("SettingsModelList per-role badges", () => {
  it("shows the roles bound to each model, in canonical role order", () => {
    const { container } = render(
      <SettingsModelList
        models={[makeEntry({ name: "fast" }), makeEntry({ name: "opus" })]}
        defaultModel={null}
        subagentModel={null}
        subagentRoleModels={{ review: "opus", explore: "fast" }}
        probing={new Set()}
        isMobile={false}
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    const rows = container.querySelectorAll("[data-model-row]");
    expect(rows).toHaveLength(2);

    expect(within(rows[0] as HTMLElement).getByText("Explore")).toBeTruthy();
    expect(within(rows[0] as HTMLElement).queryByText("Review")).toBeNull();
    expect(within(rows[1] as HTMLElement).getByText("Review")).toBeTruthy();
    expect(within(rows[1] as HTMLElement).queryByText("Explore")).toBeNull();
  });

  it("shows every role badge on one model and keeps the existing badges", () => {
    const { container } = render(
      <SettingsModelList
        models={[makeEntry({ name: "all" })]}
        defaultModel="all"
        subagentModel="all"
        subagentRoleModels={{ explore: "all", plan: "all", coding: "all", review: "all", chore: "all" }}
        probing={new Set()}
        isMobile={false}
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    const row = container.querySelector("[data-model-row]") as HTMLElement;
    for (const label of ["默认", "子代理", "Explore", "Plan", "Coding", "Review", "Chore"]) {
      expect(within(row).getByText(label)).toBeTruthy();
    }
    // 角标按角色规范顺序排列，Chore 追加在末尾。
    const badges = within(row)
      .getAllByText(/^(Explore|Plan|Coding|Review|Chore)$/)
      .map((el) => el.textContent);
    expect(badges).toEqual(["Explore", "Plan", "Coding", "Review", "Chore"]);
  });

  it("renders no role badges when the prop is omitted (old backend)", () => {
    const { container } = render(
      <SettingsModelList
        models={[makeEntry({ name: "A" })]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set()}
        isMobile={false}
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    const row = container.querySelector("[data-model-row]") as HTMLElement;
    for (const label of ["Explore", "Plan", "Coding", "Review", "Chore"]) {
      expect(within(row).queryByText(label)).toBeNull();
    }
  });
});
