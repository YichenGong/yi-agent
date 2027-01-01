/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";

const mockOpenDialog = vi.hoisted(() => vi.fn<() => Promise<string | null>>());
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: mockOpenDialog,
}));
import {
  RemoteSettings,
  type RemoteInvoke,
  type RemoteStatusListener,
} from "./RemoteSettings";
import { I18nProvider } from "./lib/i18n";

/** 最小的 IPC 替身：按 command 名回答，其余命令记录参数。 */
function fakeInvoke(answers: Record<string, unknown>): {
  invoke: RemoteInvoke;
  calls: Array<{ command: string; args?: Record<string, unknown> }>;
} {
  const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
  const invoke: RemoteInvoke = async <T,>(
    command: string,
    args?: Record<string, unknown>,
  ) => {
    calls.push({ command, args });
    if (command in answers) return answers[command] as T;
    return null as T;
  };
  return { invoke, calls };
}

/**
 * 事件总线的替身：记录注册过的监听器，测试手动「推一帧」进来。
 *
 * 不 mock `@tauri-apps/api/event` 模块：组件把这个接缝做成了显式 prop，注入比
 * 模块级 mock 更快也更明确。
 */
function fakeBus(): {
  listen: RemoteStatusListener;
  emit: (event: string, payload: Record<string, unknown>) => void;
  events: () => string[];
} {
  const handlers = new Map<
    string,
    (payload: Record<string, unknown>) => void
  >();
  const registered: string[] = [];
  const listen: RemoteStatusListener = async (event, handler) => {
    registered.push(event);
    handlers.set(event, handler);
    return () => handlers.delete(event);
  };
  return {
    listen,
    emit: (event, payload) => handlers.get(event)?.(payload),
    events: () => registered,
  };
}

afterEach(cleanup);

const FOO = {
  id: "build-box",
  label: "构建机",
  host: "dev@build-box",
  port: 2222,
  remote_arch: "x86_64-unknown-linux-gnu",
  binary_version: "0.1.10",
};

