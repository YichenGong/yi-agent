/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  GROUP_HINTS,
  GROUP_LABELS,
  GROUP_ORDER,
  SettingsRuntimeTab,
  fieldDescription,
  fieldLabel,
  getGroupLabels,
  labelFor,
} from "./SettingsRuntimeTab";
import { I18nProvider } from "../lib/i18n";

afterEach(cleanup);

const field = (over: Partial<Record<string, unknown>> = {}) => ({
  key: "agent.max_turns",
  group: "agent",
  label: "最大轮次",
  type: "number",
  value: null,
  default: "200",
  description: "一次对话里 agent 最多执行的轮数",
  options: [],
  min: 1,
  max: null,
  ...over,
});

function callWith(fields: unknown[]) {
  return vi.fn(async (method: string) => {
    if (method === "settings/read") return { fields, path: "/x/settings.json" };
    return { ok: true };
  });
}

describe("SettingsRuntimeTab", () => {
  it("shows the default and offers no restore button when the value is unset", async () => {
    render(<SettingsRuntimeTab call={callWith([field()])} initialGroup="agent" />);
    // 未设置：只显示「默认 200」，不出现「已设为」。
    expect(await screen.findByText("默认 200")).toBeTruthy();
    expect(screen.queryByText(/已设为/)).toBeNull();
    // 「恢复默认」在无需恢复时**不渲染**——12 颗禁用按钮正是原来最难看的噪声。
    expect(screen.queryByRole("button", { name: /恢复默认/ })).toBeNull();
  });

  it("marks a customised value and offers restore when a value exists", async () => {
    render(<SettingsRuntimeTab call={callWith([field({ value: 500 })])} initialGroup="agent" />);
    expect(await screen.findByText("已设为 500")).toBeTruthy();
    expect(screen.queryByText("默认 200")).toBeNull();
    const restore = screen.getByRole("button", { name: /恢复默认/ }) as HTMLButtonElement;
    // 本仓库没有 @testing-library/jest-dom，故用原生 DOM property。
    expect(restore.disabled).toBe(false);
  });

  it("sends null to restore the default", async () => {
    const call = callWith([field({ value: 500 })]);
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    fireEvent.click(await screen.findByRole("button", { name: /恢复默认/ }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "agent.max_turns": null },
      });
    });
  });

  it("reports the server's rejection inline instead of a whole-page error", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") return { fields: [field({ value: 500 })] };
      throw new Error("invalid setting agent.max_turns: must be at least 1");
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = await screen.findByLabelText("最大轮次");
    fireEvent.change(input, { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));
    expect(await screen.findByText(/must be at least 1/)).toBeTruthy();
  });
});

  it("renders an RpcError object as its message, not [object Object]", async () => {
    // RPC 失败时 reject 的是 `{code, message, data?}` 对象（lib/rpc.ts 的
    // `pending.reject(msg.error)`）。`String(obj)` 得 "[object Object]"。
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") return { fields: [field({ value: 500 })] };
      throw { code: -32602, message: "invalid setting agent.max_turns: must be at least 1" };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = await screen.findByLabelText("最大轮次");
    fireEvent.change(input, { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));
    expect(await screen.findByText(/must be at least 1/)).toBeTruthy();
    expect(screen.queryByText(/\[object Object\]/)).toBeNull();
  });

  it("disables save until something changes, and undo restores the baseline", async () => {
    render(<SettingsRuntimeTab call={callWith([field({ value: 500 })])} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    const saveBtn = screen.getByRole("button", { name: /保存/ }) as HTMLButtonElement;
    const undoBtn = screen.getByRole("button", { name: /撤销改动/ }) as HTMLButtonElement;
    // 刚加载时没有改动，两颗按钮都点不动。
    expect(saveBtn.disabled).toBe(true);
    expect(undoBtn.disabled).toBe(true);

    fireEvent.change(input, { target: { value: "800" } });
    expect(saveBtn.disabled).toBe(false);
    expect(undoBtn.disabled).toBe(false);

    fireEvent.click(undoBtn);
    expect(input.value).toBe("500");
    expect(saveBtn.disabled).toBe(true);
    expect(undoBtn.disabled).toBe(true);
  });

  it("shows the settings.json path from the server", async () => {
    render(<SettingsRuntimeTab call={callWith([field()])} />);
    expect(await screen.findByText(/\/x\/settings\.json/)).toBeTruthy();
  });

  it("renders the tui group under a Chinese heading", async () => {
    const tuiField = field({
      key: "tui.notification_method",
      group: "tui",
      label: "通知协议",
      type: "select",
      options: ["auto", "osc9", "bel"],
      default: "auto",
      description: "auto 按终端自动选择；osc9 带正文，bel 只响铃",
      min: null,
    });
    render(<SettingsRuntimeTab call={callWith([tuiField])} />);
    expect(await screen.findByText("终端通知")).toBeTruthy();
    // 绝不能漏出英文组名——那是 `GROUP_LABELS[group] ?? group` 的老问题。
    expect(screen.queryByText("tui")).toBeNull();
  });

  it("shows enum options in Chinese but submits the raw value", async () => {
    const sandbox = field({
      key: "startup.sandbox",
      group: "startup",
      label: "默认沙箱档位",
      type: "select",
      options: ["read-only", "workspace-write", "danger-full-access"],
      default: "workspace-write",
      description: "启动时的文件写入沙箱；空表示用默认档位",
      min: null,
    });
    const call = callWith([sandbox]);
    render(<SettingsRuntimeTab call={call} initialGroup="startup" />);

    // 默认值本身也要中文化，否则下拉里是中文、旁边写着英文。
    expect(await screen.findByText("默认 工作区可写")).toBeTruthy();

    const select = (await screen.findByLabelText("默认沙箱档位")) as HTMLSelectElement;
    const labels = Array.from(select.options).map((o) => o.textContent);
    expect(labels).toContain("只读");
    expect(labels).toContain("完全访问");
    // 未设置项显示默认值的中文。
    expect(labels[0]).toBe("未设置（默认 工作区可写）");

    // 选中文项，提交的仍是原始字符串。
    fireEvent.change(select, { target: { value: "danger-full-access" } });
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "startup.sandbox": "danger-full-access" },
      });
    });
  });

  it("uses a multi-line textarea for the free-text system prompt", async () => {
    const prompt = field({
      key: "agent.system_prompt",
      label: "系统提示词",
      type: "text",
      default: "",
      description: "覆盖默认系统提示词；留空表示用默认",
      min: null,
    });
    render(<SettingsRuntimeTab call={callWith([prompt])} initialGroup="agent" />);
    const box = (await screen.findByLabelText("系统提示词")) as HTMLElement;
    expect(box.tagName).toBe("TEXTAREA");
    // 空默认值显示成破折号，不是空白。
    expect(screen.getByText("默认 —")).toBeTruthy();
  });

  describe("two-level navigation", () => {
    it("renders a clean Level-1 group directory by default without field inputs", async () => {
      const call = callWith([
        field({ key: "agent.max_turns", group: "agent", value: 500 }),
        field({ key: "compact.ratio", group: "compact", label: "压缩比例", value: null, default: "0.8" }),
      ]);
      render(<SettingsRuntimeTab call={call} />);
      expect(await screen.findByRole("button", { name: /Agent/ })).toBeTruthy();
      expect(screen.getByRole("button", { name: /上下文压缩/ })).toBeTruthy();
      expect(screen.getByText("已自定义 1 项")).toBeTruthy();
      // Level-1 should not render detail field inputs
      expect(screen.queryByLabelText("最大轮次")).toBeNull();
    });

    it("opens Level-2 detail on group click, returns to Level-1, and preserves unsaved drafts", async () => {
      const call = callWith([
        field({ key: "agent.max_turns", group: "agent", value: 500 }),
        field({ key: "compact.ratio", group: "compact", label: "压缩比例", value: null, default: "0.8" }),
      ]);
      render(<SettingsRuntimeTab call={call} />);
      fireEvent.click(await screen.findByRole("button", { name: /Agent/ }));
      const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
      fireEvent.change(input, { target: { value: "600" } });
      // Navigate back to Level-1
      fireEvent.click(screen.getByRole("button", { name: /运行参数/ }));
      expect(screen.queryByLabelText("最大轮次")).toBeNull();
      // Unsaved draft indicator visible on Level-1 and Save stays enabled
      expect(screen.getByText("未保存")).toBeTruthy();
      // /^保存$/：一级目录那一行的可访问名里带「未保存」，宽松匹配会命中两个按钮。
      const saveBtn = screen.getByRole("button", { name: /^保存$/ }) as HTMLButtonElement;
      expect(saveBtn.disabled).toBe(false);
      // Re-enter Agent group: edited value is preserved
      fireEvent.click(screen.getByRole("button", { name: /Agent/ }));
      expect((screen.getByLabelText("最大轮次") as HTMLInputElement).value).toBe("600");
    });

    it("honours initialGroup for deep links and tags every field row with its setting key", async () => {
      const call = callWith([field({ key: "agent.max_turns", group: "agent", value: 500 })]);
      render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
      expect(await screen.findByLabelText("最大轮次")).toBeTruthy();
      // 搜索高亮由宿主按这些锚点定位，缺一个就有一项搜不到。
      expect(document.querySelector('[data-setting-key="agent.max_turns"]')).toBeTruthy();
      // 字段行只属于二级卡片：回到目录后锚点跟着消失，不会指到看不见的行上。
      fireEvent.click(screen.getByRole("button", { name: /运行参数/ }));
      expect(document.querySelector('[data-setting-key="agent.max_turns"]')).toBeNull();
    });

    it("leaves navigation to the host when activeGroup is controlled", async () => {
      const call = callWith([field({ key: "agent.max_turns", group: "agent", value: 500 })]);
      const onActiveGroupChange = vi.fn();
      render(
        <SettingsRuntimeTab
          call={call}
          activeGroup={null}
          onActiveGroupChange={onActiveGroupChange}
        />,
      );
      fireEvent.click(await screen.findByRole("button", { name: /Agent/ }));
      // 受控：宿主没改 activeGroup，界面就停在目录，但回调已把「进入哪一组」报出去。
      expect(onActiveGroupChange).toHaveBeenCalledWith("agent");
      expect(screen.queryByLabelText("最大轮次")).toBeNull();
    });
  });

