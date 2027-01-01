/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SettingsKanbanTab } from "./SettingsKanbanTab";
import { I18nProvider, setActiveLocale, t } from "../lib/i18n";
import type { KanbanConcurrencySettings } from "../lib/kanbanSettings";
import type { RpcClient } from "../lib/rpc";

const BASE_WINDOW = {
  days: "Mon-Fri",
  start: "00:00",
  end: "09:00",
  all_day: false,
  max_tasks: 5,
};

function makeSettings(
  overrides: Partial<KanbanConcurrencySettings> = {},
): KanbanConcurrencySettings {
  return {
    default_max_tasks: 3,
    windows: [BASE_WINDOW],
    auto_merge: false,
    effective_limit: 5,
    running_sessions: 2,
    ...overrides,
  };
}

function writeCalls(call: ReturnType<typeof vi.fn>): Record<string, unknown>[] {
  return call.mock.calls
    .filter(([method]) => method === "kanban/settingsWrite")
    .map(([, params]) => params as Record<string, unknown>);
}

function saveButton(): HTMLButtonElement {
  return screen.getByRole("button", { name: "保存" }) as HTMLButtonElement;
}

afterEach(() => {
  cleanup();
  // Provider 渲染期会写模块级 locale，不清会让后续中文断言翻成英文。
  setActiveLocale("zh-CN");
});

