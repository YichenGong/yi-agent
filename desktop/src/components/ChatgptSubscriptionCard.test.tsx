/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ChatgptSubscriptionCard } from "./ChatgptSubscriptionCard";
import type { ChatgptAuthStatusResult } from "../lib/generated/ChatgptAuthStatusResult";
import type { ChatgptModelsResult } from "../lib/generated/ChatgptModelsResult";

afterEach(cleanup);

/** 真实等待：轮询间隔是 1.5s，断言「之后不再轮询」得真的跨过一个周期。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

const LOGGED_OUT: ChatgptAuthStatusResult = {
  logged_in: false,
  email: null,
  account_id_masked: null,
  plan_type: null,
  token_state: "logged_out",
  reauth_reason: null,
  login_pending: false,
};

const LOGGED_IN: ChatgptAuthStatusResult = {
  logged_in: true,
  email: "dev@example.com",
  account_id_masked: "…1234",
  plan_type: "plus",
  token_state: "valid",
  reauth_reason: null,
  login_pending: false,
};

const MODELS: ChatgptModelsResult = {
  models: [
    {
      slug: "gpt-5.3-codex",
      display_name: "GPT-5.3 Codex",
      description: null,
      context_window: null,
      priority: 1,
    },
    { slug: "gpt-5", display_name: "GPT-5", description: "flagship", priority: 2 },
  ],
  is_fallback: false,
};

/** 方法不存在：宿主没有 chatgptAuth/*（开关关闭 / 稳定版构建）。 */
function methodNotFound(): Error & { code: number } {
  return Object.assign(new Error("method_not_found: chatgptAuth/status"), { code: -32601 });
}

function statusCalls(call: { mock: { calls: unknown[][] } }): number {
  return call.mock.calls.filter(([method]) => method === "chatgptAuth/status").length;
}

/** 登录中（等待浏览器回调）需要的 loginStart 回包。 */
const LOGIN_START_LISTENING = {
  session_id: "sess-1",
  auth_url: "https://auth.example/authorize?state=abc",
  callback_listening: true,
};

const LOGIN_START_NO_PORTS = {
  session_id: "sess-1",
  auth_url: "https://auth.example/authorize?state=abc",
  callback_listening: false,
};