describe("runtime settings labels", () => {
  it("names every backend group in Chinese", () => {
    // 与 yi-agent-runtime/src/settings.rs 的 FIELDS 分组一一对应。漏一个就会在页面上
    // 露出英文组名（tui 曾经就是这样）。
    //
    // 不写精确 toEqual：这张表会随功能增长，每加一组就要改一次期望数组，
    // 而本测试真正要守的是「没有组漏出英文名」。下面两条循环断言已覆盖它，
    // toContain 再钉住顺序表里确实登记了新组。
    for (const group of GROUP_ORDER) {
      expect(GROUP_LABELS[group]).toBeTruthy();
      expect(GROUP_HINTS[group]).toBeTruthy();
    }
    expect(GROUP_ORDER).toContain("power");
  });

  it("translates enum values but keeps unknown ones verbatim", () => {
    expect(labelFor("startup.sandbox", "workspace-write")).toBe("工作区可写");
    expect(labelFor("tui.notification_method", "bel")).toBe("响铃");
    expect(labelFor("tui.terminal_title", "false")).toBe("关");
    expect(labelFor("tui.terminal_title", "true")).toBe("开");
    // 二值枚举的分段器只用短标签，太长会把三段挤到换行。
    expect(labelFor("tui.notification_condition", "unfocused")).toBe("仅失焦");
    expect(labelFor("tui.notification_condition", "always")).toBe("总是");
    // 后端将来加选项时，前端不该留空或抛错。
    expect(labelFor("startup.sandbox", "some-future-mode")).toBe("some-future-mode");
    // 没有映射表的字段（数字）原样返回。
    expect(labelFor("agent.max_turns", "200")).toBe("200");
    // `default_display` 可能是空串（agent.system_prompt），显示成破折号。
    expect(labelFor("agent.system_prompt", "")).toBe("—");
  });

  it("translates the power switch like the other on/off selects", () => {
    // 漏加映射不会报错，只会让下拉框显示英文 true/false，与相邻的
    // 「终端通知」组风格不一致。
    expect(labelFor("power.prevent_idle_sleep", "true")).toBe("开");
    expect(labelFor("power.prevent_idle_sleep", "false")).toBe("关");
  });
});

