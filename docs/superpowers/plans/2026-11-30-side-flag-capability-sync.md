# 桌面端旁问开关切换实时同步能力位 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面端「设置 → 实验功能」开启或关闭 `side_conversation` 后，前端按 `flags/list` 权威结果实时更新当前连接的 `SideCapabilityRegistry`，并补齐 `-32010` 自愈重握手的能力位刷新，使 `/side` 无需重启或重连即可生效或被策略层拦截。

**Architecture:** 在纯模块 `SideCapabilityRegistry` 新增原位更新方法 `updateSupported(client, supported): boolean`（保留原 `canControl`，未登记 client 不凭空写入），由 `App.tsx` 的 `flagsCall` 在 `flags/set` 回读 `flags/list` 后驱动更新与重渲染；同时让 `App.tsx` 的 `recoveryRef.current` 消费裸 `initialize` 回包并调用 `sideCapabilityRef.current.set(...)`。不改动 Rust 后端与 RPC 协议。

**Tech Stack:** TypeScript, React 18, Vitest + Testing Library (`desktop/`).

## Global Constraints

- 严禁在 `main` 分支直接修改代码或提交；按 worktree 流程在独立分支开发。
- 不修改 Rust 后端协议（不新增 `capabilitiesChanged` 类服务端广播，不触碰 `build_kind` 硬闸）。
- 能力位回灌与本地旁问关闭判定一律以重读 `flags/list` 得到的**权威值**为准，不得以 `flags/set` 入参的 `params.enabled` 当最终状态。
- 仅在 `activeSlotRef.current === LOCAL_SLOT` 时由 `flagsCall` 更新本地客户端的旁支能力位，不触碰远端项目连接。
- 保留 `App.tsx` 握手窗口期的既有默认值语义（渲染侧 `currentSideCap?.supported ?? true`，动作侧 `cap?.supported ?? false`）。
- 提交前必须通过 `cd desktop && npx vitest run`、`cd desktop && npx tsc --noEmit && npm run build`，并按项目规范同步更新 `docs/project-management/desktop.md`（若计数变化同步 `docs/project-management/README.md`）。

---

### Task 1: `SideCapabilityRegistry.updateSupported` 与单元测试

**Files:**
- Modify: `desktop/src/lib/sideCapability.ts:50-60`
- Create: `desktop/src/lib/sideCapability.test.ts`

**Interfaces:**
- Consumes: `SideCapability`, `parseSideCapability`, `SideCapabilityRegistry` (`desktop/src/lib/sideCapability.ts`)
- Produces: `SideCapabilityRegistry.prototype.updateSupported(client: RpcClient, supported: boolean): boolean`

- [ ] **Step 1: 创建失败的单元测试 `desktop/src/lib/sideCapability.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import type { RpcClient } from "./rpc";
import { parseSideCapability, SideCapabilityRegistry } from "./sideCapability";

function fakeClient(): RpcClient {
  return {} as RpcClient;
}

describe("parseSideCapability", () => {
  it("treats missing capabilities as unsupported while preserving scope", () => {
    expect(parseSideCapability({}, "admin")).toEqual({
      supported: false,
      canControl: true,
    });
    expect(parseSideCapability({}, "observe")).toEqual({
      supported: false,
      canControl: false,
    });
  });

  it("enables supported only when side_conversation_v2 is strictly true", () => {
    expect(
      parseSideCapability({ capabilities: { side_conversation_v2: true } }, "control"),
    ).toEqual({ supported: true, canControl: true });
    expect(
      parseSideCapability({ capabilities: { side_conversation_v2: "true" } }, "control"),
    ).toEqual({ supported: false, canControl: true });
  });
});

describe("SideCapabilityRegistry.updateSupported", () => {
  it("returns false and does not invent an entry for an unregistered client", () => {
    const reg = new SideCapabilityRegistry();
    const client = fakeClient();

    expect(reg.updateSupported(client, true)).toBe(false);
    expect(reg.get(client)).toBeUndefined();
  });

  it("returns false when supported is unchanged", () => {
    const reg = new SideCapabilityRegistry();
    const client = fakeClient();
    reg.set(client, { supported: false, canControl: true });

    expect(reg.updateSupported(client, false)).toBe(false);
    expect(reg.get(client)).toEqual({ supported: false, canControl: true });
  });

  it("updates supported in place while preserving canControl", () => {
    const reg = new SideCapabilityRegistry();
    const adminClient = fakeClient();
    const observeClient = fakeClient();
    reg.set(adminClient, { supported: false, canControl: true });
    reg.set(observeClient, { supported: true, canControl: false });

    expect(reg.updateSupported(adminClient, true)).toBe(true);
    expect(reg.get(adminClient)).toEqual({ supported: true, canControl: true });

    expect(reg.updateSupported(observeClient, false)).toBe(true);
    expect(reg.get(observeClient)).toEqual({ supported: false, canControl: false });
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/sideCapability.test.ts`
Expected: FAIL — `reg.updateSupported is not a function`

