/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SettingsKanbanTab } from "./SettingsKanbanTab";
import { I18nProvider, setActiveLocale } from "../lib/i18n";

afterEach(() => {
  cleanup();
  // Provider 渲染期会写模块级 locale，不清会让后续中文断言翻成英文。
  setActiveLocale("zh-CN");
});

describe("SettingsKanbanTab", () => {
  it("loads settings, displays live load, and saves zero default limit", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce({
        default_max_tasks: 3,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        effective_limit: 5,
        running_sessions: 2,
      })
      .mockResolvedValueOnce({
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        effective_limit: 5,
        running_sessions: 2,
      });

    render(<SettingsKanbanTab call={call} />);

    expect(await screen.findByText("当前生效上限")).toBeTruthy();
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("5");
    expect(screen.getByTestId("kanban-running-sessions").textContent).toBe("2");

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        auto_merge: false,
      });
    });
  });

  it("keeps the default 00:00-09:00 window visible and unchanged through a save", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 2,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
      effective_limit: 5,
      running_sessions: 0,
    });

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    expect(startInput.value).toBe("00:00");

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
        default_max_tasks: 1,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        auto_merge: false,
      });
    });
  });

  it("blocks invalid time ranges client-side and preserves user input", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
      effective_limit: 3,
      running_sessions: 0,
    });

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "12:00" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(call).toHaveBeenCalledTimes(1);
    expect(startInput.value).toBe("12:00");
  });

  it("supports adding, reordering, and deleting windows", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [
        { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 10 },
      ],
      effective_limit: 3,
      running_sessions: 0,
    });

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
      .mockResolvedValueOnce({
        default_max_tasks: 3,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        effective_limit: 3,
        running_sessions: 0,
      })
      .mockRejectedValueOnce(new Error("权限不足"));

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "01:00" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("保存失败：权限不足");
    expect(alert.textContent).not.toContain("Error: ");
    expect(startInput.value).toBe("01:00");
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("disables the last selected weekday and the time inputs when all-day is on", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [{ days: "Mon", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }],
      effective_limit: 3,
      running_sessions: 0,
    });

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

    expect(screen.queryByLabelText("默认并发数")).toBeNull();
    expect(screen.queryByRole("button", { name: "保存" })).toBeNull();
    expect(screen.queryByText("当前生效上限")).toBeNull();
    expect(screen.getByRole("button", { name: "重新读取" })).toBeTruthy();
  });

  it("reseeds the form from the server values when retrying after a failed load", async () => {
    const call = vi
      .fn()
      .mockRejectedValueOnce(new Error("daemon 未就绪"))
      .mockResolvedValueOnce({
        default_max_tasks: 7,
        windows: [
          { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 9 },
        ],
        effective_limit: 4,
        running_sessions: 1,
      });

    render(<SettingsKanbanTab call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: "重新读取" }));

    expect(
      (await screen.findByLabelText("默认并发数") as HTMLInputElement).value,
    ).toBe("7");
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("4");
    const save = screen.getByRole("button", { name: "保存" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("toggles auto_merge and saves it via kanban/settingsWrite", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce({
        default_max_tasks: 3,
        windows: [],
        auto_merge: false,
        effective_limit: 3,
        running_sessions: 0,
      })
      .mockResolvedValueOnce({
        default_max_tasks: 3,
        windows: [],
        auto_merge: true,
        effective_limit: 3,
        running_sessions: 0,
      });

    render(<SettingsKanbanTab call={call} />);
    const checkbox = (await screen.findByRole("checkbox", {
      name: "自动合并",
    })) as HTMLInputElement;
    expect(checkbox.checked).toBe(false);

    fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
        default_max_tasks: 3,
        windows: [],
        auto_merge: true,
      });
    });
  });

  it("renders AutoMerge label in English locale", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
      effective_limit: 3,
      running_sessions: 0,
    });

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
    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 3,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
      effective_limit: 5,
      running_sessions: 1,
    });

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