/**
 * 按平台收窄：手机端不显示「终端通知」组。
 *
 * 这一组的键（`tui.notifications` / `tui.notification_method` /
 * `tui.terminal_title` / `tui.notification_condition`）整的是**桌面主机的命令行
 * 界面**：配对手机改它，改的是另一台机器上 TUI 的行为，而手机自己永远看不到
 * 那些提示。这正是「页面只显示它需要的参数」。
 */
describe("SettingsRuntimeTab platform scoping", () => {
  const tuiFields = [
    field({ key: "agent.max_turns" }),
    field({
      key: "tui.notifications",
      group: "tui",
      label: "通知方式",
      type: "select",
      options: ["true", "false"],
    }),
  ];

  it("hides the desktop-only tui group on the phone", async () => {
    render(<SettingsRuntimeTab call={callWith(tuiFields)} isMobile />);
    expect(await screen.findByRole("button", { name: /Agent/ })).toBeTruthy();
    // 目录里根本不该有 tui 那一行——手机端看不到 TUI 的任何提示。
    expect(document.querySelector('[data-runtime-group="tui"]')).toBeNull();
    expect(screen.queryByRole("button", { name: /终端通知/ })).toBeNull();
    expect(screen.queryByText("通知方式")).toBeNull();
  });

  it("keeps the tui group on the desktop", async () => {
    render(<SettingsRuntimeTab call={callWith(tuiFields)} />);
    // 桌面端目录里有这一组，点进去才渲染它的字段卡片。
    fireEvent.click(await screen.findByRole("button", { name: /终端通知/ }));
    expect(
      await screen.findByRole("heading", { name: "终端通知" }),
    ).toBeTruthy();
  });

  it("still round-trips every field in the draft, including hidden ones", async () => {
    // 隐藏只是不渲染：`buildPatch` 与草稿仍按**全量**字段建，否则手机端保存
    // 一次就会把桌面端的 tui 值当成「未改动」而从 patch 里漏掉——那不会写坏
    // 数据（patch 只含有改动项），但会让下方「改了 N 项」的计数与撤销失真。
    const call = callWith(tuiFields);
    render(<SettingsRuntimeTab call={call} isMobile initialGroup="agent" />);
    // 输入框的值来自草稿（未设置时为空串），故按 `<label for>` 定位。
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "100" } });
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "agent.max_turns": "100" },
      }),
    );
  });
});

