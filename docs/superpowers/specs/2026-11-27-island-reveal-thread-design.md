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

`selectThread` 在 `opts.reveal === true` 时（与 `sess.setCurrentId(id)` 同位置）递增 nonce 并写入。若后续命中远端 `drop` 分支，侧栏找不到该行时会静默跳过，不报错。

### 4.3 侧栏内部：两阶段，先展开后测量

折叠层有四个独立开关，键与极性各不相同，必须分开处理：

| 开关 | 键 | 语义 |
|---|---|---|
| `collapsed` | workspace 路径 | 在里面 = 收起 |
| `boardCollapsed`（驱动会话小节） | workspace 路径 | 在里面 = **展开** |
| `expandedGroups` | group id | 在里面 = 展开 |
| `pinnedCollapsed` | 无 | `true` = 收起 |

展开**只增不减**：只做 `delete`（从"收起"集合里摘掉）、`add`（往"展开"集合里加入）、`set(false)`，绝不把某个开关朝着"收起"的方向写。这样再次导航到同一目录时状态不会来回抖，也不会把用户刚展开的组框又关掉。

实现上，每个开关各用一个函数式更新（`setCollapsed(prev => ...)`），只有真的发生变化时才返回新 Set，避免无谓重渲染。

**两阶段状态机（避免"已展开时永不滚动"或"刚展开时找不到行"）：**

- **阶段 1（`useEffect` 监听 `revealRequest`）**：用 `lastHandledNonceRef` 去重；对新 nonce 执行三件事：
  1. **清干扰态**：清空搜索 `query`、清空多选 `selected` 与 `selectionAnchor`（避免旧多选的 `ring-line-strong` 与底部多选栏盖过当前行高亮）、关闭打开中的右键/新建菜单（`menu` / `newMenuOpen`）、退出行内重命名（`editingId = null`，避免旧输入框残留并卡住后续点击守卫）。
  2. **按渲染规则展开折叠层**（见下表）。
  3. **登记待滚动状态**：写入独立 state `pendingScroll: { threadId: string; nonce: number } | null`。即使四个折叠态均未变化（目录原本就已展开），`pendingScroll` 的状态更新仍保证触发一次 commit，确保阶段 2 必然执行。
- **阶段 2（`useLayoutEffect` 监听 `[pendingScroll, collapsed, boardCollapsed, expandedGroups, pinnedCollapsed, query, groups]`）**：当 `pendingScroll` 非空时，在已完成 commit 的 DOM 中查找目标行并滚动，然后把 `pendingScroll` 置回 `null`。

**阶段 1 的展开判定（与渲染规则完全同构）：**

先判组长（`threadId === leadId`）：组长行常显在列表最顶部，不做任何折叠展开，直接进入清干扰态与滚动。

其余会话按以下四条独立条件并列判定（不互斥，避免置顶驱动会话或置顶普通会话误展开它们并不渲染的小节/目录）：

| 条件 | 需要展开 |
|---|---|
| 在 `pinned` 里（`inPinned`） | `pinnedCollapsed = false` |
| 属于至少一个组框（复用 `groupsForThread(id)`） | 每个组框所属 workspace 从 `collapsed` 移除 + 对应 group id 加入 `expandedGroups` |
| `!inPinned && thread.driver_ref` | 所属 workspace 从 `collapsed` 移除 + 加入 `boardCollapsed` |
| `!inPinned && !thread.driver_ref` 且不在任何组框里 | 所属 workspace 从 `collapsed` 移除 |

说明：
- 置顶且属于某个组框的会话在侧栏渲染两次（既有 spec 例外），前两条同时命中，两处都会展开，避免出现「滚到了 Pinned 区那一条，但框里那一条仍是收起的」矛盾状态。
- 置顶的驱动会话只在 Pinned 区渲染（`renderDriverThreads` 过滤 `!t.pinned`），只命中第 1 条，不会无意义地展开"驱动会话"小节。
- 会话的「所属 workspace」按 `groups` 中包含该 `thread_id` 的 `WorkspaceGroup.workspace`（复用已有的 `workspaceOfThread`）确定，而非读 `t.cwd`（驱动会话的 `cwd` 可能是 worktree 路径）。若会话在 `groups` 与 `pinned` 里都找不到归属（例如列表尚未刷新到它），只清干扰态、不展开任何目录，阶段 2 找不到行时静默跳过。
- 附属根（linked child）小节不受父目录折叠影响（渲染是对顶层节点的 `children.map`，没有折叠守卫），因此只需展开会话自己所属的那个 workspace 键。

**阶段 2 的行定位与滚动计算：**

