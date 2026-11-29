/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KanbanGuideModal } from "./KanbanGuideModal";

afterEach(() => {
  cleanup();
});

const emptySkills = {
  groups: [],
  roots: { project: "/p/.yi-agent/skills", user: "/u/.yi-agent/skills", system: "/s" },
};

const installedSkills = {
  groups: [
    {
      scope: "user",
      skills: [
        { name: "brainstorming", description: "", path: "/u/b" },
        { name: "writing-plans", description: "", path: "/u/w" },
        { name: "using-superpowers", description: "", path: "/u/u" },
      ],
    },
  ],
  roots: { project: "/p/.yi-agent/skills", user: "/u/.yi-agent/skills", system: "/s" },
};

describe("KanbanGuideModal", () => {
  it("open=false 时不渲染", () => {
    const call = vi.fn().mockResolvedValue(emptySkills);
    const { container } = render(
      <KanbanGuideModal
        open={false}
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={async () => {}}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
    expect(call).not.toHaveBeenCalled();
  });

  it("支持 3 步切换（下一步/上一步/顶部 tab）与 Esc 关闭", async () => {
    const onClose = vi.fn();
    const call = vi.fn().mockResolvedValue(installedSkills);
    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={onClose}
        onInstallSuperpowers={async () => {}}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText(/把「想清楚」和「写代码」拆开/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "下一步" }));
    expect(screen.getByText(/排队中/)).toBeTruthy();
    expect(screen.getByText(/待处理/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "下一步" }));
    expect(await screen.findByText(/Superpowers 已就绪/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "开始使用" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "上一步" }));
    expect(screen.getByText(/四列运转/)).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /设计理念/ }));
    expect(screen.getByText(/把「想清楚」和「写代码」拆开/)).toBeTruthy();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("未安装 Superpowers 时展示一键安装按钮，提交中禁用且失败内联报错", async () => {
    const call = vi.fn().mockResolvedValue(emptySkills);
    let rejectInstall!: (e: Error) => void;
    const onInstall = vi.fn(
      () =>
        new Promise<void>((_, reject) => {
          rejectInstall = reject;
        }),
    );

    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={onInstall}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    expect(await screen.findByText(/尚未安装 Superpowers/)).toBeTruthy();

    const btn = screen.getByRole("button", { name: "一键安装 Superpowers" });
    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "正在启动安装会话…" })).toHaveProperty(
      "disabled",
      true,
    );

    rejectInstall(new Error("连接已断开"));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText(/连接已断开/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "一键安装 Superpowers" })).toHaveProperty(
      "disabled",
      false,
    );
  });

  it("skill/list 报错时仍可点击一键安装与展开手动命令", async () => {
    const call = vi.fn().mockRejectedValue(new Error("rpc failed"));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={async () => {}}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    expect(await screen.findByText(/无法自动检测安装状态/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "一键安装 Superpowers" })).toBeTruthy();

    fireEvent.click(screen.getByText("手动安装命令"));
    fireEvent.click(screen.getByRole("button", { name: "复制命令" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    expect(await screen.findByText("已复制")).toBeTruthy();
  });

  it("剪贴板写入失败时不误报「已复制」", async () => {
    const call = vi.fn().mockResolvedValue(emptySkills);
    const writeText = vi.fn().mockRejectedValue(new Error("permission denied"));
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={async () => {}}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    expect(await screen.findByText(/尚未安装 Superpowers/)).toBeTruthy();

    fireEvent.click(screen.getByText("手动安装命令"));
    fireEvent.click(screen.getByRole("button", { name: "复制命令" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    // 等一个微任务确认 rejected 分支跑完，界面绝不能亮起「已复制」。
    await Promise.resolve();
    expect(screen.queryByText("已复制")).toBeNull();
  });
});