- [ ] **Step 3: 在 `desktop/src/lib/sideCapability.ts` 实现 `updateSupported`**

在 `SideCapabilityRegistry` 类中追加：

```ts
  /**
   * 仅更新已登记连接的 `supported` 位，保留原有的 `canControl`。
   *
   * 用于运行中切换 `side_conversation` 实验开关：未握手的 client 不凭空编造
   * 权限，值未变化时返回 `false` 以便调用方跳过无意义的重渲染。
   */
  updateSupported(client: RpcClient, supported: boolean): boolean {
    const prev = this.caps.get(client);
    if (prev === undefined || prev.supported === supported) return false;
    this.caps.set(client, { supported, canControl: prev.canControl });
    return true;
  }
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/sideCapability.test.ts`
Expected: PASS (5 passed)

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/sideCapability.ts desktop/src/lib/sideCapability.test.ts
git commit -m "feat(desktop): add SideCapabilityRegistry.updateSupported"
```

---

### Task 2: `App.tsx` 的 `flagsCall` 与 `recoveryRef` 实时同步能力位 + 回归测试

**Files:**
- Modify: `desktop/src/App.tsx:33` (import `parseSideCapability`)
- Modify: `desktop/src/App.tsx:1254-1285` (`flagsCall` 同步 `side_conversation` 权威值并更新 `sideCapabilityRef`)
- Modify: `desktop/src/App.tsx:3231-3249` (`recoveryRef.current` 消费 `raw("initialize", {})` 回包刷新 `sideCapabilityRef`)
- Modify: `desktop/src/App.test.tsx:8563-8595` (在 `describe("App 旁支视图")` 中补充 3 条端到端回归测试)

**Interfaces:**
- Consumes: `SideCapabilityRegistry.prototype.updateSupported(client: RpcClient, supported: boolean): boolean`, `parseSideCapability(result: unknown, scope: Scope): SideCapability` (`desktop/src/lib/sideCapability.ts`)
- Produces: 无新增导出；`flagsCall` 与 `recoveryRef.current` 实时保持 `sideCapabilityRef` 与宿主一致。

- [ ] **Step 1: 在 `desktop/src/App.test.tsx` 写入 3 条失败的端到端回归测试**

在 `desktop/src/App.test.tsx` 的 `it("closes the local side when the flag is turned off", ...)` 之后新增：

```tsx
  /**
   * 初始关闭开关（握手拿到 `side_conversation_v2` 缺失/false），在设置页打开后
   * 无需重启或重连，立刻可 `/side` 发起旁问。
   */
  it("enables /side immediately after turning side_conversation on in settings", async () => {
    state.sideSupported = false;
    state.sideConversationFlagEnabled = false;
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" || r.method === "thread/readItems",
        ),
      ).toBe(true),
    );
    reset();

    // 开启前被策略层拦截，且不发 `side/open`。
    await command("/side");
    expect(await screen.findByText("当前宿主不支持旁问")).toBeTruthy();
    expect(methods()).not.toContain("side/open");

    // 打开设置 → 实验功能 → 勾选 `side_conversation` 开关。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "实验功能" }));
    const checkbox = (await screen.findByRole("checkbox", {
      name: "side_conversation 开关",
    })) as HTMLInputElement;
    expect(checkbox.checked).toBe(false);
    fireEvent.click(checkbox);
    await waitFor(() => expect(methods()).toContain("flags/set"));
    await waitFor(() => expect(checkbox.checked).toBe(true));

    // 关掉设置弹窗，不重连直接敲 `/side`，应立即发起 `side/open` 并进入旁问。
    fireEvent.keyDown(window, { key: "Escape" });
    reset();
    await command("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitFor(() => expect(screen.getByText(/^\/side · /)).toBeTruthy());
  });

  /**
   * 关掉开关后，不仅当前旁问要退出，后续再次敲 `/side` 也必须在策略层被拦下
   * 并提示「当前宿主不支持旁问」，而不是继续发出注定 `-32601` 的 `side/open`。
   */
  it("blocks subsequent /side at the policy layer after turning side_conversation off", async () => {
    await readyWithSide();
    reset();

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "实验功能" }));
    const checkbox = (await screen.findByRole("checkbox", {
      name: "side_conversation 开关",
    })) as HTMLInputElement;
    expect(checkbox.checked).toBe(true);
    fireEvent.click(checkbox);
    await waitFor(() => expect(methods()).toContain("flags/set"));
    await waitFor(() => expect(checkbox.checked).toBe(false));

    fireEvent.keyDown(window, { key: "Escape" });
    reset();
    await command("/side");
    expect(await screen.findByText("当前宿主不支持旁问")).toBeTruthy();
    expect(methods()).not.toContain("side/open");
  });

  /**
   * 能力位回灌必须以重读 `flags/list` 得到的权威值为准，而非 `flags/set` 入参。
   * 即使 `flags/set` 传了 `enabled: true`，若宿主 `flags/list` 仍回 `enabled: false`，
   * 前端必须维持不支持。
   */
  it("trusts authoritative flags/list over flags/set params when syncing side capability", async () => {
    state.sideSupported = false;
    state.sideConversationFlagEnabled = false;
    // 桩掉 `flags/set` 使其不改 `state.sideConversationFlagEnabled`，模拟后端拒绝/硬闸。
    state.dataSources["flags/set"] = (params: unknown) => params;
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" || r.method === "thread/readItems",
        ),
      ).toBe(true),
    );
    reset();

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "实验功能" }));
    const checkbox = (await screen.findByRole("checkbox", {
      name: "side_conversation 开关",
    })) as HTMLInputElement;
    fireEvent.click(checkbox);
    await waitFor(() => expect(methods()).toContain("flags/set"));
    await waitFor(() => expect(methods()).toContain("flags/list"));

    fireEvent.keyDown(window, { key: "Escape" });
    reset();
    await command("/side");
    expect(await screen.findByText("当前宿主不支持旁问")).toBeTruthy();
    expect(methods()).not.toContain("side/open");
  });
