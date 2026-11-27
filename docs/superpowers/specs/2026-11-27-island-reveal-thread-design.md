# 灵动岛点击后展开所在目录并在侧栏展示该会话

日期：2026-11-27
状态：待实现

## 1. 问题

灵动岛浮窗点击一条会话后，主窗口会切换到该会话（`selectThread`），但侧栏
（`ThreadSidebar`）完全不参与这次导航：

- 会话所在的项目目录若处于收起状态，该行根本不渲染，用户看到的是"切了会话
  但侧栏里找不到它"。
- 侧栏若已滚动到别处，行也不在视口内。
- 侧栏搜索框若在激活状态，该行被过滤掉。

结果是"点完不知道发生了什么"，尤其在看板、审批横幅这类会话区被其他视图占满
的场景。

## 2. 目标

从侧栏**外部**选中一条会话时，侧栏要把它呈现出来：

1. 清空侧栏搜索（若有）。
2. 展开该会话所在的所有折叠层。
3. 侧栏滚动到该行。
4. 该行带上"当前会话"标记。

## 3. 范围

### 3.1 触发入口（显式传入 `reveal`）

四处，都是用户从全局界面跳到某条会话：

| 入口 | 代码位置 | 说明 |
|---|---|---|
| 灵动岛点击 | 主窗口 `island://open-thread` 监听 | 本次的主诉 |
| 看板卡片跳会话 | `ProjectKanban onOpenThread` | 会话区被看板占满，侧栏最容易错位 |
| 审批横幅跳会话 | `ApprovalBanner onJump` | 全局横幅，目标可能在任意收起目录里 |
| Fork 出新会话 | `forkThread` | 已在 `refreshThreads()` 之后调用，行一定存在 |

### 3.2 明确不触发

- 冷启动恢复上次会话（缓存预填、握手选中的 `keptId`）
- 断线重连的重新选择（每次 `exited` 后握手都会重选同一会话）
- 删除后的兜底切换
- 各种重试路径（激活重试、同步重试、`stale_context` 恢复）
- 侧栏内部点击行本身（行本来就可点可见）

理由：这些都是系统行为。若挂在 `currentId` 变化上，每次重连都会把用户收拾好
的折叠布局打散。

## 4. 设计

### 4.1 触发方式：显式 opt-in，不从 `currentId` 推断

`selectThread` 的签名扩一个可选标志：

```ts
const selectThread = async (
  id: string,
  opts?: { forceResume?: boolean; recovery?: boolean; reveal?: boolean },
) => { ... }
```

四个入口传 `{ reveal: true }`。不用"`currentId` 变了就展开"的原因：重连的
重新选择、删除兜底同样会改变 `currentId`，从组件侧无法区分来源。显式标志把
"这次是用户导航"这一意图留在调用点，与仓库既有做法（`forceResume` /
`recovery` 同款）一致。

### 4.2 传递到侧栏：一次性的 `revealRequest`

`ThreadSidebar` 新增可选 prop，沿用该文件"默认值写进解构签名"的风格：

```ts
revealRequest?: { threadId: string; nonce: number } | null;
```

`nonce` 必需：再次点击同一条会话时 `threadId` 不变，没有 nonce 就不会重跑。

`App` 侧持有状态：

```ts
const [revealRequest, setRevealRequest] = useState<{ threadId: string; nonce: number } | null>(null);
```

`selectThread` 在 `opts.reveal === true` 时递增 nonce 并写入。

### 4.3 侧栏内部：两步，先展开后测量

折叠层有四个独立开关，键与极性各不相同，必须分开处理：

| 开关 | 键 | 语义 |
|---|---|---|
| `collapsed` | workspace 路径 | 在里面 = 收起 |
| `boardCollapsed`（驱动会话小节） | workspace 路径 | 在里面 = **展开** |
| `expandedGroups` | group id | 在里面 = 展开 |
| `pinnedCollapsed` | 无 | `true` = 收起 |

