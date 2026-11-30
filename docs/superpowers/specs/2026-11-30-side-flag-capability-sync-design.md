# 桌面端旁问开关切换实时同步能力位设计

## 1. 背景与问题

桌面端在连接 `app-server` 时，通过 `initialize` 响应里的 `capabilities.side_conversation_v2` 判断当前宿主是否支持旁问，并将结果按 `RpcClient` 对象身份存入 `SideCapabilityRegistry`（`desktop/src/lib/sideCapability.ts`）。

在开发构建（`build_kind == "dev"`）下，`side_conversation` 是一个可在运行中切换的实验开关：

- 后端的 `side_gate` 每次请求都会重读 `yi_agent_flags::is_enabled("side_conversation")`，所以在 `flags/set` 写盘后，后端立刻放行或拒绝 `side/*` RPC。
- 但前端只在常规握手（`useHandshakeRecovery.ts`、`connectionLifecycle.ts`）时写一次 `SideCapabilityRegistry`。`App.tsx` 的 `flagsCall` 在 `flags/set` 成功后会重读 `flags/list`，但只回灌 `lead_agent`，对 `side_conversation` 仅在「关闭」时调用了 `sideSessionRef.current.closeSide("flag")`，**既没有更新 `SideCapabilityRegistry` 里的 `supported`，也没有触发重渲染**。

这导致两个对称的缺陷：

1. **开启不生效**：宿主启动时 `side_conversation` 为关，前端握手拿到 `side_conversation_v2: false`。用户在「设置 → 实验功能」打开开关后，后端已经允许旁问，但前端仍持有 `supported: false`，在输入框敲 `/side` 立刻被 `sideCommands.ts` 拦截并提示「当前宿主不支持旁问」，必须重启或重连才恢复。
2. **关闭后入口仍以为支持**：宿主启动时 `side_conversation` 为开，前端拿到 `side_conversation_v2: true`。用户关闭开关后，虽然正在进行的旁问会被关掉，但 `SideCapabilityRegistry` 里的 `supported` 仍是 `true`。用户再次敲 `/side` 时前端不会在策略层拦下，而是把 `side/open` 发到后端，再得到底层的 `-32601 method not found` 错误。

此外，梳理 `initialize` 调用点时发现一处同类缺口：经中继自愈路径 `recoveryRef.current`（`desktop/src/App.tsx`）在收到 `-32010` 后会重新发送裸 `initialize`，但丢弃了响应里的 `capabilities`，未刷新 `SideCapabilityRegistry`。

## 2. 目标与非目标

### 目标

1. 在设置页切换 `side_conversation`（开启或关闭）并由后端 `flags/list` 确认新值后，立刻同步更新当前活动客户端在 `SideCapabilityRegistry` 中的 `supported` 字段并触发重渲染，无需重启或重连：
   - 开启后立刻可以 `/side` 发起旁问（不再误报「当前宿主不支持旁问」）。
   - 关闭后立刻在策略层拦截 `/side` 并提示「当前宿主不支持旁问」（不再发出注定 `-32601` 的 `side/open`），同时保留「关闭当前已打开的本地旁问」的既有行为。
2. 回灌与关闭判断一律以重读 `flags/list` 得到的**权威值**为准，而不是 `flags/set` 请求参数里的 `params.enabled`（防止宿主因构建类型硬闸、过期或校验拒绝导致前端展示虚假状态）。
3. 补齐自愈路径 `recoveryRef.current` 的 `initialize` 回包消费，刷新该 `client` 的 `SideCapabilityRegistry`（与常规握手口径一致）。
4. 仅作用于受本机 `flags/set` 影响的本地槽位（`activeSlotRef.current === LOCAL_SLOT`），不影响其他远端项目连接的能力位。

### 非目标