describe("RemoteSettings", () => {
  /**
   * dev-only 功能在 stable 上不该有任何痕迹：闸门关着连标题都不该出现。
   */
  it("renders nothing when the gate is off", async () => {
    const { invoke } = fakeInvoke({ remote_enabled: false });
    const { container } = render(<RemoteSettings invoke={invoke} />);
    await waitFor(() => expect(screen.queryByText("远程服务器")).toBeNull());
    expect(container.innerHTML).toBe("");
  });

  it("lists a configured server with its host and port", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(await screen.findByText("构建机")).toBeTruthy();
    // 端口非空时与 host 合成一个 ssh 目标，避免用户以为连的是 22。
    expect(screen.getByText(/dev@build-box:2222/)).toBeTruthy();
  });

  it("treats a server with no slot state as disconnected", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(await screen.findByText("已断开")).toBeTruthy();
    expect(screen.getByRole("button", { name: "连接" })).toBeTruthy();
  });

  /**
   * 状态以事件为准：宿主宰了 5 次失败之后停止自动重试，此刻面板若不跟着变，
   * 用户看到的是一个永远「连接中」的假状态。
   */
  it("updates the shown state from app-server://status/<id> events", async () => {
    const bus = fakeBus();
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connecting" } } },
    });
    render(<RemoteSettings invoke={invoke} listen={bus.listen} />);
    expect(await screen.findByText("连接中")).toBeTruthy();
    await waitFor(() => expect(bus.events()).toContain("app-server://status/build-box"));

    bus.emit("app-server://status/build-box", {
      state: "installing",
      stage: "downloading",
    });
    expect(await screen.findByText("安装中")).toBeTruthy();
    expect(screen.getByText(/正在下载远端组件/)).toBeTruthy();

    bus.emit("app-server://status/build-box", {
      state: "disconnected",
      reason: "gave up after 5 attempts",
    });
    expect(await screen.findByText("gave up after 5 attempts")).toBeTruthy();
    expect(screen.getByRole("button", { name: "连接" })).toBeTruthy();
  });

  it("renders live install progress from app-server://status events", async () => {
    const bus = fakeBus();
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connecting" } } },
    });
    render(<RemoteSettings invoke={invoke} listen={bus.listen} />);
    await waitFor(() => expect(bus.events()).toContain("app-server://status/build-box"));

    bus.emit("app-server://status/build-box", {
      state: "installing",
      stage: "uploading",
      progress: {
        transferredBytes: 6400000,
        totalBytes: 15200000,
        bytesPerSec: 327680,
        resumed: true,
        mode: "zstd",
      },
    });

    const bar = await screen.findByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
    expect(screen.getByText(/320 KB\/s/)).toBeTruthy();
    expect(screen.getByText("已续传")).toBeTruthy();
    expect(screen.getByText("正在上传到远端…")).toBeTruthy();
  });

  it("renders install progress from the remote_status snapshot", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: {
        slots: {
          "build-box": {
            status: "installing",
            stage: "downloading",
            progress: {
              transferredBytes: 6400000,
              totalBytes: 15200000,
              bytesPerSec: 327680,
              resumed: true,
            },
          },
        },
      },
    });
    render(<RemoteSettings invoke={invoke} />);

    const bar = await screen.findByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
    expect(screen.getByText("正在下载远端组件…")).toBeTruthy();
  });

  it("renders the local dev build stage with its live detail", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: {
        slots: {
          "build-box": {
            status: "installing",
            stage: "building",
            progress: {
              transferredBytes: 0,
              mode: "zigbuild",
              detail: "yi-agent (42, 25s)",
            },
          },
        },
      },
    });
    render(<RemoteSettings invoke={invoke} />);

    expect(await screen.findByText("正在本地编译开发版…")).toBeTruthy();
    expect(screen.getByText("yi-agent (42, 25s)")).toBeTruthy();
    // 没有 totalBytes：仍是不确定态进度条（不能编出一个百分比）。
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBeNull();
  });

  it("shows the dev-binary-unavailable remediation banner with a local binary action", async () => {
    const bus = fakeBus();
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connecting" } } },
    });
    render(<RemoteSettings invoke={invoke} listen={bus.listen} />);
    await waitFor(() => expect(bus.events()).toContain("app-server://status/build-box"));

    bus.emit("app-server://status/build-box", {
      state: "disconnected",
      reason: "local repo has uncommitted tracked changes",
      errorCode: "remote_dev_binary_unavailable",
    });

    expect(
      await screen.findByText("local repo has uncommitted tracked changes"),
    ).toBeTruthy();
    expect(screen.getByText(/未能自动编译匹配远端的二进制/)).toBeTruthy();

    mockOpenDialog.mockResolvedValueOnce("/tmp/yi-agent");
    fireEvent.click(screen.getByRole("button", { name: "选择本地二进制" }));
    expect(await screen.findByText(/将上传 \/tmp\/yi-agent/)).toBeTruthy();
  });

  it("treats malformed progress as indeterminate and clears it once connected", async () => {
    const bus = fakeBus();
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connecting" } } },
    });
    render(<RemoteSettings invoke={invoke} listen={bus.listen} />);
    await waitFor(() => expect(bus.events()).toContain("app-server://status/build-box"));

    bus.emit("app-server://status/build-box", {
      state: "installing",
      stage: "probing",
      progress: "bad",
    });
    const bar = await screen.findByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBeNull();
    expect(screen.getByText("正在探测远端平台…")).toBeTruthy();

    bus.emit("app-server://status/build-box", { state: "connected" });
    await waitFor(() => expect(screen.queryByRole("progressbar")).toBeNull());
    expect(await screen.findByText("已连接")).toBeTruthy();
  });

  it("connects and disconnects through the server id", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "连接" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    // `fromPath` 常态为 null：路径 3 是兜底，不该在未失败时带上任何东西。
    expect(calls.find((call) => call.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: null,
    });
  });

  it("disconnects a connected server", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connected" } } },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "断开" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_disconnect")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_disconnect")?.args).toEqual({
      serverId: "build-box",
    });
  });

  /**
   * 「断开」与「停止服务」是两件事（spec §5.3）：断开只掐本地 SSH 链路，远端常驻
   * app-server 继续把在途任务跑完；停止服务才是真的把那个常驻进程停掉（`remote_stop_server`）。
   * 两者必须并排且各有说明，否则用户会以为「断开」会杀掉远端任务。
   */
  it("stops the remote daemon through remote_stop_server", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connected" } } },
    });
    render(<RemoteSettings invoke={invoke} />);
    const stop = await screen.findByRole("button", { name: "停止服务" });
    // 两个动作各自把话说明白：断开只掐本地链路，停止服务才停远端常驻进程。
    expect(screen.getByRole("button", { name: "断开" }).getAttribute("title")).toBe(
      "仅断开本地连接，远端任务继续运行",
    );
    expect(stop.getAttribute("title")).toBe("停止远端常驻 app-server 进程");

    fireEvent.click(stop);
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_stop_server")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_stop_server")?.args).toEqual({
      serverId: "build-box",
    });
  });

  it("offers stop-server for a configured server even when the link is down", async () => {
    // 本地链路断了，远端常驻进程仍在跑：已配置的服务器都得能把它停掉。
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(await screen.findByRole("button", { name: "停止服务" })).toBeTruthy();
  });

  it("disables the stop button while installing and while a stop is in flight", async () => {
    const installing = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "installing" } } },
    });
    render(<RemoteSettings invoke={installing.invoke} />);
    const installBtn = (await screen.findByRole("button", {
      name: "停止服务",
    })) as HTMLButtonElement;
    expect(installBtn.disabled).toBe(true);
    cleanup();

    // 在途：按钮换文案并禁用，避免连点发出多条 ssh。
    let resolveStop: (() => void) | null = null;
    const invoke: RemoteInvoke = async <T,>(command: string) => {
      if (command === "remote_enabled") return true as T;
      if (command === "remote_list") return { enabled: true, servers: [FOO] } as T;
      if (command === "remote_status")
        return { slots: { "build-box": { status: "connected" } } } as T;
      if (command === "remote_stop_server") {
        await new Promise<void>((resolve) => {
          resolveStop = resolve;
        });
      }
      return null as T;
    };
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "停止服务" }));
    const stopping = (await screen.findByRole("button", {
      name: "停止中...",
    })) as HTMLButtonElement;
    expect(stopping.disabled).toBe(true);

    resolveStop!();
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "停止中..." })).toBeNull(),
    );
  });

  it("surfaces a stop-server failure instead of failing silently", async () => {
    const invoke: RemoteInvoke = async <T,>(command: string) => {
      if (command === "remote_enabled") return true as T;
      if (command === "remote_list") return { enabled: true, servers: [FOO] } as T;
      if (command === "remote_status")
        return { slots: { "build-box": { status: "connected" } } } as T;
      if (command === "remote_stop_server") throw new Error("ssh timed out");
      return null as T;
    };
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "停止服务" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveProperty("textContent", expect.stringContaining("ssh timed out"));
    expect(alert.textContent).toContain("停止服务失败");
  });

  /**
   * 主机指纹第一次见到时 ssh 直接失败。这不是「连接坏了」而是一次需要用户
   * 确认的信任决定，所以要给明确的按钮与说明，而不是让他自己去敲 ssh-keyscan。
   */
  it("offers the trust-and-retry path when the host key is untrusted", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: {
        slots: {
          "build-box": {
            status: "disconnected",
            lastError: "Host key verification failed.",
            errorCode: "host_key_untrusted",
          },
        },
      },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(await screen.findByText(/主机密钥尚未被信任/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "信任主机并重试" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_trust_host")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_trust_host")?.args).toEqual({
      host: "dev@build-box",
      port: 2222,
    });
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    // 信任之后顺序必须是「先信任再连」，否则重连还是会撞同一个指纹错误。
    const trust = calls.findIndex((call) => call.command === "remote_trust_host");
    const connect = calls.findIndex((call) => call.command === "remote_connect");
    expect(trust).toBeGreaterThanOrEqual(0);
    expect(connect).toBeGreaterThan(trust);
  });

  it("does not offer the binary upload fallback when nothing has failed", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connected" } } },
    });
    render(<RemoteSettings invoke={invoke} />);
    await screen.findByText("构建机");
    expect(screen.queryByRole("button", { name: "手动上传二进制" })).toBeNull();
  });

  it("offers the manual upload once there is an error to explain", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: {
        slots: { "build-box": { status: "disconnected", lastError: "下载失败" } },
      },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(
      await screen.findByRole("button", { name: "手动上传二进制" }),
    ).toBeTruthy();
  });

  it("no longer offers switch-to; renders add-folder and configure-models actions", async () => {
    const added: string[] = [];
    const configured: string[] = [];
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "connected" } } },
    });
    render(
      <RemoteSettings
        invoke={invoke}
        onAddFolder={(id) => {
          added.push(id);
        }}
        onConfigureModels={(id) => {
          configured.push(id);
        }}
      />,
    );
    await screen.findByText("构建机");
    // 全局环境切换器已移除（spec §5.1）：不再有「切换到此服务器」。
    expect(screen.queryByRole("button", { name: "切换到此服务器" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "添加文件夹" }));
    expect(added).toEqual(["build-box"]);
    fireEvent.click(screen.getByRole("button", { name: "配置模型" }));
    expect(configured).toEqual(["build-box"]);
  });

  it("lists saved remote workspaces and removes one through the host", async () => {
    let servers = [{ ...FOO, workspaces: ["/srv/app", "/srv/data"] }];
    const removed: Array<[string, string]> = [];
    const invoke: RemoteInvoke = async <T,>(
      command: string,
      args?: Record<string, unknown>,
    ) => {
      if (command === "remote_enabled") return true as T;
      if (command === "remote_list") return { enabled: true, servers } as T;
      if (command === "remote_status") return { slots: {} } as T;
      void args;
      return null as T;
    };
    render(
      <RemoteSettings
        invoke={invoke}
        onRemoveRemoteWorkspace={async (serverId, path) => {
          removed.push([serverId, path]);
          servers = servers.map((s) =>
            s.id === serverId
              ? { ...s, workspaces: (s.workspaces ?? []).filter((p) => p !== path) }
              : s,
          );
        }}
      />,
    );
    expect(await screen.findByText("/srv/app")).toBeTruthy();
    expect(screen.getByText("/srv/data")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "移除工作区 /srv/app" }));
    await waitFor(() => expect(removed).toEqual([["build-box", "/srv/app"]]));
    // 移除后本地列表刷新，剩下一项。
    await waitFor(() => expect(screen.queryByText("/srv/app")).toBeNull());
    expect(screen.getByText("/srv/data")).toBeTruthy();
  });

  it("auto-opens the add-server form when autoOpenAddForm is true", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} autoOpenAddForm />);
    // 表单字段直接可见，不必再点「新增」。
    expect(await screen.findByLabelText(/显示名/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "保存" })).toBeTruthy();
  });

  it("does not auto-open the add-server form by default", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    await screen.findByText("远程服务器");
    expect(screen.queryByLabelText(/显示名/)).toBeNull();
  });

  it("renders the add form flush inside the card when no server row precedes it", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [] },
      remote_status: { slots: {} },
    });
    const { container } = render(<RemoteSettings invoke={invoke} autoOpenAddForm />);

    const form = (await screen.findByLabelText(/显示名/)).closest("form") as HTMLFormElement;
    expect(form).toBeTruthy();
    const formClasses = form.className.split(/\s+/);
    // 空列表里表单是卡片唯一的孩子：再叠一条 border-t 会把卡片顶边画成双线。
    expect(formClasses).not.toContain("border-t");
    // 卡片自己裁掉底部直角：表单的半透明底色不能溢出圆角。
    expect(form.parentElement?.className.split(/\s+/)).toContain("overflow-hidden");
    expect(container.querySelector("ul")).toBeNull();
  });

  it("keeps the separator when a server row precedes the add form", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [FOO] },
      remote_status: { slots: { "build-box": { status: "disconnected" } } },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "新增" }));

    const form = (await screen.findByLabelText(/显示名/)).closest("form") as HTMLFormElement;
    expect(form.className.split(/\s+/)).toContain("border-t");
  });

  it("creates a server with only label/host/port/binary_version", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: { enabled: true, servers: [] },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "新增" }));
    // v1 的路径字段不该再出现：路径属于会话，不再属于服务器。
    expect(screen.queryByText(/远端目录/)).toBeNull();
    expect(screen.queryByText(/本机目录/)).toBeNull();

    fireEvent.change(screen.getByLabelText(/显示名/), {
      target: { value: "构建机" },
    });
    fireEvent.change(screen.getByLabelText(/ssh 目标/), {
      target: { value: "dev@build-box" },
    });
    fireEvent.change(screen.getByLabelText(/端口/), {
      target: { value: "2222" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_upsert")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_upsert")?.args).toEqual({
      server: { label: "构建机", host: "dev@build-box", port: 2222 },
    });
  });

  it("surfaces an upsert error instead of failing silently", async () => {
    const invoke: RemoteInvoke = async <T,>(command: string) => {
      if (command === "remote_enabled") return true as T;
      if (command === "remote_list") return { enabled: true, servers: [] } as T;
      if (command === "remote_status") return { slots: {} } as T;
      if (command === "remote_upsert") throw new Error("bad server id");
      return null as T;
    };
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "新增" }));
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveProperty(
      "textContent",
      expect.stringContaining("bad server id"),
    );

    // 空列表 + 表单开着时，横幅紧贴在表单顶边上：横幅容器要自己给出下间距，
    // 否则错误文案和表单的第一行挤成一团。
    expect(alert.parentElement?.className.split(/\s+/)).toContain("p-4");
    expect(document.querySelector("form")?.className.split(/\s+/)).toContain("border-t");
  });

  it("preserves server id when editing an existing server", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        servers: [
          {
            id: "build-box",
            label: "构建机",
            host: "dev@build-box",
            port: 2222,
          },
        ],
      },
      remote_status: { slots: {} },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText(/显示名/), {
      target: { value: "新构建机" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_upsert")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_upsert")?.args).toEqual({
      server: {
        id: "build-box",
        label: "新构建机",
        host: "dev@build-box",
        port: 2222,
      },
    });
  });

  it("clears fallback fromPath after a successful connect", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        servers: [{ id: "build-box", label: "构建机", host: "dev@build-box" }],
      },
      remote_status: {
        slots: {
          "build-box": {
            status: "disconnected",
            lastError: "下载失败",
          },
        },
      },
    });
    mockOpenDialog.mockResolvedValueOnce("/tmp/yi-agent");
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "手动上传二进制" }));
    await screen.findByText(/将上传 \/tmp\/yi-agent/);
    fireEvent.click(screen.getByRole("button", { name: "连接" }));
    await waitFor(() =>
      expect(calls.filter((c) => c.command === "remote_connect").length).toBe(1),
    );
    expect(calls.find((c) => c.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: "/tmp/yi-agent",
    });

    // 再次点击连接时，上次兜底路径应已被清掉，不再重复上传。
    fireEvent.click(screen.getByRole("button", { name: "连接" }));
    await waitFor(() =>
      expect(calls.filter((c) => c.command === "remote_connect").length).toBe(2),
    );
    const second = calls.filter((c) => c.command === "remote_connect")[1];
    expect(second.args).toEqual({
      serverId: "build-box",
      fromPath: null,
    });
  });

  /**
   * 远端组件被外部清理/版本不符时，「连接」只会再撞一次旧版本。重新安装必须
   * 走强制路径（`forceReinstall`），否则 `ensure_installed` 的「已安装即短路」
   * 会让用户以为按钮没生效。
   */
  it("reinstalls through remote_connect with forceReinstall", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        defaultBinaryVersion: "0.1.31",
        servers: [FOO],
      },
      remote_status: { slots: { "build-box": { status: "disconnected" } } },
    });
    render(<RemoteSettings invoke={invoke} />);
    fireEvent.click(await screen.findByRole("button", { name: "重新安装" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: null,
      forceReinstall: true,
    });
  });

  /**
   * 实际运行版本（`runningVersion`）与目标版本不一致时——比如已经改过配置但还
   * 没重连——界面必须说清「现在跑的是哪个版本」，并给一次重连切换的入口。
   */
  it("warns that a reconnect is pending when the running version is not the target", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        defaultBinaryVersion: "0.1.31",
        servers: [{ ...FOO, binary_version: null }],
      },
      remote_status: {
        slots: { "build-box": { status: "connected", runningVersion: "0.1.30" } },
      },
    });
    render(<RemoteSettings invoke={invoke} />);
    // 副标题显示的是实际运行的版本，不是配置里的目标版本。
    expect(await screen.findByText(/运行中 0\.1\.30/)).toBeTruthy();
    expect(
      screen.getByText(/当前运行 0\.1\.30，重连后将切换到目标版本 0\.1\.31。/),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "重连并切换" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: null,
    });
  });

  /**
   * 自愈（最多一次自动重装）也失败时宿主会给 `remote_binary_missing`。此刻
   * 普通「连接」仍然装不回来，必须给一次强制重装的补救入口。
   */
  it("offers reinstall-and-connect when the remote binary is missing", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        defaultBinaryVersion: "0.1.31",
        servers: [FOO],
      },
      remote_status: {
        slots: {
          "build-box": {
            status: "disconnected",
            errorCode: "remote_binary_missing",
            lastError: "remote yi-agent binary is missing",
          },
        },
      },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(await screen.findByText(/远端 yi-agent 组件缺失/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重新安装并连接" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: null,
      forceReinstall: true,
    });
  });

  /**
   * 远端二进制版本不支持 `app-server attach` 协议时宿主给
   * `remote_protocol_incompatible`：普通「连接」会立刻再撞同一面墙，
   * 必须把原因说出来并给一次强制重装的补救入口。
   */
  it("offers reinstall-and-connect when the remote binary is protocol-incompatible", async () => {
    const { invoke, calls } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        defaultBinaryVersion: "0.1.31",
        servers: [FOO],
      },
      remote_status: {
        slots: {
          "build-box": {
            status: "disconnected",
            errorCode: "remote_protocol_incompatible",
            lastError:
              "remote yi-agent (0.1.31) does not support `app-server attach`",
          },
        },
      },
    });
    render(<RemoteSettings invoke={invoke} />);
    expect(
      await screen.findByText(/远端 yi-agent 版本不支持常驻 app-server attach 协议/),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重新安装并连接" }));
    await waitFor(() =>
      expect(calls.some((call) => call.command === "remote_connect")).toBe(true),
    );
    expect(calls.find((call) => call.command === "remote_connect")?.args).toEqual({
      serverId: "build-box",
      fromPath: null,
      forceReinstall: true,
    });
  });

  /**
   * 状态色一律走语义 token（`trace-success`/`trace-warning`/`trace-danger`），
   * 不许出现 Tailwind 字面色阶：亮/暗主题共用同一套语义变量，字面色阶在暗色下
   * 对比度会失控。
   */
  it("uses semantic status tokens instead of literal red/emerald classes", async () => {
    const { invoke } = fakeInvoke({
      remote_enabled: true,
      remote_list: {
        enabled: true,
        servers: [
          { id: "s1", label: "Prod", host: "10.0.0.1" },
          { id: "s2", label: "Stage", host: "10.0.0.2" },
          { id: "s3", label: "Lab", host: "10.0.0.3" },
        ],
      },
      remote_status: {
        slots: {
          s1: { status: "connected" },
          s2: { status: "error", lastError: "auth failed" },
          // 未受信主机指纹走 `tone="warning"` 横幅：它同样是状态色，必须一起
          // 落在「无字面色阶」的红线内。
          s3: {
            status: "error",
            lastError: "Host key verification failed.",
            errorCode: "host_key_untrusted",
          },
        },
      },
    });
    const { container } = render(<RemoteSettings invoke={invoke} />);

    // 等三张卡都渲染出来再断言：空面板的 innerHTML 也能通过否定断言。
    expect(await screen.findByText("已连接")).toBeTruthy();
    expect(screen.getByText("auth failed")).toBeTruthy();
    expect(screen.getByText(/主机密钥尚未被信任/)).toBeTruthy();
    expect(container.innerHTML).not.toMatch(/(bg|text|border)-(emerald|red|amber)-/);
  });
});

describe("RemoteSettings (en)", () => {
  it("renders the section title and add button in English", async () => {
    const { invoke } = fakeInvoke({ remote_enabled: true, remote_list: { enabled: true, servers: [] } });
    render(
      <I18nProvider language="en">
        <RemoteSettings invoke={invoke} />
      </I18nProvider>,
    );
    expect(await screen.findByText("Remote Servers")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add" })).toBeTruthy();
  });
});