describe("SettingsRuntimeTab concurrency", () => {
  const deferred = <T,>() => {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  };

  it("keeps edits made while a save is pending", async () => {
    // The user submits 201, then types 202 before the host answers. The save
    // landing must not clear the 202 they are looking at.
    const pendingSave = deferred<unknown>();
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      return pendingSave.promise;
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "201" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));
    fireEvent.change(input, { target: { value: "202" } });

    // The host now reports it stored 201.
    call.mockImplementation(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value: 201 })], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] };
    });
    pendingSave.resolve({ ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] });

    // Wait for the save to settle first: asserting straight after resolving would
    // pass while the value is still 202 from the user's keystroke, then fail to
    // notice the draft being discarded a moment later. A mutation that ignores
    // edit generations must turn this red, so the read has to run first.
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /^保存$/ })).toBeTruthy();
      expect((screen.getByRole("button", { name: /^保存$/ }) as HTMLButtonElement).disabled).toBe(
        false,
      );
    });
    await waitFor(() => {
      expect((screen.getByLabelText("最大轮次") as HTMLInputElement).value).toBe("202");
    });
  });

  it("refreshes in place without unmounting the form or stealing focus", async () => {
    // 后台刷新（别的窗口/手机/观察器保存）**不是**首次加载：它不该把表单换
    // 回「读取中…」。那不是视觉小事——输入框被卸载重挂会丢焦点、丢选区，
    // 用户在打字时别人保存一次，光标就跳走了。
    let invalidate: (() => void) | null = null;
    const subscribe = (listener: () => void) => {
      invalidate = listener;
      return () => {
        invalidate = null;
      };
    };
    // 两个字段：用户改 A，远端改 B。这样才能区分「原地刷新」与「整块重建」，
    // 也不会因为同字段冲突（那是另一条测试的语义）而看不出刷新结果。
    // 两级布局下一次只渲染一组：两个字段必须同组，才能同时看到「用户改的 A」
    // 与「远端改的 B」。
    const remote: Record<string, number> = { "agent.max_turns": 200, "agent.max_direct_children": 20 };
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        // 给刷新加一点延迟，否则「闪一下」可能被批处理吃掉，测试就抓不到。
        await new Promise((r) => setTimeout(r, 20));
        return {
          live_apply_version: 1,
          fields: [
            field({ key: "agent.max_turns", label: "最大轮次", value: remote["agent.max_turns"] }),
            field({
              key: "agent.max_direct_children",
              label: "直接子 agent 上限",
              value: remote["agent.max_direct_children"],
              default: "20",
            }),
          ],
          path: "/x/settings.json",
        };
      }
      return { ok: true, live_apply_version: 1 };
    });
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    input.focus();
    fireEvent.change(input, { target: { value: "640" } });

    remote["agent.max_direct_children"] = 50;
    invalidate!();

    // 刷新过程中表单必须还在（不能出现「读取中…」整块替换）。
    await new Promise((r) => setTimeout(r, 6));
    expect(screen.queryByText("读取中…")).toBeNull();
    expect(screen.getByLabelText("最大轮次")).toBe(input);
    expect(document.activeElement).toBe(input);

    // 刷新完成后：未编辑的字段跟随远端，草稿仍在原位、焦点未丢。
    await waitFor(() => expect(screen.getByText("已设为 50")).toBeTruthy());
    expect(screen.getByLabelText("最大轮次")).toBe(input);
    expect(input.value).toBe("640");
    expect(document.activeElement).toBe(input);
  });

  it("keeps its subscription while a save is in flight", async () => {
    // 保存开始/结束不能让订阅退订重订：那两次重订之间到达的通知永久丢失，而
    // 「保存期间别人也保存了」正是最需要补读的时刻。这里直接断言订阅次数——
    // 用一个在极短窗口里插入通知的测试抓不住它（重订发生在同一次渲染提交内）。
    const pendingSave = deferred<unknown>();
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      return pendingSave.promise;
    });
    let subscribes = 0;
    const subscribe = () => {
      subscribes += 1;
      return () => {};
    };
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    await screen.findByLabelText("最大轮次");
    expect(subscribes).toBe(1);

    const input = screen.getByLabelText("最大轮次") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "201" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));
    await new Promise((r) => setTimeout(r, 10));
    // 保存进行中：仍然只订阅过一次。
    expect(subscribes).toBe(1);

    pendingSave.resolve({ ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] });
    await waitFor(() => expect(screen.getByRole("button", { name: /^保存$/ })).toBeTruthy());
    await new Promise((r) => setTimeout(r, 10));
    // 保存结束：仍然只有一次。
    expect(subscribes).toBe(1);
  });

  it("clears the submitted draft even when the follow-up read fails", async () => {
    // 保存已经成功、宿主也回了回执，但紧接着的权威读失败（例如另一进程正在写）。
    // 此时那几项**已经不是未保存状态**了。若只在读成功后才清理草稿，界面会一直
    // 挂着「（未保存）」并启用保存按钮，用户会以为保存没生效而反复点。
    let saved = false;
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        if (saved) throw new Error("settings read timed out");
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      saved = true;
      return { ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "201" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    // 草稿必须已被确认清理：保存按钮回到禁用，且不再标「未保存」。
    await waitFor(() => {
      const btn = screen.getByRole("button", { name: /^保存$/ }) as HTMLButtonElement;
      expect(btn.disabled).toBe(true);
    });
    const saveBtn = screen.getByRole("button", { name: /^保存$/ }) as HTMLButtonElement;
    expect(saveBtn.disabled).toBe(true);
    expect(screen.queryByText("未保存")).toBeNull();
  });

  it("adopts a remote change for a field the user has not touched", async () => {
    let invalidate: (() => void) | null = null;
    const subscribe = (listener: () => void) => {
      invalidate = listener;
      return () => {
        invalidate = null;
      };
    };
    let value = 200;
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value })], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1 };
    });
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    expect(await screen.findByText("已设为 200")).toBeTruthy();

    // Another window saved 250; the host says "settings changed".
    value = 250;
    fireEvent.click(screen.getByRole("button", { name: /保存/ })); // no-op: nothing dirty
    expect(invalidate).toBeTypeOf("function");
    invalidate!();

    await waitFor(() => expect(screen.getByText("已设为 250")).toBeTruthy());
  });

  it("keeps the user's draft when the remote changed the same field", async () => {
    let invalidate: (() => void) | null = null;
    const subscribe = (listener: () => void) => {
      invalidate = listener;
      return () => {
        invalidate = null;
      };
    };
    let value = 200;
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value })], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1 };
    });
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "300" } });

    value = 250;
    invalidate!();

    await waitFor(() => expect(screen.getByText(/这些项在别处也被改过/)).toBeTruthy());
    expect((screen.getByLabelText("最大轮次") as HTMLInputElement).value).toBe("300");
  });

  it("ignores a late read from an abandoned request", async () => {
    // Two reads race: the first is slow. Its response must not overwrite what the
    // second (authoritative) read already showed.
    const first = deferred<unknown>();
    let readCount = 0;
    let invalidate: (() => void) | null = null;
    const subscribe = (listener: () => void) => {
      invalidate = listener;
      return () => {
        invalidate = null;
      };
    };
    const call = vi.fn(async (method: string) => {
      if (method !== "settings/read") return { ok: true, live_apply_version: 1 };
      readCount += 1;
      if (readCount === 1) return first.promise;
      return { live_apply_version: 1, fields: [field({ value: 900 })], path: "/x/settings.json" };
    });
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    // The first read is still pending; a notification triggers the second.
    invalidate!();
    await waitFor(() => expect(screen.getByText("已设为 900")).toBeTruthy());

    // Now the stale first read lands with an older value.
    first.resolve({ live_apply_version: 1, fields: [field({ value: 100 })], path: "/x/settings.json" });
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByText("已设为 900")).toBeTruthy();
    expect(screen.queryByText("已设为 100")).toBeNull();
  });

  it("says only 已保存 when the host does not report live apply", async () => {
    // An old host answers `{ok:true}` with no capability. Promising a hot reload
    // there would be a lie the user could not detect until much later.
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") return { fields: [field({ value: 200 })], path: "/x/settings.json" };
      return { ok: true };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "210" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => expect(screen.getByText("已保存。")).toBeTruthy());
    expect(screen.queryByText(/下一个安全执行点/)).toBeNull();
  });

  it("promises live apply when the host reports it", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "210" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => expect(screen.getByText(/下一个安全执行点/)).toBeTruthy());
  });

  it("adds the sandbox exception when the batch touches the default sandbox", async () => {
    const sandbox = field({
      key: "startup.sandbox",
      group: "startup",
      label: "默认沙箱",
      type: "select",
      value: "read-only",
      options: ["read-only", "workspace-write"],
    });
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        return { live_apply_version: 1, fields: [sandbox], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1, changed_keys: ["startup.sandbox"] };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="startup" />);
    // 两项枚举现在是三段式分段控件（默认 / 只读 / 工作区可写），不再是原生
    // <select>，故按 radio 交互；提交的仍是原始后端值。
    fireEvent.click(await screen.findByRole("radio", { name: "工作区可写" }));
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => expect(screen.getByText(/仅影响保存后新建会话/)).toBeTruthy());
  });

  it("does not let the success toast hide a failed follow-up read", async () => {
    // spec §8.2：读取失败要显示错误，不能被旧的成功提示掩盖。保存成功后的权威读
    // 若失败，用户必须看到"保存了，但没能确认当前值"，而不是绿灯。
    let saved = false;
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        if (saved) throw new Error("settings read timed out");
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      saved = true;
      return { ok: true, live_apply_version: 1, changed_keys: ["agent.max_turns"] };
    });
    render(<SettingsRuntimeTab call={call} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "201" } });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => expect(screen.getByText(/settings read timed out/)).toBeTruthy());
    // 不能同时挂着"已保存…"的成功提示。
    expect(screen.queryByText(/支持热更新的同实例会话/)).toBeNull();
  });

  it("keeps the draft and shows the error when a read fails", async () => {
    // A failed refresh must not wipe what the user typed, and must not leave the
    // last success message standing as if nothing happened.
    let fail = false;
    const call = vi.fn(async (method: string) => {
      if (method === "settings/read") {
        if (fail) throw new Error("read failed");
        return { live_apply_version: 1, fields: [field({ value: 200 })], path: "/x/settings.json" };
      }
      return { ok: true, live_apply_version: 1 };
    });
    let invalidate: (() => void) | null = null;
    const subscribe = (listener: () => void) => {
      invalidate = listener;
      return () => {
        invalidate = null;
      };
    };
    render(<SettingsRuntimeTab call={call} subscribe={subscribe} initialGroup="agent" />);
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "777" } });

    fail = true;
    invalidate!();
    await waitFor(() => expect(screen.getByText(/read failed/)).toBeTruthy());
    expect((screen.getByLabelText("最大轮次") as HTMLInputElement).value).toBe("777");
  });
});

