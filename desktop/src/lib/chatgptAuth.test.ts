import { describe, expect, it, vi } from "vitest";
import {
  CHATGPT_OAUTH_FLAG,
  chatgptAuthModels,
  chatgptModelUpsertInput,
  isChatgptMethodNotFound,
  normalizeChatgptAuthStatus,
  readChatgptOAuthFlag,
} from "./chatgptAuth";

describe("isChatgptMethodNotFound", () => {
  it("believes a numeric code over any message text", () => {
    expect(isChatgptMethodNotFound(Object.assign(new Error("x"), { code: -32601 }))).toBe(true);
    expect(isChatgptMethodNotFound({ rpcCode: -32601 })).toBe(true);
    // 别的错误码即便文本里带着 method not found，也不能被当成「特性不存在」吞掉。
    expect(
      isChatgptMethodNotFound(
        Object.assign(new Error("upstream method not found"), { code: -32603 }),
      ),
    ).toBe(false);
    expect(isChatgptMethodNotFound({ rpcCode: -32602, message: "-32601" })).toBe(false);
  });

  it("falls back to the message only when no numeric code is present", () => {
    expect(isChatgptMethodNotFound(new Error("-32601: method not found"))).toBe(true);
    expect(isChatgptMethodNotFound(new Error("method_not_found: flags/list"))).toBe(true);
    expect(isChatgptMethodNotFound(new Error("method not found"))).toBe(true);
    expect(isChatgptMethodNotFound("-32601")).toBe(true);
    expect(isChatgptMethodNotFound(new Error("boom"))).toBe(false);
    expect(isChatgptMethodNotFound(null)).toBe(false);
    expect(isChatgptMethodNotFound(undefined)).toBe(false);
  });
});

describe("normalizeChatgptAuthStatus", () => {
  it("fills every optional field and defaults to logged out", () => {
    expect(normalizeChatgptAuthStatus(null)).toEqual({
      logged_in: false,
      email: null,
      account_id_masked: null,
      plan_type: null,
      token_state: "logged_out",
      reauth_reason: null,
      login_pending: false,
    });
  });

  it("maps an unknown token_state by login flag and drops empty strings", () => {
    const status = normalizeChatgptAuthStatus({
      logged_in: true,
      email: "",
      plan_type: "plus",
      token_state: "something-new",
      login_pending: 1,
    });
    expect(status.email).toBeNull();
    expect(status.plan_type).toBe("plus");
    expect(status.token_state).toBe("valid");
    expect(status.login_pending).toBe(false);
  });
});

describe("chatgptAuthModels", () => {
  it("drops junk entries and keeps the well-formed ones", async () => {
    const call = vi.fn(async () => ({
      models: [
        { slug: "gpt-5", display_name: "GPT-5", priority: 2 },
        { slug: "", display_name: "nameless" },
        { display_name: "no slug" },
        { slug: "gpt-5.3-codex", priority: "high" },
      ],
      is_fallback: true,
    }));
    const result = await chatgptAuthModels(call);
    expect(result.is_fallback).toBe(true);
    expect(result.models.map((m) => m.slug)).toEqual(["gpt-5", "gpt-5.3-codex"]);
    // 缺 display_name 回落到 slug，非数字 priority 归零。
    expect(result.models[1]).toMatchObject({ display_name: "gpt-5.3-codex", priority: 0 });
  });

  it("returns an empty list when the host sends a malformed payload", async () => {
    const call = vi.fn(async () => ({ models: "nope" }));
    await expect(chatgptAuthModels(call)).resolves.toEqual({ models: [], is_fallback: false });
  });
});

describe("readChatgptOAuthFlag", () => {
  it("reads the chatgpt_subscription_oauth row", async () => {
    const call = vi.fn(async () => ({
      flags: [{ name: CHATGPT_OAUTH_FLAG, enabled: true, source: "file" }],
    }));
    await expect(readChatgptOAuthFlag(call)).resolves.toBe(true);
    expect(call).toHaveBeenCalledWith("flags/list", {});
  });

  it("is false when the flag is off, missing, or the call fails", async () => {
    await expect(
      readChatgptOAuthFlag(
        vi.fn(async () => ({ flags: [{ name: CHATGPT_OAUTH_FLAG, enabled: false }] })),
      ),
    ).resolves.toBe(false);
    await expect(readChatgptOAuthFlag(vi.fn(async () => ({})))).resolves.toBe(false);
    await expect(
      readChatgptOAuthFlag(
        vi.fn(async () => {
          throw Object.assign(new Error("method_not_found: flags/list"), { code: -32601 });
        }),
      ),
    ).resolves.toBe(false);
    await expect(readChatgptOAuthFlag(undefined)).resolves.toBe(false);
  });
});

describe("chatgptModelUpsertInput", () => {
  it("builds the keyless subscription entry payload", () => {
    expect(chatgptModelUpsertInput("gpt-5.3-codex")).toEqual({
      name: "chatgpt/gpt-5.3-codex",
      provider: "openai_chatgpt",
      api_url: "",
      model: "gpt-5.3-codex",
      api_key: "",
    });
  });
});