- **不改 Rust 后端协议**：不新增 `capabilitiesChanged` 类服务端广播通知。`flags/set` 由前端发起且已紧跟 `flags/list` 回读，足以覆盖本桌面实例的开关切换；多端并发修改同一台宿主的实验开关不是本设计目标。
- **不改 `build_kind` 硬闸**：正式构建（`release` / `nogit`）下 `side_conversation` 仍然恒关且 `flags/*` 不可用，本设计不触碰该规则。
- **不改握手窗口期的两处默认值策略**：`App.tsx` 中 `sideSupported = currentSideCap?.supported ?? true`（渲染防闪烁）与 `resolveTarget` 的 `cap?.supported ?? false`（动作 fail-closed）是有意设计，保持不变。

## 3. 设计方案

### 3.1 `SideCapabilityRegistry` 增加原位更新接口（或复用 `set`）

在 `desktop/src/lib/sideCapability.ts` 的 `SideCapabilityRegistry` 上新增：

```ts
updateSupported(client: RpcClient, supported: boolean): boolean
```

语义：
- 查找 `this.caps.get(client)`。
- 若不存在（该 client 尚未完成握手或已被替换）：返回 `false`，**不凭空写入**——避免在未握手的 client 上编造 `canControl`。
- 若已存在：
  - 若 `prev.supported === supported`，返回 `false`（无变化，调用方无需强制重渲染）。
  - 否则写入 `{ supported, canControl: prev.canControl }` 并返回 `true`（保留原有的 `canControl`，绝不覆盖 Observe/Control/Admin 权限语义）。

将这段逻辑放在 `SideCapabilityRegistry`（纯模块、零 React 依赖）而不是散落在 `App.tsx`，便于独立单测且让不变量集中在一处。

### 3.2 `App.tsx` 的 `flagsCall` 同步更新能力位

在 `desktop/src/App.tsx` 的 `flagsCall`（`method === "flags/set"` 成功后的 `.then` 分支）中：

1. 重读 `flags/list`，用同一个权威读取器 `read("side_conversation")` 取得最新布尔值 `sideEnabled`。
2. 仅当 `written.name === "side_conversation"` 且 `activeSlotRef.current === LOCAL_SLOT` 时：
   - 调用 `sideCapabilityRef.current.updateSupported(c, sideEnabled)`。注意传入的客户端是本次发出 `flags/set` 的 `c`（避免异步期间槽位切换误写到另一条连接）。
   - 若返回 `true`，调用 `force((v) => v + 1)` 触发 `App` 重渲染，使 `currentSideCap` / `sideSupported` / `composerConversation` 立即更新。
   - 若 `!sideEnabled`（注意：以权威值 `sideEnabled` 判定，而非 `written.enabled === false`），调用 `sideSessionRef.current.closeSide("flag")`，维持既有的「关开关即刻退并销毁当前本地旁问」行为。

边界情况检查：
- **老宿主 / 未声明能力位**：老宿主不认识 `flags/set`，调用会直接 reject，不会进入 `.then`；即便测试桩或未来宿主在 `flags/list` 里不含 `side_conversation`，`read("side_conversation")` 返回 `false`（fail-closed），不会误开。
- **在设置页打开开关但尚未关掉设置弹窗**：能力位已同步更新，关闭设置弹窗后直接敲 `/side` 即可生效。
- **同一连接连续开 → 关 → 开**：每次都在 `WeakMap` 上按 `c` 原位更新 `supported` 并 `force`，三次行为全部一致。
- **远端项目槽位**：`activeSlotRef.current !== LOCAL_SLOT` 时不触碰远端连接的 `SideCapabilityRegistry`，也不关闭远端旁问。

### 3.3 `App.tsx` 的 `recoveryRef.current` 自愈路径同步能力位

在 `desktop/src/App.tsx` 的 `recoveryRef.current` 中：

- 保存 `const initialized = await raw("initialize", {});` 的返回值。
- 在 `handshakeEpoch.current.get(client) === epoch` 确认本轮仍是最新后：
  - 解析 `scope`：与 `useHandshakeRecovery.ts` 保持同一口径——`isRemoteClient() ? (storedRemoteConfig(localStorage)?.scope ?? "control") : "admin"`。
  - 调用 `sideCapabilityRef.current.set(client, parseSideCapability(initialized, scope))`。
  - 调用 `force((v) => v + 1)` 让依赖 `currentSideCap` 的视图同步刷新。