describe("SettingsRuntimeTab visual polish", () => {
  it("shows customised count pill on group header only when fields are customised", async () => {
    const fields = [
      field({ key: "agent.max_turns", value: 300 }),
      field({ key: "agent.max_direct_children", label: "直接子 agent 上限", value: null }),
      field({ key: "compact.ratio", group: "compact", label: "压缩触发占比（%）", value: null }),
    ];
    render(<SettingsRuntimeTab call={callWith(fields)} />);

    expect(await screen.findByText("已自定义 1 项")).toBeTruthy();
    expect(screen.queryByText("已自定义 0 项")).toBeNull();
  });

  it("supports 3-state segmented control for binary select and shows pending count in footer", async () => {
    const power = field({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      value: null,
      default: "true",
      options: ["true", "false"],
      min: null,
    });
    const call = callWith([power]);
    render(<SettingsRuntimeTab call={call} initialGroup="power" />);

    const offBtn = await screen.findByRole("radio", { name: "关" });
    fireEvent.click(offBtn);

    expect(screen.getByText("未保存")).toBeTruthy();
    expect(screen.getByText("已改动 1 项")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "power.prevent_idle_sleep": "false" },
      });
    });
  });

  it("submits null when switching a customised binary select back to default segment", async () => {
    const power = field({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      value: "false",
      default: "true",
      options: ["true", "false"],
      min: null,
    });
    const call = callWith([power]);
    render(<SettingsRuntimeTab call={call} initialGroup="power" />);

    const defaultBtn = await screen.findByRole("radio", { name: "默认（开）" });
    fireEvent.click(defaultBtn);
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "power.prevent_idle_sleep": null },
      });
    });
  });
});