```

- [ ] **Step 2: 运行测试确认前两条失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "enables /side immediately|blocks subsequent /side|trusts authoritative flags/list"`
Expected: `enables /side immediately...` 与 `blocks subsequent /side...` FAIL（因为 `sideCapabilityRef` 未更新）。

- [ ] **Step 3: 修改 `desktop/src/App.tsx`**

1. 第 33 行将 `import { SideCapabilityRegistry } from "./lib/sideCapability";` 改为：
   ```ts
   import { parseSideCapability, SideCapabilityRegistry } from "./lib/sideCapability";
   ```

2. 在 `flagsCall`（`desktop/src/App.tsx:1268-1281`）替换为：
   ```ts
        // 旁问开关切换时，用重读 `flags/list` 得到的权威值同步更新当前连接的能力位
        // 并触发重渲染，避免开启后仍误报「当前宿主不支持旁问」、关闭后仍发出注定
        // `-32601` 的 `side/open`。
        //
        // 只处理**本地**槽位：远端项目跑的是另一台机器的二进制，它们的开关由
        // 那台机器的 `initialize` 决定，本机拨开关不该替它改能力或清视图。
        if (
          written.name === "side_conversation" &&
          activeSlotRef.current === LOCAL_SLOT
        ) {
          const sideEnabled = read("side_conversation");
          if (sideCapabilityRef.current.updateSupported(c, sideEnabled)) {
            force((v) => v + 1);
          }
          if (!sideEnabled) {
            sideSessionRef.current.closeSide("flag");
          }
        }
   ```

3. 在 `recoveryRef.current`（`desktop/src/App.tsx:3231-3248`）改为消费 `raw("initialize", {})` 回包：
   ```ts
    recoveryRef.current = async (raw, client, slot) => {
      // raw recovery 是一条独立于常规握手的初始化路径：它同样要让「就绪」按
      // 该 client 的 epoch 走，否则恢复成功后子 agent 仍以为自己不可用。
      const epoch = handshakeEpochFor(client);
      let initialized: unknown;
      try {
        initialized = await raw("initialize", {});
        const win = subWindow.current.current();
        if (win.length > 0) await raw("thread/subscribe", { threadIds: win });
      } catch (e) {
        // 恢复失败：连接保持未就绪，等下次重连；错误照旧抛出给调用方。
        throw e;
      }
      // 只有本轮仍是最新时才宣布就绪（`handshakeEpochFor` 已保证是新一轮）。
      if (handshakeEpoch.current.get(client) === epoch) {
        const scope = isRemoteClient()
          ? (storedRemoteConfig(localStorage)?.scope ?? "control")
          : "admin";
        sideCapabilityRef.current.set(client, parseSideCapability(initialized, scope));
        force((v) => v + 1);
        const source = trace.controller.connectionFor(client, slot);
        if (source !== null) trace.controller.setConnectionReady(source, true);
      }
    };
   ```

- [ ] **Step 4: 运行定向测试与全量前端验证**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "enables /side immediately|blocks subsequent /side|trusts authoritative flags/list|closes the local side when the flag is turned off"`
Expected: PASS (4 passed)

Run: `cd desktop && npx vitest run && npx tsc --noEmit && npm run build`
Expected: 全部测试通过、类型检查无错误、构建成功。

- [ ] **Step 5: 同步项目进度文档并 Commit**

在 `docs/project-management/desktop.md` 对应位置登记本次修复条目（带代码位置与可执行命令判据），如计数有变同步 `docs/project-management/README.md`。

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx docs/project-management/desktop.md docs/project-management/README.md
git commit -m "fix(desktop): sync side capability when toggling side_conversation flag"
```