describe("ChatgptSubscriptionCard", () => {
  it("starts a login, opens the auth url, and expands the manual paste area when the callback port is busy", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_NO_PORTS;
      return {};
    });
    const openUrl = vi.fn();

    render(<ChatgptSubscriptionCard call={call} openUrl={openUrl} />);

    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));

    await waitFor(() => expect(call).toHaveBeenCalledWith("chatgptAuth/loginStart", {}));
    expect(openUrl).toHaveBeenCalledWith("https://auth.example/authorize?state=abc");

    // `callback_listening: false` → 手动粘贴区默认展开，不必再点开。
    const input = (await screen.findByLabelText("回调链接")) as HTMLInputElement;
    expect(input.value).toBe("");
    expect(screen.getByRole("button", { name: "提交回调链接" })).toBeTruthy();
    // 等待中提供「取消登录」，并且主按钮让位（避免重复开一次登录会话）。
    expect(screen.getByRole("button", { name: "取消登录" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign in with ChatGPT" })).toBeNull();
  });

  it("keeps the manual paste area collapsed when the callback port is listening, and expands it on demand", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));

    await screen.findByRole("button", { name: "取消登录" });
    expect(screen.queryByLabelText("回调链接")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "粘贴回调链接" }));
    expect(await screen.findByLabelText("回调链接")).toBeTruthy();
  });

  it("submits a pasted callback link and lands in the signed-in state", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_NO_PORTS;
      if (method === "chatgptAuth/loginSubmitCallback") return LOGGED_IN;
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));

    const input = await screen.findByLabelText("回调链接");
    fireEvent.change(input, {
      target: { value: "http://localhost:1455/auth/callback?code=abc&state=xyz" },
    });
    fireEvent.click(screen.getByRole("button", { name: "提交回调链接" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("chatgptAuth/loginSubmitCallback", {
        session_id: "sess-1",
        callback_input: "http://localhost:1455/auth/callback?code=abc&state=xyz",
      }),
    );
    expect(await screen.findByText("dev@example.com")).toBeTruthy();
    // 登录完成后不再有取消登录按钮。
    expect(screen.queryByRole("button", { name: "取消登录" })).toBeNull();
  });

  it("cancels an in-flight login with the session id and returns to the signed-out state", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      if (method === "chatgptAuth/loginCancel") return { cancelled: true };
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    fireEvent.click(await screen.findByRole("button", { name: "取消登录" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("chatgptAuth/loginCancel", { session_id: "sess-1" }),
    );
    expect(await screen.findByRole("button", { name: "Sign in with ChatGPT" })).toBeTruthy();
  });

  it("lists subscription models and adds one through model/upsert", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_IN;
      if (method === "chatgptAuth/models") return MODELS;
      if (method === "model/upsert") return {};
      return {};
    });
    const onModelAdded = vi.fn();

    render(
      <ChatgptSubscriptionCard call={call} onModelAdded={onModelAdded} openUrl={vi.fn()} />,
    );

    // 已登录态显示邮箱、订阅类型与令牌状态。
    expect(await screen.findByText("dev@example.com")).toBeTruthy();
    expect(screen.getByText("plus")).toBeTruthy();
    expect(screen.getByText("正常")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "拉取订阅模型" }));
    expect(await screen.findByText("GPT-5.3 Codex")).toBeTruthy();
    expect(screen.getByText("gpt-5.3-codex")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "添加 gpt-5.3-codex" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          name: "chatgpt/gpt-5.3-codex",
          provider: "openai_chatgpt",
          api_url: "",
          model: "gpt-5.3-codex",
          api_key: "",
        }),
      ),
    );
    await waitFor(() => expect(onModelAdded).toHaveBeenCalledTimes(1));
  });

  it("says so when the model catalog is the built-in fallback list", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_IN;
      if (method === "chatgptAuth/models") return { models: MODELS.models, is_fallback: true };
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "拉取订阅模型" }));

    expect(await screen.findByText(/内置回退清单/)).toBeTruthy();
    // 回退清单同样可以添加，别把唯一的出口也一起藏掉。
    expect(screen.getByRole("button", { name: "添加 gpt-5" })).toBeTruthy();
  });

  it("warns prominently with the reason and offers a re-login when reauth is required", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status")
        // 宿主的真实形状：`reauth_required` 时 `logged_in` 是 `false`（凭证已
        // 不可用），但 `email` / `plan_type` 仍在，告警必须照样显示。
        return {
          ...LOGGED_IN,
          logged_in: false,
          token_state: "reauth_required",
          reauth_reason: "refresh_token_reused",
        };
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("refresh_token_reused");
    expect(screen.getByText("需重新登录")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "重新登录" }));
    await waitFor(() => expect(call).toHaveBeenCalledWith("chatgptAuth/loginStart", {}));
  });

  it("signs out through chatgptAuth/logout and returns to the signed-out state", async () => {
    let loggedIn = true;
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return loggedIn ? LOGGED_IN : LOGGED_OUT;
      if (method === "chatgptAuth/logout") {
        loggedIn = false;
        return { logged_out: true };
      }
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "退出登录" }));

    await waitFor(() => expect(call).toHaveBeenCalledWith("chatgptAuth/logout", {}));
    expect(await screen.findByRole("button", { name: "Sign in with ChatGPT" })).toBeTruthy();
  });

  it("stops polling chatgptAuth/status after unmount", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    const { unmount } = render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    await screen.findByRole("button", { name: "取消登录" });

    const before = statusCalls(call);
    // 轮询间隔 1.5s：等到至少一次轮询发生再拆掉组件。
    await waitFor(() => expect(statusCalls(call)).toBeGreaterThan(before), { timeout: 4000 });
    const polled = statusCalls(call);

    unmount();
    // 超过一个轮询周期再断言：卸载后不能再有任何 chatgptAuth/status。
    await sleep(1800);
    expect(statusCalls(call)).toBe(polled);
  });

  it("stops polling once the login completes", async () => {
    let loggedIn = false;
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return loggedIn ? LOGGED_IN : LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    await screen.findByRole("button", { name: "取消登录" });

    loggedIn = true;
    expect(
      await screen.findByText("dev@example.com", undefined, { timeout: 4000 }),
    ).toBeTruthy();
    const settled = statusCalls(call);
    await sleep(1800);
    expect(statusCalls(call)).toBe(settled);
  });

  it("stops polling silently when the host answers -32601 mid-flight and renders nothing", async () => {
    let statusCount = 0;
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") {
        statusCount += 1;
        if (statusCount === 1) return LOGGED_OUT;
        throw methodNotFound();
      }
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    const { container } = render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    await screen.findByRole("button", { name: "取消登录" });

    // 特性消失：卡片整块消失（且没有任何可见错误），后续也不再轮询。
    await waitFor(() => expect(container.textContent).toBe(""), { timeout: 4000 });
    const polled = statusCalls(call);
    await sleep(1800);
    expect(statusCalls(call)).toBe(polled);
  });

  it("renders nothing when the host does not implement chatgptAuth/status at all", async () => {
    const call = vi.fn(async () => {
      throw methodNotFound();
    });

    const { container } = render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    await waitFor(() => expect(call).toHaveBeenCalledWith("chatgptAuth/status", {}));
    await waitFor(() => expect(container.textContent).toBe(""));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("ignores a late submit-callback result once the login was cancelled", async () => {
    let resolveSubmit: ((value: ChatgptAuthStatusResult) => void) | null = null;
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_OUT;
      if (method === "chatgptAuth/loginStart") return LOGIN_START_NO_PORTS;
      if (method === "chatgptAuth/loginSubmitCallback") {
        return await new Promise<ChatgptAuthStatusResult>((resolve) => {
          resolveSubmit = resolve;
        });
      }
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    fireEvent.change(await screen.findByLabelText("回调链接"), {
      target: { value: "http://localhost:1455/auth/callback?code=abc&state=xyz" },
    });
    fireEvent.click(screen.getByRole("button", { name: "提交回调链接" }));
    await waitFor(() => expect(resolveSubmit).not.toBeNull());

    // 换码还挂在半空时用户取消了登录：迟到的成功回包不能让卡片「复活」成已登录态。
    fireEvent.click(screen.getByRole("button", { name: "取消登录" }));
    resolveSubmit!(LOGGED_IN);
    await sleep(50);

    expect(screen.queryByText("dev@example.com")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Sign in with ChatGPT" })).toBeTruthy();
  });

  it("does not stack overlapping status polls while one is still in flight", async () => {
    let statusCount = 0;
    let releasePoll: ((value: ChatgptAuthStatusResult) => void) | null = null;
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") {
        statusCount += 1;
        if (statusCount === 1) return LOGGED_OUT;
        return await new Promise<ChatgptAuthStatusResult>((resolve) => {
          releasePoll = resolve;
        });
      }
      if (method === "chatgptAuth/loginStart") return LOGIN_START_LISTENING;
      return {};
    });

    const { unmount } = render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in with ChatGPT" }));
    await screen.findByRole("button", { name: "取消登录" });
    await waitFor(() => expect(releasePoll).not.toBeNull(), { timeout: 4000 });

    // 第一次轮询还没回来：跨过整个 1.5s 周期也只能有这一次在飞，不排队第二次。
    await sleep(1700);
    expect(statusCalls(call)).toBe(2);

    releasePoll!(LOGGED_IN);
    expect(await screen.findByText("dev@example.com")).toBeTruthy();
    expect(statusCalls(call)).toBe(2);
    unmount();
  }, 15000);

  it("surfaces the RPC error message when adding a model fails", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "chatgptAuth/status") return LOGGED_IN;
      if (method === "chatgptAuth/models") return MODELS;
      if (method === "model/upsert")
        throw new Error("模型名 chatgpt/gpt-5 已被占用，请改名后重试");
      return {};
    });

    render(<ChatgptSubscriptionCard call={call} openUrl={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: "拉取订阅模型" }));
    fireEvent.click(await screen.findByRole("button", { name: "添加 gpt-5" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("模型名 chatgpt/gpt-5 已被占用，请改名后重试");
  });
});