describe("runtime settings labels (en)", () => {
  it("localizes known groups and enums, and falls back to backend strings for unknown keys", () => {
    const labels = getGroupLabels("en");
    expect(labels.compact).toBe("Context compaction");
    expect(labelFor("startup.sandbox", "workspace-write", "en")).toBe("Workspace write");

    // 未知分组 / 枚举值原样返回后端字符串，不造空话。
    expect(labels.unknown_group).toBeUndefined();
    expect(labelFor("startup.sandbox", "unknown-value", "en")).toBe("unknown-value");
  });

  it("renders group headings and buttons in English inside a provider", async () => {
    const tuiField = field({
      key: "tui.notification_method",
      group: "tui",
      label: "通知协议",
      type: "select",
      options: ["auto", "osc9", "bel"],
      default: "auto",
      description: "auto 按终端自动选择；osc9 带正文，bel 只响铃",
      min: null,
    });
    render(
      <I18nProvider language="en">
        <SettingsRuntimeTab call={callWith([tuiField])} />
      </I18nProvider>,
    );
    expect(await screen.findByText("Terminal notifications")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Save$/ })).toBeTruthy();
  });
});

describe("runtime field localization", () => {
  it("maps known backend keys to localized label/description", () => {
    const known = field();
    expect(fieldLabel(known as never, "en")).toBe("Max turns");
    expect(fieldDescription(known as never, "en")).toBe(
      "Maximum number of turns the agent may take in one conversation",
    );
  });

  it("falls back to the raw backend label/description for unknown keys", () => {
    const unknown = field({
      key: "future.brand_new",
      label: "未来字段",
      description: "后端新加，前端还不知道",
    });
    expect(fieldLabel(unknown as never, "en")).toBe("未来字段");
    expect(fieldDescription(unknown as never, "en")).toBe("后端新加，前端还不知道");
  });
});

/**
 * 视觉图片组（`vision`）。
 *
 * 后端的 `label` / `description` 在这里故意写成与字典不同的文字：字典命中时
 * 页面必须显示字典值，回落逻辑一旦生效就会露出这些占位文案，测试立刻变红。
 */