这样中继背后 `app-server` 重启且开关状态变化时，手机/桌面经 `-32010` 自愈后也能拿到最新的 `side_conversation_v2`。

### 3.4 `App.test.tsx` Mock 桩对齐真实宿主语义

当前 `desktop/src/App.test.tsx` 中：
- `initialize` 只看静态 `state.sideSupported`（与 `state.sideConversationFlagEnabled` 完全解耦）。
- `flags/set` 只改 `state.sideConversationFlagEnabled`，不联动后续 `side/open`。

为避免测试假绿且不破坏既有测试：
- 保持 `state.sideSupported` 默认 `false`、`state.sideConversationFlagEnabled` 默认 `true` 的既有默认值，不改动现有用例前提。
- 新增用例时，可在用例内显式把 `state.sideSupported = false`、`state.sideConversationFlagEnabled = false` 启动（模拟「初始关闭、之后在设置页打开」），并验证：
  1. 初始敲 `/side` 提示「当前宿主不支持旁问」且未发出 `side/open`。
  2. 打开设置 → 实验功能 → 勾选 `side_conversation 开关`，触发 `flags/set` 与 `flags/list`。
  3. 不重连、不重建组件，直接敲 `/side`，成功发出 `side/open` 并进入旁问视图（显示 `/side · 只读 · /back 返回`）。
- 再补一条「开启后关闭开关 → 再次敲 `/side` 在策略层被拦」的测试：
  1. 初始 `sideSupported = true`、`sideConversationFlagEnabled = true`，打开旁问。
  2. 在设置页关闭 `side_conversation 开关`，确认当前旁问关闭并发出 `side/close`。
  3. 回到主视图后再次敲 `/side`，断言出现「当前宿主不支持旁问」且**不再发出** `side/open`。
- 再补一条「`flags/list` 权威值否决请求值」的测试：即使 `flags/set` 传了 `enabled: true`，若后端 `flags/list` 仍回 `enabled: false`（如硬闸/拒绝），前端仍保持不支持，敲 `/side` 仍提示「当前宿主不支持旁问」。

## 4. 改动清单

| 文件 | 改动 |
|---|---|
| `desktop/src/lib/sideCapability.ts` | `SideCapabilityRegistry` 新增 `updateSupported(client, supported): boolean` |
| `desktop/src/lib/sideCapability.test.ts` | 新增（或补充）`updateSupported` 单元测试：未登记返回 `false` 不写入、值不变返回 `false`、值变化原位更新并保留 `canControl` 返回 `true` |
| `desktop/src/App.tsx` | 1) `flagsCall` 中 `side_conversation` 变更后用 `flags/list` 权威值调用 `updateSupported` 并按需 `force` + 关闭旁问；2) `recoveryRef.current` 消费 `raw("initialize", {})` 回包更新 `sideCapabilityRef` |
| `desktop/src/App.test.tsx` | 补充 3 条端到端回归测试（开开关后立即可 `/side`、关开关后 `/side` 在策略层被拦且不发 `side/open`、权威值否决请求值） |
| `docs/project-management/desktop.md`（及 `docs/project-management/README.md` 若计数变化） | 按项目规范在实现 PR 中同步登记修复项与可验证判据 |

## 5. 验证标准

1. `cd desktop && npx vitest run src/lib/sideCapability.test.ts` 全绿。
2. `cd desktop && npx vitest run src/App.test.tsx` 全绿（含新增 3 条回归用例）。
3. `cd desktop && npx tsc --noEmit && npm run build` 通过。
4. `cd yi-agent-rs && just ci` 全绿（本项目未改 Rust 代码，但合并前仍按 `CLAUDE.md` 门禁确认）。