- **行定位**：在侧栏滚动容器内遍历 `querySelectorAll("[data-thread-row]")`，用 `el.getAttribute("data-thread-row") === threadId` 取 DOM 顺序第一个匹配节点（不用模板字符串拼接 `[data-thread-row="${id}"]`，避免特殊字符抛 `DOMException` 且不依赖 jsdom 的 `CSS.escape`）。该属性在「置顶且属于某组」时不唯一，第一个是顶部 Pinned 区那一条，符合直觉。
- **滚动计算**：用行与侧栏滚动容器的 `getBoundingClientRect` 差值直接写 `container.scrollTop`：
  - 若容器尚未排版或处于隐藏状态（`boxRect.height === 0`，如手机端收起的抽屉或未打桩的 jsdom）：直接跳过并清空 `pendingScroll`，不做无意义的 `scrollTop` 写入。
  - 若行顶高于容器顶（`rowRect.top < boxRect.top`），或行高大于容器可见高度（`rowRect.height >= boxRect.height`）：`container.scrollTop += rowRect.top - boxRect.top`（对齐顶部）。
  - 否则若行底低于容器底（`rowRect.bottom > boxRect.bottom`）：`container.scrollTop += rowRect.bottom - boxRect.bottom`（对齐底部）。
  - 否则行已完整可见：跳过，避免无意义跳动。
- 不用 `scrollIntoView()`：仓库已有明确先例（`useTraceScroll.ts` 注释）说明它会顺着可滚动祖先一路卷上去，把外层主对话也带走；jsdom 里也没有这个方法。

### 4.4 高亮契约

"当前会话"样式已存在（`bg-raised text-fg`），但不适合作为断言依据。在 `renderThread` 与 `renderLeadRow` 两处渲染函数都补 `aria-current={active ? "true" : undefined}`（与 `ProcessRail` / `SubagentRail` 的 `"true"` 约定一致，区分看板行的 `aria-current="page"`），让"该会话被展示出来"有稳定的可访问性契约，测试不依赖 class 字符串。

注：置顶且在组框里的会话渲染两行，两行都会带 `aria-current="true"`；断言时按行定位检查，不假设全文唯一。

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
  主窗口，缺口只在渲染层（主窗口被最小化时是否还原属既有窗口前置行为，不在本次范围内）。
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
| 目标行在已展开目录中但在视口外 | 即使无折叠态变化，阶段 2 仍触发滚动 |
| 多选态激活时触发 `revealRequest` | 多选被清空，目标行高亮不受旧多选干扰 |
| `revealRequest` 为 `null` / 同 nonce | 不改变任何折叠状态 |
| 组长行 / 未知 `threadId` 触发 `revealRequest` | 不报错、不误展开无关折叠目录 |
| 当前行标记 | 普通行与组长行均带 `aria-current="true"` |

滚动断言需要给测试环境补 `getBoundingClientRect` 的打桩（jsdom 全零矩形），
沿用 `App.test.tsx` 里已有的 `stubRect` 思路。

### 6.2 应用测试（`App.test.tsx`）

- 新增 Tauri 事件模块的 mock（该文件目前没有 mock `@tauri-apps/api/event`，
  这是本次要新增的测试基建），沿用 `tauriTransport.test.ts` 的"捕获监听器、
  用例手动触发"写法。
- 用例：先收起含目标会话的目录 → 触发 `island://open-thread` → 该行出现并
  带 `aria-current="true"`（旧行移除 `aria-current`）。
- 用例：断线重连（`exited` → 新客户端建连并完成握手重放）**不**触发展开（防止把系统行为误当导航）。
- 其余三个入口（看板卡片、审批横幅、fork）均复用同一个 `selectThread(id, { reveal: true })`，由完成判据的静态检查确认四处齐全。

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
- `docs/project-management/README.md`：按 `desktop.md` 实测条目校准 desktop 计数（`155 / 183` → `156 / 184`，原表停留在 `148 / 172`），并追加本 spec（及后续 plan）链接。
- `docs/bug-list.md`：新增一条已修复条目，写清症状（岛点击后侧栏看不到会话）
  与根因（`selectThread` 不触碰侧栏折叠状态）。

## 9. 完成判据

每条都能用命令或代码位置核验：

- 四个入口都显式传了 `reveal`：`grep -n "reveal: true" desktop/src/App.tsx`
  命中 4 处。
- 系统行为不传：`useHandshakeRecovery.ts` 里零命中 `reveal: true`。
- 侧栏新增分支的行为由 `npx vitest run src/components/ThreadSidebar.test.tsx`
  覆盖，至少 10 条展开/边界新用例 + 滚动与 `aria-current` 用例全部通过。
- 端到端接线由 `npx vitest run src/App.test.tsx` 覆盖，含
  `island://open-thread` 触发与断线重连不触发两条。
- `cd desktop && npm test` 全绿；`cd desktop && npx tsc --noEmit` 无错。