describe("SettingsKanbanTab", () => {
  it("loads settings, displays live load, and applies zero default limit on blur", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ effective_limit: 5, running_sessions: 2 }))
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 0, effective_limit: 0 }));

    render(<SettingsKanbanTab call={call} />);

    expect(await screen.findByText("当前生效上限")).toBeTruthy();
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("5");
    expect(screen.getByTestId("kanban-running-sessions").textContent).toBe("2");

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    expect(defaultInput.value).toBe("3");
    fireEvent.change(defaultInput, { target: { value: "0" } });
    fireEvent.blur(defaultInput);

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { default_max_tasks: 0 });
    });
    await waitFor(() => {
      expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("0");
    });
    expect(call).toHaveBeenCalledTimes(2);
    expect(saveButton().disabled).toBe(true);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the default 00:00-09:00 window visible and unchanged when default concurrency is saved", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 2 }))
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 1 }));

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    expect(startInput.value).toBe("00:00");

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.blur(defaultInput);

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { default_max_tasks: 1 });
    });
    // 只发默认并发数的补丁，时段既不进载荷也不被回执冲掉。
    expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);
    expect(startInput.value).toBe("00:00");
  });

  it("commits default max tasks on Enter and ignores the following blur", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings())
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 1 }));

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.keyDown(defaultInput, { key: "Enter" });

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { default_max_tasks: 1 });
    });

    // Enter 把服务端值同步成 1 之后，紧跟着的失焦不应重复发同一个值。
    fireEvent.blur(defaultInput);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("does not write when default max tasks is unchanged on blur", async () => {
    const call = vi.fn().mockResolvedValueOnce(makeSettings());

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.blur(defaultInput);
    await new Promise((resolve) => setTimeout(resolve, 10));

    expect(call).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("rejects invalid default max tasks on blur without writing and preserves the input", async () => {
    const call = vi.fn().mockResolvedValueOnce(makeSettings());

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.change(defaultInput, { target: { value: "-1" } });
    fireEvent.blur(defaultInput);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("默认并发数必须是 0 到 65535 之间的整数");
    expect(defaultInput.value).toBe("-1");
    expect(call).toHaveBeenCalledTimes(1);

    fireEvent.change(defaultInput, { target: { value: "" } });
    fireEvent.blur(defaultInput);

    expect((await screen.findByRole("alert")).textContent).toBe(
      "默认并发数必须是 0 到 65535 之间的整数",
    );
    expect(defaultInput.value).toBe("");
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("blocks invalid time ranges client-side and preserves user input", async () => {
    const call = vi.fn().mockResolvedValueOnce(makeSettings({ effective_limit: 3 }));

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "12:00" } });
    fireEvent.click(saveButton());

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(call).toHaveBeenCalledTimes(1);
    expect(startInput.value).toBe("12:00");
  });

  it("supports adding, reordering, and deleting windows", async () => {
    const call = vi.fn().mockResolvedValueOnce(
      makeSettings({
        windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 10 }],
      }),
    );

    render(<SettingsKanbanTab call={call} />);
    await screen.findByLabelText("默认并发数");

    fireEvent.click(screen.getByRole("button", { name: "添加时段" }));
    expect(screen.getByLabelText("时段 2 并发上限")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "上移时段 2" }));
    expect((screen.getByLabelText("时段 1 并发上限") as HTMLInputElement).value).toBe("5");
    expect(
      (screen.getByRole("button", { name: "下移时段 2" }) as HTMLButtonElement).disabled,
    ).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "下移时段 1" }));
    expect((screen.getByLabelText("时段 1 并发上限") as HTMLInputElement).value).toBe("10");
    expect((screen.getByLabelText("时段 2 并发上限") as HTMLInputElement).value).toBe("5");
    expect(
      (screen.getByRole("button", { name: "下移时段 2" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(
      (screen.getByRole("button", { name: "上移时段 1" }) as HTMLButtonElement).disabled,
    ).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "删除时段 1" }));
    expect(screen.queryByLabelText("时段 2 并发上限")).toBeNull();
  });

  it("keeps the user's input when the backend rejects the write", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ effective_limit: 3 }))
      .mockRejectedValueOnce(new Error("权限不足"));

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "01:00" } });
    fireEvent.click(saveButton());

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("保存失败：权限不足");
    expect(alert.textContent).not.toContain("Error: ");
    expect(startInput.value).toBe("01:00");
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("disables the last selected weekday and the time inputs when all-day is on", async () => {
    const call = vi.fn().mockResolvedValueOnce(
      makeSettings({
        windows: [{ days: "Mon", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }],
      }),
    );

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;

    const monday = screen.getByRole("button", { name: "时段 1 周一" });
    expect(monday.getAttribute("aria-pressed")).toBe("true");
    expect((monday as HTMLButtonElement).disabled).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "时段 1 周二" }));
    expect((monday as HTMLButtonElement).disabled).toBe(false);

    fireEvent.click(screen.getByLabelText("时段 1 全天"));
    expect(startInput.disabled).toBe(true);
  });

  it("blocks the editable form and offers a retry when the initial read fails", async () => {
    const call = vi.fn().mockRejectedValueOnce(new Error("daemon 未就绪"));

    render(<SettingsKanbanTab call={call} />);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("读取看板并发设置失败");
    expect(alert.textContent).not.toContain("Error: ");
    // 读取失败也是错误态：横幅必须用语义危险色。
    expect(alert.className).toContain("text-trace-danger");

    expect(screen.queryByLabelText("默认并发数")).toBeNull();
    expect(screen.queryByRole("button", { name: "保存" })).toBeNull();
    expect(screen.queryByText("当前生效上限")).toBeNull();
    expect(screen.getByRole("button", { name: "重新读取" })).toBeTruthy();
  });

  it("renders cards with surface elevation and semantic error banner", async () => {
    // 卡片底色用 `bg-surface/55`（SettingsSection）才能从 `bg-panel` 弹窗里浮起来；
    // 错误横幅走 `SettingsBanner tone="danger"`，即 `text-trace-danger`。
    // 沿用既有「读取失败」用例的 mock 写法：首次读成功，刷新时再失败。
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ effective_limit: 5, running_sessions: 2 }))
      .mockRejectedValueOnce(new Error("daemon 未就绪"));

    const view = render(<SettingsKanbanTab call={call} />);
    await screen.findByText("当前生效上限");

    const liveCard = view.container.querySelector<HTMLElement>(
      '[data-settings-section="kanban-live"]',
    );
    expect(liveCard).not.toBeNull();
    expect(liveCard!.innerHTML).toContain("bg-surface/55");

    fireEvent.click(screen.getByRole("button", { name: "刷新" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("刷新负载失败：daemon 未就绪");
    expect(alert.className).toContain("text-trace-danger");
  });

  it("renders effective limit and running sessions without nested bordered boxes", async () => {
    // 两个 KPI 直接坐在 `kanban-live` 这张唯一的卡片里，用 `divide-x` 分隔：
    // 不允许再各自套一层 `border` 子卡片（框框套框框）。
    render(<SettingsKanbanTab call={vi.fn(async () => makeSettings())} />);
    const effective = await screen.findByTestId("kanban-effective-limit");
    const running = screen.getByTestId("kanban-running-sessions");
    const effectiveCell = effective.parentElement!;
    const runningCell = running.parentElement!;
    expect(effectiveCell.className).not.toContain("border");
    expect(runningCell.className).not.toContain("border");
    expect(effectiveCell.parentElement?.className).toContain("divide-x");
  });

  it("reseeds the form from the server values when retrying after a failed load", async () => {
    const call = vi
      .fn()
      .mockRejectedValueOnce(new Error("daemon 未就绪"))
      .mockResolvedValueOnce(
        makeSettings({
          default_max_tasks: 7,
          windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 9 }],
          effective_limit: 4,
          running_sessions: 1,
        }),
      );

    render(<SettingsKanbanTab call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: "重新读取" }));

    expect(
      (await screen.findByLabelText("默认并发数") as HTMLInputElement).value,
    ).toBe("7");
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("4");
    expect(saveButton().disabled).toBe(true);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("applies auto_merge immediately with a partial patch and keeps the windows save disabled", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ auto_merge: false, effective_limit: 5 }))
      .mockResolvedValueOnce(
        makeSettings({ auto_merge: true, effective_limit: 3, running_sessions: 1 }),
      );

    render(<SettingsKanbanTab call={call} />);
    const checkbox = (await screen.findByRole("checkbox", {
      name: "自动合并",
    })) as HTMLInputElement;
    expect(checkbox.checked).toBe(false);

    fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(true);

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { auto_merge: true });
    });
    expect(writeCalls(call)).toEqual([{ auto_merge: true }]);
    expect(call).toHaveBeenCalledTimes(2);
    expect(saveButton().disabled).toBe(true);
    // 回执里的实时负载要同步到顶部卡片。
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("3");
    expect(screen.getByTestId("kanban-running-sessions").textContent).toBe("1");
  });

  it("rolls auto_merge back and shows an inline alert when the write fails", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ auto_merge: false }))
      .mockRejectedValueOnce(new Error("权限不足"));

    render(<SettingsKanbanTab call={call} />);
    const checkbox = (await screen.findByRole("checkbox", {
      name: "自动合并",
    })) as HTMLInputElement;

    fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(true);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("保存失败：权限不足");
    await waitFor(() => {
      expect(checkbox.checked).toBe(false);
    });
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("keeps dirty windows isolated while auto_merge and default concurrency save immediately", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ auto_merge: false, default_max_tasks: 3 }))
      .mockResolvedValueOnce(makeSettings({ auto_merge: true, default_max_tasks: 3 }))
      .mockResolvedValueOnce(makeSettings({ auto_merge: true, default_max_tasks: 1 }));

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "01:00" } });
    expect(saveButton().disabled).toBe(false);

    fireEvent.click(screen.getByRole("checkbox", { name: "自动合并" }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { auto_merge: true });
    });

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.blur(defaultInput);
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", { default_max_tasks: 1 });
    });

    expect(writeCalls(call)).toEqual([{ auto_merge: true }, { default_max_tasks: 1 }]);
    // 两次即时保存的回执都不许动时段草稿，也不许把保存按钮清成禁用。
    expect(startInput.value).toBe("01:00");
    expect(saveButton().disabled).toBe(false);
  });

  it("does not clobber text typed while a default concurrency write is in flight", async () => {
    let resolveFirstWrite: (value: KanbanConcurrencySettings) => void = () => {};
    const firstWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveFirstWrite = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 3 }))
      .mockReturnValueOnce(firstWrite);

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.blur(defaultInput);
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);
    });

    // 写还在路上时用户接着输入 2（尚未失焦）：回执回来不能把 2 冲成 1。
    fireEvent.change(defaultInput, { target: { value: "2" } });
    resolveFirstWrite(makeSettings({ default_max_tasks: 1 }));
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(defaultInput.value).toBe("2");

    // 随后失焦仍会把用户真正想要的 2 存下去。
    fireEvent.blur(defaultInput);
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([
        { default_max_tasks: 1 },
        { default_max_tasks: 2 },
      ]);
    });
  });

  it("still saves windows when the default concurrency input is invalid", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings())
      .mockResolvedValueOnce(
        makeSettings({ windows: [{ ...BASE_WINDOW, start: "01:00" }] }),
      );

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "01:00" } });

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "" } });
    fireEvent.blur(defaultInput);
    expect((await screen.findByRole("alert")).textContent).toBe(
      "默认并发数必须是 0 到 65535 之间的整数",
    );
    expect(call).toHaveBeenCalledTimes(1);

    fireEvent.click(saveButton());

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
        windows: [{ days: "Mon-Fri", start: "01:00", end: "09:00", all_day: false, max_tasks: 5 }],
      });
    });
    expect(await screen.findByRole("status")).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("已保存");
    await waitFor(() => {
      expect(saveButton().disabled).toBe(true);
    });
    expect(defaultInput.value).toBe("");
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("serializes rapid auto_merge toggles and lets only the latest receipt win", async () => {
    let resolveFirstWrite: (value: KanbanConcurrencySettings) => void = () => {};
    let resolveSecondWrite: (value: KanbanConcurrencySettings) => void = () => {};
    const firstWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveFirstWrite = resolve;
    });
    const secondWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveSecondWrite = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ auto_merge: false }))
      .mockReturnValueOnce(firstWrite)
      .mockReturnValueOnce(secondWrite);

    render(<SettingsKanbanTab call={call} />);
    const checkbox = (await screen.findByRole("checkbox", {
      name: "自动合并",
    })) as HTMLInputElement;

    fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(true);
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([{ auto_merge: true }]);
    });

    // 第一次写还没回来就再点一次：第二次必须先排队，不能抢跑。
    fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(false);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(writeCalls(call)).toEqual([{ auto_merge: true }]);

    resolveFirstWrite(makeSettings({ auto_merge: true }));
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([{ auto_merge: true }, { auto_merge: false }]);
    });
    // 旧回执说 auto_merge=true，但用户已经点了 false 且第二次写还在路上：
    // 复选框不能被旧回执反弹回 true。
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(checkbox.checked).toBe(false);

    resolveSecondWrite(makeSettings({ auto_merge: false }));
    await waitFor(() => {
      expect(checkbox.checked).toBe(false);
    });
    expect(call).toHaveBeenCalledTimes(3);
  });

  it("keeps the newer default concurrency text when an earlier receipt arrives first", async () => {
    let resolveFirstWrite: (value: KanbanConcurrencySettings) => void = () => {};
    let resolveSecondWrite: (value: KanbanConcurrencySettings) => void = () => {};
    const firstWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveFirstWrite = resolve;
    });
    const secondWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveSecondWrite = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 3 }))
      .mockReturnValueOnce(firstWrite)
      .mockReturnValueOnce(secondWrite);

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.blur(defaultInput);
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);
    });

    fireEvent.change(defaultInput, { target: { value: "2" } });
    fireEvent.blur(defaultInput);
    expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);

    // 第一次写的回执（1）不能覆盖用户刚输入的 2，第二次写随后补上。
    resolveFirstWrite(makeSettings({ default_max_tasks: 1 }));
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([
        { default_max_tasks: 1 },
        { default_max_tasks: 2 },
      ]);
    });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(defaultInput.value).toBe("2");

    resolveSecondWrite(makeSettings({ default_max_tasks: 2 }));
    await waitFor(() => {
      expect(defaultInput.value).toBe("2");
    });
    expect(call).toHaveBeenCalledTimes(3);
  });

  it("queues a revert to the saved default concurrency while a write is in flight", async () => {
    let resolveFirstWrite: (value: KanbanConcurrencySettings) => void = () => {};
    let resolveSecondWrite: (value: KanbanConcurrencySettings) => void = () => {};
    const firstWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveFirstWrite = resolve;
    });
    const secondWrite = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveSecondWrite = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce(makeSettings({ default_max_tasks: 3 }))
      .mockReturnValueOnce(firstWrite)
      .mockReturnValueOnce(secondWrite);

    render(<SettingsKanbanTab call={call} />);
    const defaultInput = (await screen.findByLabelText("默认并发数")) as HTMLInputElement;

    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.blur(defaultInput);
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);
    });

    // 第一次写还在路上（服务端确认值仍是 3）时用户改回 3：必须排队补一次写，
    // 否则第一次写落地后服务端会停在 1，而输入框还显示 3。
    fireEvent.change(defaultInput, { target: { value: "3" } });
    fireEvent.blur(defaultInput);
    expect(writeCalls(call)).toEqual([{ default_max_tasks: 1 }]);

    resolveFirstWrite(makeSettings({ default_max_tasks: 1 }));
    await waitFor(() => {
      expect(writeCalls(call)).toEqual([
        { default_max_tasks: 1 },
        { default_max_tasks: 3 },
      ]);
    });

    resolveSecondWrite(makeSettings({ default_max_tasks: 3 }));
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(defaultInput.value).toBe("3");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(call).toHaveBeenCalledTimes(3);
  });

  it("renders AutoMerge label in English locale", async () => {
    const call = vi.fn().mockResolvedValueOnce(makeSettings({ auto_merge: true, windows: [] }));

    render(
      <I18nProvider language="en">
        <SettingsKanbanTab call={call} />
      </I18nProvider>,
    );
    const checkbox = (await screen.findByRole("checkbox", {
      name: "AutoMerge",
    })) as HTMLInputElement;
    expect(checkbox.checked).toBe(true);
  });

  it("renders the panel in English under an English provider", async () => {
    const call = vi.fn().mockResolvedValue(
      makeSettings({ effective_limit: 5, running_sessions: 1 }),
    );

    render(
      <I18nProvider language="en">
        <SettingsKanbanTab call={call} />
      </I18nProvider>,
    );

    expect(await screen.findByText("Current load")).toBeTruthy();
    expect(screen.getByText("Effective limit")).toBeTruthy();
    expect(screen.getByLabelText("Default concurrency")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add window" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Move window 1 down" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Window 1 Mon" })).toBeTruthy();
    // 中文一个不剩。
    expect(screen.queryByText("当前负载")).toBeNull();
    expect(screen.queryByText("保存")).toBeNull();
  });
});

