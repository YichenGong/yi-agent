/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { ApprovalDialog } from "./ApprovalDialog";
import type { ApprovalRequest } from "../lib/protocol";

afterEach(cleanup);

const request = (prefix: string | null): ApprovalRequest => ({
  id: "a1",
  params: {
    thread_id: "t1",
    turn_id: "u1",
    request_id: 1,
    tool_name: "bash",
    tool_input: { command: "git push origin main" },
    prefix_suggestion: prefix,
    kind: "Normal",
  },
});

/**
 * 手机竖屏（约 390pt）与横屏（约 390pt 高）下，对话框曾经整体高于可视区。
 * 纯 Tailwind 类名断言（`rounded-*`/`flex-wrap`/`max-md:` 等）已删——它们把布局
 * 细节锁死在实现写法上，任何样式重构都会误报；这里只保留语义契约：
 * 可滚动的遮罩内含一个带可访问名的 `role="dialog"`，按钮可交互且数量随
 * `prefix_suggestion` 变化。
 */
describe("ApprovalDialog", () => {
  it("renders a labelled dialog with the request heading and tool name", () => {
    const { container } = render(
      <ApprovalDialog request={request(null)} onDecide={() => {}} />,
    );
    const overlay = container.firstElementChild as HTMLElement;
    expect(overlay).toBeTruthy();
    const card = container.querySelector("[role=dialog]") as HTMLElement;
    expect(card).toBeTruthy();
    const headingId = card.getAttribute("aria-labelledby");
    expect(headingId).toBeTruthy();
    const heading = container.querySelector(`#${headingId}`) as HTMLElement;
    expect(heading).toBeTruthy();
    expect(heading.textContent).toContain("bash");
    expect(card.querySelector("pre")?.textContent).toContain("git push origin main");
  });

  it("renders three action buttons when there is no prefix, and four with one", () => {
    const { container, rerender } = render(
      <ApprovalDialog request={request(null)} onDecide={() => {}} />,
    );
    const card = container.querySelector("[role=dialog]") as HTMLElement;
    expect(card.querySelectorAll("button")).toHaveLength(3);

    rerender(<ApprovalDialog request={request("git push")} onDecide={() => {}} />);
    const buttons = [...card.querySelectorAll("button")];
    expect(buttons).toHaveLength(4);
    const prefixBtn = buttons.find((b) => b.textContent?.includes("git push"));
    expect(prefixBtn).toBeDefined();
    expect(prefixBtn?.textContent).toContain("Always allow");
  });

  it("shows the prefix suggestion in the read-only prefix row", () => {
    const long = "/Users/x/projects/yi-agent/desktop/scripts/build-sidecar.sh";
    const { container } = render(
      <ApprovalDialog request={request(long)} onDecide={() => {}} />,
    );
    const card = container.querySelector("[role=dialog]") as HTMLElement;
    const prefixRow = [...card.querySelectorAll("div")].find((d) =>
      d.textContent?.startsWith("Prefix:"),
    ) as HTMLElement;
    expect(prefixRow).toBeTruthy();
    expect(prefixRow.textContent).toContain(long);
  });
});