第一步的展开**只增不减**：只做 `delete`（从"收起"集合里摘掉）、`add`（往
"展开"集合里加入）、`set(false)`，绝不把某个开关朝着"收起"的方向写。这样
再次导航到同一目录时状态不会来回抖，也不会把用户刚展开的组框又关掉。

实现上，每个开关各用一个函数式更新（`setCollapsed(prev => ...)`），只有真的
发生变化时才返回新 Set，避免无谓重渲染。

**第一步：按会话的"主呈现位置"决定动哪几个。** 侧栏里一条会话可能出现在
多个位置，但总有一个是它的归属：

| 会话类型 | 判定 | 需要展开 |
|---|---|---|
| 置顶 | 在 `pinned` 里 | Pinned 分区 |
| 组长 | `leadId` | 无（常显，只需清搜索） |
| 驱动会话 | `driver_ref` 非空 | 所属目录 + 驱动会话小节 |
| 组成员 | 在某个 `SessionGroup.threadIds` 里 | 所属目录 + 所有包含它的组框 |
| 普通 | 以上都不是 | 所属目录 |

分支是**并列判断、取并集**，不是互斥的 if/else 链：置顶且属于某个组框的会话
在侧栏渲染两次（既有 spec 例外），必须两处都展开，否则可能出现「滚到了 Pinned
区那一条，但框里那一条仍是收起的」这种自相矛盾的状态。

组长会话判定为最高优先级：它常显在列表最顶部，不做任何展开。

驱动会话的「所属目录」由其 `cwd` 所在的 workspace 决定；组长与普通会话同理。
若会话在 `groups` 里找不到归属（例如列表尚未刷新到它），只清搜索、不展开任何
目录，滚动那一步会找不到行并静默跳过。

补充：附属根（linked child）小节不受父目录折叠影响（渲染是对顶层节点的
`children.map`，没有折叠守卫），因此只需展开会话自己所属的那个 workspace 键。

**第二步：滚动。** 展开状态提交后再测，用行与侧栏滚动容器的
`getBoundingClientRect` 差值直接写 `scrollTop`。

不用 `scrollIntoView()`：仓库已有明确先例（`useTraceScroll.ts` 注释）说明它
会顺着可滚动祖先一路卷上去，把外层主对话也带走；jsdom 里也没有这个方法。
行已完整可见时跳过，避免无意义跳动。

滚动目标取 DOM 顺序第一个 `[data-thread-row="<id>"]`。该选择器**不唯一**
（置顶且属于某组的会话会渲染两次，是既有 spec 例外并被测试锁定），第一个
是顶部 Pinned 区那一条，符合直觉。

### 4.4 高亮契约

"当前会话"样式已存在（`bg-raised text-fg`），但不适合作为断言依据。给当前行
补 `aria-current="true"`，让"该会话被展示出来"有稳定的可访问性契约，测试
不依赖 class 字符串。

### 4.5 首次挂载不触发

`revealRequest` 初值为 `null`；若为 `null` 或 `nonce` 与上次处理过的相同，
直接跳过。冷启动与重连不写这个状态，因此不会误触发展开。

### 4.6 用户状态归属

展开是**持久的**：展开后该目录保持展开，直到用户自己收起。

刻意不做"临时窥视"（展开后自动恢复原状）：用户那句需求是"需要被展开"，而
临时覆盖还要额外处理"用户点收起却被覆盖挡住"的破绽。代价是用户精心收起的
那个目录被打开一次——但打开它正是这次操作的意图。

搜索框清空同样是持久的：搜索是一次临时查询，导航到具体会话时让位是合理的。

不使用 `key` 重置侧栏（会丢掉全部折叠状态），也不引入 Context 或命令式 ref
handle（一个 prop 足够）。

## 5. 明确不做