describe("SettingsRuntimeTab vision group", () => {
  const visionFields = () => [
    field({
      key: "vision.max_history_images",
      group: "vision",
      label: "后端原始标题-历史图片",
      type: "number",
      value: null,
      default: "",
      description: "后端原始说明-历史图片",
      min: 1,
      max: 1000,
    }),
    field({
      key: "vision.max_image_dimension",
      group: "vision",
      label: "后端原始标题-长边",
      type: "number",
      value: null,
      default: "2048",
      description: "后端原始说明-长边",
      min: 256,
      max: 6000,
    }),
  ];

  it("renders the vision heading, hint, labels, and descriptions in Chinese", async () => {
    // 显式指定语言：模块级 locale 会被前面用 `I18nProvider language="en"` 的测试改成 en，
    // 且 `cleanup` 不会还原它。靠默认值断言就是在依赖测试执行顺序。
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={callWith(visionFields())} initialGroup="vision" />
      </I18nProvider>,
    );

    expect(await screen.findByRole("heading", { name: "视觉图片" })).toBeTruthy();
    expect(
      screen.getByText("历史图片保留数量与发送/查看时的分辨率缩放上限"),
    ).toBeTruthy();

    const historyInput = (await screen.findByLabelText("历史图片数量上限")) as HTMLInputElement;
    const dimensionInput = screen.getByLabelText("图片最大长边（像素）") as HTMLInputElement;
    // 字段的 type / min / max 必须原样落到控件上，否则用户能输入越界值。
    expect(historyInput.type).toBe("number");
    expect(historyInput.min).toBe("1");
    expect(historyInput.max).toBe("1000");
    expect(dimensionInput.type).toBe("number");
    expect(dimensionInput.min).toBe("256");
    expect(dimensionInput.max).toBe("6000");
    // 未设置项显示默认值：空默认串显示成破折号，有默认值则显示数字。
    expect(screen.getByText("默认 —")).toBeTruthy();
    expect(screen.getByText("默认 2048")).toBeTruthy();

    expect(
      screen.getByText(
        "单次请求最多保留的最近历史图片张数（留空表示仅受模型上限约束；与模型上限冲突时取较小值）",
      ),
    ).toBeTruthy();
    expect(
      screen.getByText("发送图片及默认高清看图时的长边像素上限（256–6000，默认 2048）"),
    ).toBeTruthy();

    // 绝不能漏出后端原始文案或英文组名。
    expect(screen.queryByText("后端原始标题-历史图片")).toBeNull();
    expect(screen.queryByText("vision")).toBeNull();
  });

  it("places the vision group directly after compaction and before the other UI groups", async () => {
    const fields = [
      field({ key: "agent.max_turns" }),
      field({ key: "compact.ratio", group: "compact", label: "压缩触发占比（%）" }),
      ...visionFields(),
      field({
        key: "tui.notifications",
        group: "tui",
        label: "通知方式",
        type: "select",
        options: ["true", "false"],
      }),
    ];
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={callWith(fields)} />
      </I18nProvider>,
    );
    await screen.findByRole("button", { name: /视觉图片/ });

    // 两级布局下一次只渲染一组，顺序只能在一级目录的行序上验。
    const renderedOrder = Array.from(document.querySelectorAll("[data-runtime-group]")).map(
      (node) => (node as HTMLElement).dataset.runtimeGroup,
    );
    expect(renderedOrder).toEqual(["agent", "compact", "vision", "tui"]);
    // 顺序表本身也要登记 vision，否则上面的渲染顺序只是巧合。
    expect(GROUP_ORDER.indexOf("vision")).toBe(GROUP_ORDER.indexOf("compact") + 1);
  });

  it("saves both vision fields as dotted keys in one patch", async () => {
    const call = callWith(visionFields());
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={call} initialGroup="vision" />
      </I18nProvider>,
    );

    fireEvent.change(await screen.findByLabelText("历史图片数量上限"), {
      target: { value: "12" },
    });
    fireEvent.change(screen.getByLabelText("图片最大长边（像素）"), {
      target: { value: "1024" },
    });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    // 数字输入框给出的是字符串，`settings/write` 的既有契约就是原样透传
    // （后端按 `FieldSpec.type = number` 解析），不能在这里偷偷 `Number()`。
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: {
          "vision.max_history_images": "12",
          "vision.max_image_dimension": "1024",
        },
      });
    });
  });

  it("renders the vision group in English inside a provider", async () => {
    render(
      <I18nProvider language="en">
        <SettingsRuntimeTab call={callWith(visionFields())} initialGroup="vision" />
      </I18nProvider>,
    );

    expect(await screen.findByRole("heading", { name: "Vision images" })).toBeTruthy();
    expect(
      screen.getByText(
        "How many history images to keep, and the resolution cap for sent and previewed images",
      ),
    ).toBeTruthy();
    expect(await screen.findByLabelText("Max history images")).toBeTruthy();
    expect(screen.getByLabelText("Max image longest edge (px)")).toBeTruthy();
    expect(
      screen.getByText(
        "Maximum number of most recent history images kept in a single request (leave empty to rely only on the model limit; when both apply, the smaller wins)",
      ),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Longest-edge pixel cap for sent images and default high-detail image viewing (256–6000, default 2048)",
      ),
    ).toBeTruthy();
  });

  it("maps the vision keys through fieldLabel and fieldDescription", () => {
    const [history, dimension] = visionFields();
    expect(fieldLabel(history as never, "zh-CN")).toBe("历史图片数量上限");
    expect(fieldLabel(history as never, "en")).toBe("Max history images");
    expect(fieldDescription(history as never, "en")).toBe(
      "Maximum number of most recent history images kept in a single request (leave empty to rely only on the model limit; when both apply, the smaller wins)",
    );
    expect(fieldDescription(history as never, "zh-CN")).toBe(
      "单次请求最多保留的最近历史图片张数（留空表示仅受模型上限约束；与模型上限冲突时取较小值）",
    );
    expect(fieldLabel(dimension as never, "zh-CN")).toBe("图片最大长边（像素）");
    expect(fieldLabel(dimension as never, "en")).toBe("Max image longest edge (px)");
    expect(fieldDescription(dimension as never, "zh-CN")).toBe(
      "发送图片及默认高清看图时的长边像素上限（256–6000，默认 2048）",
    );
    // 分组标题与说明表也要登记 vision，否则页面会露出英文组名。
    // 这两张兼容导出在模块加载时按当时 locale 求值，本文件加载时为 zh-CN。
    expect(GROUP_LABELS.vision).toBe("视觉图片");
    expect(GROUP_HINTS.vision).toBe("历史图片保留数量与发送/查看时的分辨率缩放上限");
  });
});

