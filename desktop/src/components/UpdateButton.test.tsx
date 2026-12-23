// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../lib/i18n";
import { UpdateButton } from "./UpdateButton";
import type { UpdaterState } from "../lib/appUpdater";

afterEach(cleanup);

function renderButton(state: UpdaterState, runningCount = 0, onInstall = vi.fn()) {
  const res = render(
    <I18nProvider language="zh-CN">
      <UpdateButton state={state} runningCount={runningCount} onInstall={onInstall} />
    </I18nProvider>,
  );
  return { ...res, onInstall };
}

describe("UpdateButton", () => {
  it("renders nothing when idle or checking", () => {
    const r1 = renderButton({ phase: "idle" });
    expect(r1.container.querySelector("[data-update-button]")).toBeNull();
    cleanup();

    const r2 = renderButton({ phase: "checking" });
    expect(r2.container.querySelector("[data-update-button]")).toBeNull();
  });

  it("renders available label and installs immediately when no sessions are running", () => {
    const { onInstall } = renderButton({
      phase: "available",
      version: "0.1.26",
      notes: "Speed improvements",
    });
    const btn = screen.getByRole("button", { name: "下载新版本 v0.1.26" });
    expect(btn.textContent).toContain("下载新版本");
    expect(btn.getAttribute("title")).toContain("Speed improvements");

    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("prompts confirmation modal when sessions are running", () => {
    const { onInstall } = renderButton(
      { phase: "available", version: "0.1.26", notes: null },
      2,
    );

    fireEvent.click(screen.getByRole("button", { name: "下载新版本 v0.1.26" }));
    expect(onInstall).not.toHaveBeenCalled();

    const dialog = screen.getByRole("dialog");
    expect(dialog.textContent).toContain("当前有 2 个会话正在运行");

    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onInstall).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "下载新版本 v0.1.26" }));
    fireEvent.click(screen.getByRole("button", { name: "立即更新" }));
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows disabled download progress and installing state", () => {
    renderButton({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 42,
      totalBytes: 100,
      percent: 42,
    });
    const downloadingBtn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(downloadingBtn.disabled).toBe(true);
    expect(downloadingBtn.textContent).toContain("42%");
    cleanup();

    renderButton({ phase: "installing", version: "0.1.26" });
    const installingBtn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(installingBtn.disabled).toBe(true);
    expect(installingBtn.textContent).toContain("安装中…");
  });

  it("allows retrying from error phase", () => {
    const { onInstall } = renderButton({
      phase: "error",
      version: "0.1.26",
      message: "checksum failed",
    });
    const btn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(btn.disabled).toBe(false);
    expect(btn.getAttribute("title")).toContain("checksum failed");

    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
  });
});