describe("SettingsKanbanTab remote server switching", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };

  function fakeClient(
    call: (method: string, params: unknown) => Promise<unknown>,
  ): RpcClient {
    return { request: call } as unknown as RpcClient;
  }

  function callsTo(fn: { mock: { calls: unknown[][] } }, method: string): unknown[][] {
    return fn.mock.calls.filter(([m]) => m === method);
  }

  it("renders no target selector when remote support is disabled or there are no servers", async () => {
    const call = vi.fn(async () => makeSettings());

    const { rerender } = render(<SettingsKanbanTab call={call} />);
    await screen.findByLabelText("默认并发数");
    expect(document.querySelector("[data-kanban-settings-target]")).toBeNull();

    rerender(<SettingsKanbanTab call={call} remoteEnabled remoteServers={[]} />);
    expect(document.querySelector("[data-kanban-settings-target]")).toBeNull();

    rerender(<SettingsKanbanTab call={call} remoteServers={[GPU]} />);
    expect(document.querySelector("[data-kanban-settings-target]")).toBeNull();
  });

  it("switches to a connected remote server and routes reads and writes to it", async () => {
    const localCall = vi.fn(async () =>
      makeSettings({ effective_limit: 9, default_max_tasks: 3 }),
    );
    const remoteCall = vi.fn(async (method: string) =>
      method === "kanban/settingsRead"
        ? makeSettings({ effective_limit: 4, default_max_tasks: 7, auto_merge: false })
        : makeSettings({ effective_limit: 3, default_max_tasks: 7, auto_merge: true }),
    );
    const remoteClient = fakeClient(remoteCall);
    render(
      <SettingsKanbanTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        getClientForSlot={(slot) => (slot === "gpu-1" ? remoteClient : null)}
        onConnectServer={vi.fn(async () => null)}
      />,
    );
    await screen.findByLabelText("默认并发数");

    const targetGroup = document.querySelector(
      "[data-kanban-settings-target]",
    ) as HTMLElement;
    expect(targetGroup).toBeTruthy();
    expect(
      within(targetGroup).getByRole("button", { name: t("settings.models.target.local") }),
    ).toBeTruthy();
    expect(within(targetGroup).getByRole("button", { name: "构建机" })).toBeTruthy();

    fireEvent.click(within(targetGroup).getByRole("button", { name: "构建机" }));
    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );
    expect(document.querySelector("[data-kanban-target-banner]")).toBeTruthy();
    expect((await screen.findByLabelText("默认并发数") as HTMLInputElement).value).toBe("7");
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("4");
    // 本机只在初始加载时读过一次。
    expect(callsTo(localCall, "kanban/settingsRead")).toHaveLength(1);

    const checkbox = screen.getByRole("checkbox", { name: "自动合并" }) as HTMLInputElement;
    fireEvent.click(checkbox);
    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsWrite", { auto_merge: true }),
    );
    expect(callsTo(localCall, "kanban/settingsWrite")).toHaveLength(0);
  });

  it("shows the disconnected placeholder and loads settings after connecting", async () => {
    const localCall = vi.fn(async () => makeSettings({ effective_limit: 9 }));
    const remoteCall = vi.fn(async (method: string) =>
      method === "kanban/settingsRead"
        ? makeSettings({ effective_limit: 4, default_max_tasks: 7, auto_merge: true })
        : makeSettings({ effective_limit: 4, default_max_tasks: 7, auto_merge: false }),
    );
    const onConnectServer = vi.fn(async (slot: string) =>
      slot === "gpu-1" ? fakeClient(remoteCall) : null,
    );
    render(
      <SettingsKanbanTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        getClientForSlot={() => null}
        onConnectServer={onConnectServer}
      />,
    );
    await screen.findByLabelText("默认并发数");

    fireEvent.click(screen.getByRole("button", { name: "构建机" }));
    const placeholder = document.querySelector(
      "[data-kanban-remote-disconnected]",
    ) as HTMLElement;
    expect(placeholder).toBeTruthy();
    expect(screen.queryByLabelText("默认并发数")).toBeNull();
    expect(remoteCall).not.toHaveBeenCalled();

    fireEvent.click(
      within(placeholder).getByRole("button", {
        name: t("settings.kanban.remoteConnectAction"),
      }),
    );
    await waitFor(() => expect(onConnectServer).toHaveBeenCalledWith("gpu-1"));
    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );
    expect((await screen.findByLabelText("默认并发数") as HTMLInputElement).value).toBe("7");
    expect(document.querySelector("[data-kanban-target-banner]")).toBeTruthy();
  });

  it("preselects initialTargetSlot on mount", async () => {
    const localCall = vi.fn(async () => makeSettings({ effective_limit: 9 }));
    const remoteCall = vi.fn(async () =>
      makeSettings({ effective_limit: 4, default_max_tasks: 7 }),
    );
    const remoteClient = fakeClient(remoteCall);
    render(
      <SettingsKanbanTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => (slot === "gpu-1" ? remoteClient : null)}
      />,
    );

    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );
    expect(
      (await screen.findByRole("button", { name: "构建机" })).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(document.querySelector("[data-kanban-target-banner]")).toBeTruthy();
    expect(callsTo(localCall, "kanban/settingsRead")).toHaveLength(0);
  });

  it("ignores an in-flight remote read after switching back to local", async () => {
    let resolveRemote: (value: KanbanConcurrencySettings) => void = () => {};
    const remoteRead = new Promise<KanbanConcurrencySettings>((resolve) => {
      resolveRemote = resolve;
    });
    const localCall = vi.fn(async () =>
      makeSettings({ default_max_tasks: 2, auto_merge: false, effective_limit: 9 }),
    );
    const remoteCall = vi.fn(async () => remoteRead);
    const remoteClient = fakeClient(remoteCall);
    render(
      <SettingsKanbanTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => (slot === "gpu-1" ? remoteClient : null)}
      />,
    );
    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );

    fireEvent.click(screen.getByRole("button", { name: t("settings.models.target.local") }));
    await waitFor(() =>
      expect(localCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );
    expect((await screen.findByLabelText("默认并发数") as HTMLInputElement).value).toBe("2");

    resolveRemote(makeSettings({ default_max_tasks: 8, auto_merge: true, effective_limit: 4 }));
    await act(async () => {
      await Promise.resolve();
    });
    expect((screen.getByLabelText("默认并发数") as HTMLInputElement).value).toBe("2");
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("9");
    expect(
      (screen.getByRole("checkbox", { name: "自动合并" }) as HTMLInputElement).checked,
    ).toBe(false);
    expect(document.querySelector("[data-kanban-target-banner]")).toBeNull();
  });
});
