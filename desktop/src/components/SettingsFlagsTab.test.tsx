/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SettingsFlagsTab } from "./SettingsFlagsTab";
import { I18nProvider } from "../lib/i18n";

const rows = [
  { name: "a_flag", summary: "实验 A", enabled: false, expires_on: "2026-12-31", source: "default" },
  { name: "b_flag", summary: "实验 B", enabled: true, expires_on: "2026-11-30", source: "file" },
];

const leadRows = [
  { name: "lead_agent", summary: "组长", enabled: true, expires_on: "2026-12-31", source: "default" },
  { name: "remote_ssh", summary: "远程", enabled: false, expires_on: "2026-12-31", source: "default" },
];

afterEach(cleanup);

describe("SettingsFlagsTab", () => {
  it("lists the flags it read from the host", async () => {
    const call = vi.fn().mockResolvedValue({ flags: rows });
    render(<SettingsFlagsTab call={call} />);
    expect(await screen.findByText("a_flag")).toBeTruthy();
    expect(screen.getByText("实验 B")).toBeTruthy();
  });

  it("shows where each value came from", async () => {
    const call = vi.fn().mockResolvedValue({ flags: rows });
    render(<SettingsFlagsTab call={call} />);
    await screen.findByText("a_flag");
    expect(screen.getByText(/来源 default/)).toBeTruthy();
    expect(screen.getByText(/来源 file/)).toBeTruthy();
  });

  it("writes a toggle and refreshes the row", async () => {
    let enabled = false;
    const call = vi.fn(async (method: string) => {
      if (method === "flags/list") return { flags: [{ ...rows[0], enabled }, rows[1]] };
      if (method === "ui/settings/read") return {};
      return { name: "a_flag", enabled };
    });
    render(<SettingsFlagsTab call={call} />);
    const toggle = await screen.findByRole("checkbox", { name: /a_flag/i });
    enabled = true;
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("flags/set", { name: "a_flag", enabled: true }),
    );
    await waitFor(() =>
      expect((screen.getByRole("checkbox", { name: /a_flag/i }) as HTMLInputElement).checked).toBe(
        true,
      ),
    );
  });

  it("says so when there is nothing registered yet", async () => {
    const call = vi.fn().mockResolvedValue({ flags: [] });
    render(<SettingsFlagsTab call={call} />);
    expect(await screen.findByText(/还没有注册任何开关/)).toBeTruthy();
  });

  it("surfaces a failed read instead of showing an empty list", async () => {
    const call = vi.fn().mockRejectedValue(new Error("not connected"));
    render(<SettingsFlagsTab call={call} />);
    expect(await screen.findByText(/not connected/)).toBeTruthy();
  });
});

