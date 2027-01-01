/** @vitest-environment jsdom */
import { render, screen, cleanup } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { InstallProgressBar } from "./InstallProgressBar";

afterEach(cleanup);

const DETERMINATE = {
  transferredBytes: Math.round(6.4 * 1024 * 1024),
  totalBytes: Math.round(15.2 * 1024 * 1024),
  bytesPerSec: 327680,
  resumed: true,
  mode: "delta-zstd",
};

describe("InstallProgressBar", () => {
  it("renders a determinate progressbar with percent, sizes, speed and badges", () => {
    render(<InstallProgressBar label="正在下载远端组件…" progress={DETERMINATE} />);
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
    expect(bar.getAttribute("aria-valuemin")).toBe("0");
    expect(bar.getAttribute("aria-valuemax")).toBe("100");
    expect(screen.getByText("正在下载远端组件…")).toBeTruthy();
    expect(document.body.textContent).toContain("42%");
    expect(document.body.textContent).toContain("6.4 MB");
    expect(document.body.textContent).toContain("15.2 MB");
    expect(document.body.textContent).toContain("320 KB/s");
    expect(screen.getByText("已续传")).toBeTruthy();
    expect(screen.getByText("增量")).toBeTruthy();
  });

  it("omits the speed segment when bytesPerSec is absent and hides badges when not set", () => {
    render(
      <InstallProgressBar
        label="正在上传到远端…"
        progress={{ transferredBytes: 1024, totalBytes: 2048 }}
      />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("50");
    expect(document.body.textContent).toContain("50%");
    expect(document.body.textContent).not.toContain("/s");
    expect(document.body.textContent).not.toContain("已续传");
    expect(document.body.textContent).not.toContain("增量");
  });

  it("renders an indeterminate progressbar without aria-valuenow when totalBytes is missing", () => {
    render(
      <InstallProgressBar label="正在探测远端平台…" progress={{ transferredBytes: 0 }} />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBeNull();
    expect(screen.getByText("正在探测远端平台…")).toBeTruthy();
    expect(bar.querySelector('[class*="animate-pulse"]')).toBeTruthy();
    cleanup();

    render(<InstallProgressBar label="正在远端安装…" progress={null} />);
    const second = screen.getByRole("progressbar");
    expect(second.getAttribute("aria-valuenow")).toBeNull();
    expect(screen.getByText("正在远端安装…")).toBeTruthy();
  });

  it("renders a compact single-line layout with a 2px track", () => {
    const { container } = render(
      <InstallProgressBar compact label="正在下载远端组件…" progress={DETERMINATE} />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
    expect(bar.className).toContain("h-0.5");
    expect(document.body.textContent).toContain("正在下载远端组件…");
    expect(document.body.textContent).toContain("42%");
    // Compact mode drops the full size detail; the label truncates and the
    // percent/speed detail stays pinned outside the truncating node.
    expect(document.body.textContent).not.toContain("15.2 MB");
    const labelEl = screen.getByText("正在下载远端组件…");
    expect(labelEl.className).toContain("truncate");
    expect(labelEl.className).toContain("min-w-0");
    expect(labelEl.className).toContain("flex-1");
    const detailEl = screen.getByText("42% · 320 KB/s");
    expect(detailEl.className).toContain("shrink-0");
    expect(labelEl.contains(detailEl)).toBe(false);
    const row = labelEl.parentElement!;
    expect(row.className).toContain("flex");
    expect(row.className).toContain("min-w-0");
    expect(row.className).not.toContain("flex-col");
    expect(container.querySelectorAll(".truncate")).toHaveLength(1);
  });

  it("renders indeterminate pulsing bar with live detail text and no '0 B'", () => {
    render(
      <InstallProgressBar
        label="正在本地编译开发版…"
        progress={{
          transferredBytes: 0,
          mode: "zigbuild",
          detail: "yi-agent-app-server (18, 12s)",
        }}
      />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBeNull();
    expect(screen.getByText("正在本地编译开发版…")).toBeTruthy();
    expect(screen.getByText("yi-agent-app-server (18, 12s)")).toBeTruthy();
    expect(screen.queryByText(/0 B/)).toBeNull();
  });

  it("renders compact indeterminate bar with live detail text", () => {
    render(
      <InstallProgressBar
        compact
        label="正在本地编译开发版…"
        progress={{
          transferredBytes: 0,
          mode: "zigbuild",
          detail: "serde (4, 3s)",
        }}
      />,
    );
    expect(screen.getByText("正在本地编译开发版…")).toBeTruthy();
    expect(screen.getByText("serde (4, 3s)")).toBeTruthy();
  });

  it("renders a compact indeterminate layout as a single truncated label", () => {
    render(
      <InstallProgressBar
        compact
        label="正在探测远端平台…"
        progress={{ transferredBytes: 0 }}
      />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBeNull();
    const labelEl = screen.getByText("正在探测远端平台…");
    expect(labelEl.className).toContain("truncate");
    expect(labelEl.className).toContain("min-w-0");
    expect(document.body.textContent).not.toContain("%");
  });
});
