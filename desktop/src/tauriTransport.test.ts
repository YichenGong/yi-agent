import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn(async () => undefined);
const listeners = new Map<string, (e: { payload: unknown }) => void>();
const listen = vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
  listeners.set(event, cb);
  return () => listeners.delete(event);
});

vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...(args as [])) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listen(...(args as [string, never])) }));

const { LOCAL_SLOT, eventName } = await import("./lib/slots");
const { tauriTransport } = await import("./tauriTransport");

describe("event naming", () => {
  it("matches the Rust side format", () => {
    expect(eventName("message", LOCAL_SLOT)).toBe("app-server://message/local");
  });

  it("puts the slot last so per-slot subscription is a string match", () => {
    expect(eventName("status", "proj-foo")).toBe("app-server://status/proj-foo");
  });

  it("local slot is the literal the Rust side reserves", () => {
    expect(LOCAL_SLOT).toBe("local");
  });
});

describe("tauriTransport", () => {
  beforeEach(() => {
    invoke.mockClear();
    listen.mockClear();
    listeners.clear();
  });

  it("defaults to the local slot", async () => {
    const transport = tauriTransport();
    await transport.send({ id: 1, method: "ping", params: {} });
    expect(invoke).toHaveBeenCalledWith("rpc", { id: 1, method: "ping", params: {}, slot: "local" });
    transport.onMessage(() => {});
    await vi.waitFor(() => expect(listeners.has("app-server://message/local")).toBe(true));
    transport.dispose();
  });

  it("addresses a remote slot on send and respond", async () => {
    const transport = tauriTransport("alpha");
    await transport.send({ id: 7, method: "thread/start", params: { a: 1 } });
    await transport.respond("req-1", { kind: "accept" });
    expect(invoke).toHaveBeenNthCalledWith(1, "rpc", {
      id: 7,
      method: "thread/start",
      params: { a: 1 },
      slot: "alpha",
    });
    expect(invoke).toHaveBeenNthCalledWith(2, "rpc_respond", {
      id: "req-1",
      result: { kind: "accept" },
      slot: "alpha",
    });
    transport.dispose();
  });

  it("subscribes every hook to the slot-scoped event", async () => {
    const transport = tauriTransport("alpha");
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    transport.onRequest(() => {});
    transport.onStatus(() => {});
    await vi.waitFor(() => expect(listeners.size).toBe(3));
    expect([...listeners.keys()].sort()).toEqual([
      "app-server://message/alpha",
      "app-server://request/alpha",
      "app-server://status/alpha",
    ]);
    listeners.get("app-server://message/alpha")?.({ payload: "hello" });
    expect(seen).toEqual(["hello"]);
    transport.dispose();
    await vi.waitFor(() => expect(listeners.size).toBe(0));
  });

  it("delivers the raw reverse-request payload (method included) to onRequest", async () => {
    // 客户端按 `method` 过筛审批帧，前提就是 transport 原样交出桥接转发的那一帧：
    // 一旦这里丢了 `method`（比如只挑出 `params`），审批 UI 会永远收不到请求。
    const transport = tauriTransport("alpha");
    const seen: unknown[] = [];
    transport.onRequest((r) => seen.push(r));
    await vi.waitFor(() => expect(listeners.has("app-server://request/alpha")).toBe(true));

    const frame = {
      jsonrpc: "2.0",
      id: "peer-1",
      method: "peer/listRemoteSessions",
      params: { cursor: null },
    };
    listeners.get("app-server://request/alpha")?.({ payload: frame });

    expect(seen).toEqual([frame]);
    transport.dispose();
    await vi.waitFor(() => expect(listeners.size).toBe(0));
  });

  it("dispatches both single message payloads and batched array payloads in order", async () => {
    const transport = tauriTransport("alpha");
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    await vi.waitFor(() => expect(listeners.has("app-server://message/alpha")).toBe(true));

    const single = { jsonrpc: "2.0", method: "turn/completed", params: {} };
    const deltaA = { jsonrpc: "2.0", method: "item/delta", params: { itemId: "i1", delta: "a" } };
    const deltaB = { jsonrpc: "2.0", method: "item/delta", params: { itemId: "i1", delta: "b" } };
    const response = { jsonrpc: "2.0", id: 7, result: { ok: true } };
    const deliver = listeners.get("app-server://message/alpha");

    deliver?.({ payload: single });
    deliver?.({ payload: [deltaA, deltaB] });
    deliver?.({ payload: response });

    expect(seen).toEqual([single, deltaA, deltaB, response]);
    transport.dispose();
    await vi.waitFor(() => expect(listeners.size).toBe(0));
  });
});