describe("SettingsFlagsTab lead_max_auto_exchanges", () => {
  function makeCall(
    settings: unknown,
    write: () => Promise<unknown> = async () => ({ ok: true }),
    read: () => Promise<unknown> = async () => settings,
  ) {
    return vi.fn(async (method: string) => {
      if (method === "flags/list") return { flags: leadRows };
      if (method === "ui/settings/read") return read();
      if (method === "ui/settings/write") return write();
      return {};
    });
  }

  it("loads the limit from ui/settings/read and shows it in the lead row", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 });
    render(<SettingsFlagsTab call={call} />);
    const input = (await screen.findByRole("spinbutton", {
      name: "双向自动交互上限",
    })) as HTMLInputElement;
    expect(input.value).toBe("10");
    expect(input.min).toBe("1");
    expect(input.max).toBe("50");
    expect(screen.getByText("双向自动交互上限（次）")).toBeTruthy();
  });

  it("defaults to 6 when ui/settings/read fails", async () => {
    const call = makeCall(null, undefined, async () => {
      throw new Error("boom");
    });
    render(<SettingsFlagsTab call={call} />);
    const input = (await screen.findByRole("spinbutton", {
      name: "双向自动交互上限",
    })) as HTMLInputElement;
    expect(input.value).toBe("6");
  });

  it("writes the new limit on blur", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 });
    render(<SettingsFlagsTab call={call} />);
    const input = await screen.findByRole("spinbutton", { name: "双向自动交互上限" });
    fireEvent.change(input, { target: { value: "12" } });
    fireEvent.blur(input);
    await vi.waitFor(() =>
      expect(call).toHaveBeenCalledWith("ui/settings/write", { lead_max_auto_exchanges: 12 }),
    );
    // 辅助说明本身含「1–50」，所以不能按文本判断是否报错：看 alert 角色。
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("writes the new limit on Enter", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 });
    render(<SettingsFlagsTab call={call} />);
    const input = await screen.findByRole("spinbutton", { name: "双向自动交互上限" });
    fireEvent.change(input, { target: { value: "20" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await vi.waitFor(() =>
      expect(call).toHaveBeenCalledWith("ui/settings/write", { lead_max_auto_exchanges: 20 }),
    );
  });

  it("shows a range error and sends no write for each invalid value", async () => {
    for (const value of ["0", "99", "1.5", ""]) {
      const call = makeCall({ lead_max_auto_exchanges: 10 });
      const view = render(<SettingsFlagsTab call={call} />);
      const input = await screen.findByRole("spinbutton", { name: "双向自动交互上限" });
      fireEvent.change(input, { target: { value } });
      fireEvent.blur(input);
      const alert = await screen.findByRole("alert");
      expect(alert.textContent, `${JSON.stringify(value)}: range error`).toMatch(/1–50/);
      expect(call, `${JSON.stringify(value)}: no write sent`).not.toHaveBeenCalledWith(
        "ui/settings/write",
        expect.anything(),
      );
      view.unmount();
    }
  });

  it("does not render the limit input for other flag rows", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 });
    render(<SettingsFlagsTab call={call} />);
    await screen.findByRole("spinbutton", { name: "双向自动交互上限" });
    expect(screen.getAllByRole("spinbutton")).toHaveLength(1);
    expect(screen.getByText("remote_ssh")).toBeTruthy();
  });

  it("restores the previous value and shows an error when the write rejects", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 }, async () => {
      throw new Error("写入失败");
    });
    render(<SettingsFlagsTab call={call} />);
    const input = (await screen.findByRole("spinbutton", {
      name: "双向自动交互上限",
    })) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "12" } });
    fireEvent.blur(input);
    expect(await screen.findByText(/写入失败/)).toBeTruthy();
    expect(input.value).toBe("10");
  });

  it("treats a non-ok write response as failure", async () => {
    const call = makeCall({ lead_max_auto_exchanges: 10 }, async () => ({ ok: false }));
    render(<SettingsFlagsTab call={call} />);
    const input = (await screen.findByRole("spinbutton", {
      name: "双向自动交互上限",
    })) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "12" } });
    fireEvent.blur(input);
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(input.value).toBe("10");
  });
});

describe("SettingsFlagsTab (en)", () => {
  it("renders the intro and switch labels in English", async () => {
    const call = vi.fn().mockResolvedValue({ flags: rows });
    render(
      <I18nProvider language="en">
        <SettingsFlagsTab call={call} />
      </I18nProvider>,
    );
    expect(
      await screen.findByText(
        "These are experimental features togglable only in this development build; this page does not exist in stable.",
      ),
    ).toBeTruthy();
    expect(
      screen.getByRole("checkbox", { name: "a_flag switch" }),
    ).toBeTruthy();
  });
});

/**
 * 持久模式开关的说明行（spec §3.5.1）。
 *
 * 开关本身只决定 `/persistent` 能不能用，真正的开启/关闭在对话输入框里按会话
 * 做。说明行必须把这条关系说清楚，否则用户拨完开关发现会话没变，会以为开关
 * 没生效。
 */
describe("SettingsFlagsTab persistent_mode hint", () => {
  const persistentRows = [
    { name: "persistent_mode", summary: "长跑持久模式", enabled: false, expires_on: "2026-12-31", source: "default" },
    { name: "other_flag", summary: "别的实验", enabled: false, expires_on: "2026-12-31", source: "default" },
  ];

  it("renders the /persistent usage hint under the persistent_mode row only", async () => {
    const call = vi.fn().mockResolvedValue({ flags: persistentRows });
    // 显式指定语言：模块级 locale 会被上一个 en 用例写走，靠渲染期同步
    // 不稳（同一文件内的用例顺序不保证）。
    render(
      <I18nProvider language="zh-CN">
        <SettingsFlagsTab call={call} />
      </I18nProvider>,
    );
    await screen.findByText("persistent_mode");
    const hints = document.querySelectorAll("[data-persistent-flag-hint]");
    expect(hints).toHaveLength(1);
    // 提示必须点明「用 /persistent 开启」且「只对当前会话生效」。
    expect(hints[0].textContent).toContain("/persistent");
    expect(hints[0].textContent).toContain("当前会话");
    // 别的行不该长出这条说明。
    expect(screen.getByText("other_flag")).toBeTruthy();
  });

  it("localizes the hint in English", async () => {
    const call = vi.fn().mockResolvedValue({ flags: persistentRows });
    render(
      <I18nProvider language="en">
        <SettingsFlagsTab call={call} />
      </I18nProvider>,
    );
    await screen.findByText("persistent_mode");
    const hint = document.querySelector("[data-persistent-flag-hint]");
    expect(hint?.textContent).toContain("/persistent");
    expect(hint?.textContent).toContain("that session only");
  });
});