/**
 * 全局上下文软上限（`compact.max_context_length`）。
 *
 * 与 vision 组同一套写法：后端 label/description 故意写成不同文字，字典未命中时
 * 页面会露出占位文案，测试立刻变红。
 */
describe("SettingsRuntimeTab compact.max_context_length", () => {
  const contextField = (over: Partial<Record<string, unknown>> = {}) =>
    field({
      key: "compact.max_context_length",
      group: "compact",
      label: "后端原始标题-最大上下文长度",
      type: "number",
      value: null,
      default: "",
      description: "后端原始说明-最大上下文长度",
      min: 1000,
      max: 10000000,
      ...over,
    });

  it("maps the key through fieldLabel and fieldDescription in both languages", () => {
    const field_ = contextField();
    expect(fieldLabel(field_ as never, "zh-CN")).toBe("最大上下文长度（tokens）");
    expect(fieldDescription(field_ as never, "zh-CN")).toBe(
      "全局上下文窗口软上限（tokens）；留空则跟随模型配置（默认 200,000），与模型上下文长度同时设置时取较小值",
    );
    expect(fieldLabel(field_ as never, "en")).toBe("Max context length (tokens)");
    expect(fieldDescription(field_ as never, "en")).toBe(
      "Global soft cap for the context window (tokens); leave empty to follow the model config (default 200,000). When both the model context length and this cap are set, the smaller value is used",
    );
  });

  it("renders the localized label and description in the compact group", async () => {
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={callWith([contextField()])} initialGroup="compact" />
      </I18nProvider>,
    );

    expect(await screen.findByText("上下文压缩")).toBeTruthy();
    const input = (await screen.findByLabelText("最大上下文长度（tokens）")) as HTMLInputElement;
    expect(input.type).toBe("number");
    // 边界原样落到控件上，与后端 FieldSpec 的 min/max 一致。
    expect(input.min).toBe("1000");
    expect(input.max).toBe("10000000");
    expect(
      screen.getByText(
        "全局上下文窗口软上限（tokens）；留空则跟随模型配置（默认 200,000），与模型上下文长度同时设置时取较小值",
      ),
    ).toBeTruthy();
    // 绝不能漏出后端原始文案。
    expect(screen.queryByText("后端原始标题-最大上下文长度")).toBeNull();
    expect(screen.queryByText("后端原始说明-最大上下文长度")).toBeNull();
  });

  it("renders in English inside a provider", async () => {
    render(
      <I18nProvider language="en">
        <SettingsRuntimeTab call={callWith([contextField()])} initialGroup="compact" />
      </I18nProvider>,
    );

    expect(await screen.findByLabelText("Max context length (tokens)")).toBeTruthy();
    expect(
      screen.getByText(
        "Global soft cap for the context window (tokens); leave empty to follow the model config (default 200,000). When both the model context length and this cap are set, the smaller value is used",
      ),
    ).toBeTruthy();
  });

  it("keeps the three-state semantics: unset, set, and restore to null", async () => {
    const unsetCall = callWith([contextField()]);
    const first = render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={unsetCall} initialGroup="compact" />
      </I18nProvider>,
    );
    // 未设置：显示「默认 —」（默认值为空串），不出现「已设为」与恢复按钮。
    expect(await screen.findByText("默认 —")).toBeTruthy();
    expect(screen.queryByText(/已设为/)).toBeNull();
    expect(screen.queryByRole("button", { name: /恢复默认/ })).toBeNull();
    first.unmount();

    const setCall = callWith([contextField({ value: 128000 })]);
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={setCall} initialGroup="compact" />
      </I18nProvider>,
    );
    // 已设置：显示「已设为」，恢复按钮可点，并把 null 写回宿主。
    expect(await screen.findByText("已设为 128000")).toBeTruthy();
    const restore = screen.getByRole("button", { name: /恢复默认/ }) as HTMLButtonElement;
    expect(restore.disabled).toBe(false);
    fireEvent.click(restore);
    await waitFor(() => {
      expect(setCall).toHaveBeenCalledWith("settings/write", {
        patch: { "compact.max_context_length": null },
      });
    });
  });

  it("submits a typed value as a string under the dotted key", async () => {
    const call = callWith([contextField()]);
    render(
      <I18nProvider language="zh-CN">
        <SettingsRuntimeTab call={call} initialGroup="compact" />
      </I18nProvider>,
    );

    fireEvent.change(await screen.findByLabelText("最大上下文长度（tokens）"), {
      target: { value: "250000" },
    });
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "compact.max_context_length": "250000" },
      });
    });
  });
});