- 不给折叠状态加持久化（现在就是内存态，本次不动）。
- 不改 Rust 侧：`island_open_thread` 已转发 `island://open-thread` 并前置
  主窗口，缺口只在渲染层。
- 不给侧栏加键盘上下行导航（另一条线）。

## 6. 验证

### 6.1 组件测试（`ThreadSidebar.test.tsx`）

每条分支一条用例：

| 用例 | 断言 |
|---|---|
| 被收起的目录里有会话 | 传入 `revealRequest` 后该行出现，目录的 caret 变成收起态的反面 |
| 驱动会话藏在默认收起的"驱动会话"小节里 | 传入后行出现（验证该 Set 的反极性被正确写入） |
| 组成员在折叠的组框里 | 传入后行出现 |
| 置顶会话且 Pinned 分区被收起 | 传入后行出现 |
| 搜索框激活且过滤掉了目标 | 传入后搜索被清空、行出现 |
| 目标行已可见 | 滚动位置不变 |
| `revealRequest` 为 `null` / 同 nonce | 不改变任何折叠状态 |
| 当前行标记 | 该行带 `aria-current` |

滚动断言需要给测试环境补 `getBoundingClientRect` 的打桩（jsdom 全零矩形），
沿用 `App.test.tsx` 里已有的 `stubRect` 思路。

### 6.2 应用测试（`App.test.tsx`）

- 新增 Tauri 事件模块的 mock（该文件目前没有 mock `@tauri-apps/api/event`，
  这是本次要新增的测试基建），沿用 `tauriTransport.test.ts` 的"捕获监听器、
  用例手动触发"写法。
- 用例：先收起含目标会话的目录 → 触发 `island://open-thread` → 该行出现并
  带 `aria-current`。
- 用例：看板卡片跳会话同样触发展开。
- 用例：冷启动缓存预填**不**触发展开（防止把系统行为误当导航）。

### 6.3 手工验收

- 桌面端收起某目录 → 灵动岛点该目录下的会话 → 目录展开、行滚到可见并高亮、
  主窗口前置。
- 同样路径在目录已展开时：只有滚动与高亮，不额外改折叠状态。
- 断线重连一次，确认折叠布局保持原样。

## 7. 风险

| 风险 | 处置 |
|---|---|
| `[data-thread-row]` 不唯一 | 取 DOM 顺序第一个（Pinned 区那条） |
| Fork 后行可能下一帧才进列表 | `forkThread` 已 `await refreshThreads()`；找不到行时静默跳过，不报错 |
| 手机端选中即关抽屉 | 展开与滚动仍写进侧栏状态，重开抽屉落在该行 |
| 滚动容器目前没有 ref | 本次补一个 ref 挂在侧栏滚动容器上 |

## 8. 文档义务

- `docs/project-management/desktop.md`：灵动岛点击契约那条补"展开目录 + 滚动
  + 高亮"；`## Features` 下新增一条 feature 行，带可验证判据（代码位置）。
- `docs/project-management/README.md`：desktop 行的计数 `148 / 172` →
  `149 / 173`。
- `docs/bug-list.md`：新增一条已修复条目，写清症状（岛点击后侧栏看不到会话）
  与根因（`selectThread` 不触碰侧栏折叠状态）。

## 9. 完成判据

每条都能用命令或代码位置核验：

- 四个入口都显式传了 `reveal`：`grep -n "reveal: true" desktop/src/App.tsx`
  命中 4 处。
- 系统行为不传：`useHandshakeRecovery.ts` 里零命中 `reveal: true`。
- 侧栏新增分支的行为由 `npx vitest run src/components/ThreadSidebar.test.tsx`
  覆盖，至少 8 条新用例通过。
- 端到端接线由 `npx vitest run src/App.test.tsx` 覆盖，含
  `island://open-thread` 触发与冷启动不触发两条。
- `cd desktop && npm test` 全绿；`cd desktop && npx tsc --noEmit` 无错。
