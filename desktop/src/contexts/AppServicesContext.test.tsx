/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";

import { ClientRegistry } from "../lib/clientRegistry";
import type { RpcClient } from "../lib/rpc";
import { SubagentRailStore } from "../lib/subagents";
import { ThreadStore } from "../lib/threadStore";
import {
  AppServicesProvider,
  useAppServices,
  useOptionalAppServices,
  type AppServices,
} from "./AppServicesContext";

afterEach(() => {
  cleanup();
  // 断言失败时，inline 的 spy.mockRestore() 会被跳过，导致 console.error 泄漏到后续用例
  vi.restoreAllMocks();
});

/**
 * 一份只满足类型、行为无意义的替身。
 *
 * 本文件的断言只关心「Context 以什么身份把值送出去」，与各接缝真正做什么无关，
 * 故不逐个模拟 RPC 行为。
 */
function makeServices(): AppServices {
  return {
    store: new ThreadStore(),
    railStore: new SubagentRailStore(),
    registry: new ClientRegistry<RpcClient>(),
    rpc: () => null,
    localRpc: () => null,
    remoteCall: async () => ({}),
    // 泛型接缝（`<T>(command, args) => Promise<T>`）没有任何能同时满足所有 `T` 的
    // 返回值，故替身直接抛错：真有消费方调到它，会得到一句明确的失败，而不是一个
    // 类型上正确、语义上骗人的 `undefined`。
    hostInvoke: async () => {
      throw new Error("hostInvoke stub: not exercised in this test");
    },
    modelCall: async () => ({}),
    skillsCall: async () => ({}),
    mcpCall: async () => ({}),
    websearchCall: async () => ({}),
    runtimeSettingsCall: async () => ({}),
    runtimeSettingsSubscribe: () => () => {},
    kanbanSettingsCall: async () => ({}),
    flagsCall: async () => ({}),
    imageCall: async () => ({}),
    loadFullToolItem: async () => {},
  };
}

function OptionalProbe() {
  const services = useOptionalAppServices();
  return <div data-testid="optional">{services === null ? "null" : "some"}</div>;
}

function RequiredProbe() {
  useAppServices();
  return null;
}

describe("AppServicesContext", () => {
  it("returns null from useOptionalAppServices and throws from useAppServices without a provider", () => {
    render(<OptionalProbe />);
    expect(screen.getByTestId("optional").textContent).toBe("null");

    // React 会把 render 期抛出的错误同时打到 console.error：这里是预期内的失败，
    // 静默掉以免测试输出被一条假错误污染。
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    expect(() => render(<RequiredProbe />)).toThrow(/AppServicesProvider/);
    spy.mockRestore();
  });

  it("hands the very same object to both hooks under a provider", () => {
    const services = makeServices();
    let seenRequired: AppServices | null = null;
    let seenOptional: AppServices | null = null;

    function Capture() {
      seenRequired = useAppServices();
      seenOptional = useOptionalAppServices();
      return null;
    }

    render(
      <AppServicesProvider value={services}>
        <Capture />
      </AppServicesProvider>,
    );

    expect(seenRequired).toBe(services);
    expect(seenOptional).toBe(services);
  });

  it("keeps the value reference stable across unrelated parent re-renders", () => {
    const services = makeServices();
    const seen: AppServices[] = [];

    function Capture() {
      seen.push(useAppServices());
      return null;
    }

    function Parent() {
      const [bumps, setBumps] = useState(0);
      return (
        <>
          <button type="button" onClick={() => setBumps((v) => v + 1)}>
            bump
          </button>
          <span data-testid="bumps">{bumps}</span>
          <AppServicesProvider value={services}>
            <Capture />
          </AppServicesProvider>
        </>
      );
    }

    render(<Parent />);
    fireEvent.click(screen.getByText("bump"));

    expect(screen.getByTestId("bumps").textContent).toBe("1");
    expect(seen.length).toBeGreaterThanOrEqual(2);
    // 同一个对象身份，否则每次父重渲染都会让全部消费方级联重渲染。
    expect(new Set(seen).size).toBe(1);
  });
});
