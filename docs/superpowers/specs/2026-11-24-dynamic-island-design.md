# 灵动岛：macOS 系统浮窗设计

**日期**：2026-11-24
**状态**：待评审
**范围**：新增一个 dev-only 的 macOS 系统级浮窗，常驻屏幕上方居中，报告「正在进行 / 等审批 / 已完成待关注」的会话。作为「实验功能」里的一项 flag 控制。

---

## 1. 需求与已拍板的决策

用户在 2026-11-24 逐项拍板，以下八条是设计的前提，不再讨论：

| # | 决策点 | 结论 |
|---|---|---|
| 1 | 形态 | macOS 系统级浮窗，常驻屏幕上方居中，与主窗口标题栏不重叠 |
| 2 | 空闲态 | 完全隐藏（不显示细条、不显示圆点） |
| 3 | 完成提示 | 不自动消失，直到用户处理 |
| 4 | 多条完成 | 平铺列表，最多 3 条，其余折叠成「还有 N 个」 |
| 5 | 完成 + 运行并存 | 上下两段：完成在上、运行中的折叠成一行在下 |
| 6 | 运行中那行 | 单行内轮播（走马灯），悬停暂停 |
| 7 | 完成时的额外打扰 | 无。只有岛本身变化，不加声音、不加闪烁 |
| 8 | 远端项目 | 不管。只反映本机会话 |

另外两条由用户在评审中明确：

- 关闭方式：**只靠实验开关开合**，岛上不放关闭按钮。
- 本次设计**只管本机会话**。

---

## 2. 目标形态

```
空闲                                    （完全隐藏）

只有运行中
┌─────────────────────────────────────┐
│ ○ 3 个运行中 · 重构登录模块           │  ← 每 4 秒换一条，悬停暂停
└─────────────────────────────────────┘

只有已完成待关注
┌─────────────────────────────────────┐
│ ✓ 重构登录模块              3 分钟前 │
│ ✗ 打包脚本失败              8 分钟前 │
│ 还有 2 个 ›                          │
└─────────────────────────────────────┘

有等审批的（与已完成同列表，等审批在上）
┌─────────────────────────────────────┐
│ ⏸ 部署到预发环境              待审批 │
│ ✓ 重构登录模块              3 分钟前 │
│ 还有 2 个 ›                          │
└─────────────────────────────────────┘

三者并存
┌─────────────────────────────────────┐
│ ⏸ 部署到预发环境              待审批 │
│ ✓ 重构登录模块              3 分钟前 │
│ ✗ 打包脚本失败              8 分钟前 │
│ 还有 2 个 ›                          │
│ ○ 2 个运行中 · 修复侧栏滚动           │
└─────────────────────────────────────┘
```

等审批行为什么排在最上面：它卡得最久（按 `awaitingSince` 升序）。它与已完成行同
属「符号 + 标题 + 右侧文字」的形态，右侧固定写「待审批」而不是等待时长；两者同色，
只靠图标与右侧文字区分，不做颜色强调。

> **历史**：这一段原先只画「运行中 / 已完成待关注」两种，等审批完全不出现。
> 2026-11-26 起等审批成为第三类条目，见
> [等审批显示设计](./2026-11-26-island-awaiting-approval-design.md)。

---

## 3. 架构

### 3.1 为什么是第二个窗口，而不是主窗口里的一层浮层

主窗口是普通窗口（`tauri.conf.json:13-25`，无 `transparent`、无 `decorations:false`、无 always-on-top）。在它内部做 `position: fixed` 只能浮在**自己这个窗口**里，用户切到别的 app 就看不见了。需求是「系统浮窗」，必须是独立的 OS 窗口。

项目已有第二窗口的先例：插件视图走 `WebviewWindowBuilder`（`desktop/src-tauri/src/plugin_host/host.rs:445-456`）。同一套机制复用，不是新能力。

### 3.2 两个窗口的分工

```
┌────────────────────┐                  ┌──────────────────────┐
│ 主窗口 "main"       │                  │ 浮窗 "dynamic-island" │
│                    │                  │                      │
│ ThreadStore        │   ── 快照 ──▶    │  纯渲染              │
│ （唯一数据源）      │   事件推送        │  点击 → 回传意图      │
│ 会话状态/水位/审批   │                  │                      │
└────────────────────┘                  └──────────────────────┘
```

**关键取舍：浮窗不连后台，只做一个哑终端。**

理由有三条，任何一条单独成立就足够：

1. **写操作会重复**。打开会话要上报已读（`thread/markRead`）。两个窗口各自连后台，同一件事做两遍，已读水位会被推两次。用户看的是「一个岛」。
2. **数据源唯一**。主窗口已经有完整的 `ThreadStore`（`desktop/src/lib/threadStore.ts:77`），每轮渲染折叠成 `statuses` / `unread` 两张 Map（`desktop/src/App.tsx:3102-3115`）。再造一份必然漂移。
3. **远端隔离**。`ThreadStore` 按裸 `thread_id` 索引，远端项目的 id 不保证唯一。浮窗如果自己订阅，无法判断某条事件属于哪个槽位。

所以浮窗从主窗口接收一个已经算好的**显示模型**，只做渲染与回传。

### 3.3 为什么天然能收到事件

Tauri 的 `emit` 是应用级广播（`desktop/src-tauri/src/bridge.rs:1490,1493`），不是只发给主窗口。新窗口创建后自动在同一条事件流上，无需额外订阅机制。

但**显示模型由主窗口计算**，所以浮窗只监听一个专门的、只发给它的事件（`emit_to` + `EventTarget::AnyLabel`），而不是直接消费 `app-server://message/*`。

这样浮窗的实现与后台协议完全解耦：将来后台协议改了，浮窗不用动。

---

## 4. 显示模型的判定逻辑

### 4.1 输入

全部来自现有 `ThreadStore`。2026-11-26 起新增一个**派生字段** `awaitingSince`
（由 `ThreadStore` 在收到审批请求时记录本地时刻），其余字段零改动：

| 字段 | 来源 | 用途 |
|---|---|---|
| `status` | `ThreadView.status`（`threadStore.ts:9`） | 区分 running / idle / awaiting_approval |
| `unread` | `ThreadView.unread`（`threadStore.ts:19`） | 「完成且用户没看」 |
| `lastStatus` | `ThreadView.session.lastStatus` | 区分完成 / 失败 / 中断 |
| `title` | `ThreadSummary.title`（`protocol.ts:125`） | 列表标题 |
| `approval` | `ThreadView.approval`（`threadStore.ts:24`） | 有审批在等 = 要你处理 |
| `awaitingSince` | `ThreadView.awaitingSince`（`threadStore.ts:35`） | 等审批的判据与排序键 |

**标题不在 ThreadStore 里**，在 `sess.groups` / `sess.pinned` 的 `ThreadSummary` 上。显示模型计算时必须两份都查，否则刚改名的会话会显示旧标题。

### 4.2 三类条目的判据

显示模型由**三类互斥**条目组成：运行中、等审批、已完成（待关注）。实现见
`desktop/src/lib/island/model.ts` 的 `buildIslandModel`。

```ts
// 等审批：以收到的审批请求为准（awaitingSince !== null），
//        且不受「是不是当前会话」影响。最先判定并吸收该会话（命中即 continue）。
if (input.awaitingSince !== null) {
  awaiting.push({ threadId: input.threadId, title: input.title, awaitingSince: input.awaitingSince });
  continue;                       // 互斥由这一步保证
}

// 运行中：严格 running。走到这里的一定不在等审批。
if (input.status === "running") {
  running.push({ threadId: input.threadId, title: input.title });
}

// 已完成（待关注）：完成且未读，且不是当前正在看的会话。
// 走到这里的一定不在等审批（上面已 continue）。
if (input.unread && input.threadId !== currentId) {
  finished.push(/* ... */);
}
```

三条判据互斥，**由 `continue` 保证而非事后删重**：`awaiting` 最先判定、命中即
跳出本轮，后两类因此天然拿不到已在等审批的会话（`model.ts:89`、`:97`、`:101`）。
注意 `running` 与 `finished` 之间**不是** `else` 关系——一条会话可以既在跑又刚
完成一轮，两者按各自判据独立判定（真实代码即如此）。

**判据取 `awaitingSince` 而不是 `status === "awaiting_approval"`**。状态帧与
审批请求是两个来源，状态可能先到——那一刻点进去还没有审批框。以请求为准才能
保证「岛上说有事、点进去就真有事」（`awaitingSince` 的维护见
[等审批设计](./2026-11-26-island-awaiting-approval-design.md) §7.1：与
`approval` 同生共死，三条退出路径一起清除）。

**等审批不受「当前会话」限制**：用户正在看这个会话，但它卡在审批上，仍然要提醒。
这一条与已完成相反，是刻意的（决策 7）。

**已完成（待关注）的两条限定**：必须未读，且不是当前正在看的会话。与侧栏未读点
同判据（`App.tsx:3197-3199`，`v.unread && t.thread_id !== sess.currentId`），刻意的
——两处语义必须一致，否则用户会看到「侧栏有蓝点但岛上没有」。当前会话跑完不算
待关注：用户正看着，提醒没有意义，这是 `store.select()` 自动清未读的直接结果。

**等审批与侧栏徽标刻意不同**：徽标对 `running` 与 `awaiting_approval` 都显示
（`StatusBadge` 仅在 `idle` 时返回 null，`ThreadSidebar.tsx:90-91`），但侧栏底部的
「N 个会话运行中」读数只算严格 `running`（`runningSessions.ts:12`）、等审批完全
不计。岛把等审批升为独立条目，理由是它不是「在干活」而是「要你处理」。三处语义
不同是有意为之，不要为了「统一」去改其中一处。

> **历史**：`awaiting_approval` 曾经被判为「不算在跑、因此既不进运行中也不进
> 待关注」——即完全不显示。2026-11-26 起改为第三类条目，理由与完整判据见
> [等审批显示设计](./2026-11-26-island-awaiting-approval-design.md)。

### 4.3 排序与截断

- **等审批**按 `awaitingSince` **升序**——卡得最久的在最上面。同值按 `threadId`
  稳定排序，保证同一状态永远产出同一顺序（`model.ts:112`）。
- **已完成**按 `completedAt` 倒序（最近的在上，`model.ts:124`）。
- 两者**共用** `ISLAND_MAX_FINISHED = 3` 的额度：等审批先占位，剩余额度给已完成
  （`model.ts:127-131`）。超出部分合并成「还有 N 个」，N 是两类超出量的**合计**。
- **运行中**按会话 id 稳定排序后轮播（不能按状态变化重排，否则轮播顺序会跳）。

配额优先级的后果要明确：等审批满 3 条时，已完成一条都不显示，只剩「还有 N 个」。
这是「审批永远不被挤掉、只可能挤掉已完成」的直接结果，不是缺陷。

**等审批的排序键是本地收到的时刻**，不是服务端创建时刻。应用重启或断线重连后
服务端会重推仍在等待的审批，前端当成刚开始等，排序可能重排一次。不影响正确性
（该显示的照样显示），只是先后顺序可能与真实等待时长不符。要让排序跨重启准确，
需要协议里带上审批创建时刻——跨 Rust/协议/前端三层的改动，明确不做。

### 4.4 刻意不做的事

- **不报进度百分比**。现有数据没有可用进度，造一个只会是假的。
- **不报 token / 耗时**。同上。
- **不越过「已读」去猜用户看没看**。水位是服务端权威，不本地猜测。

---

## 5. 交互

| 动作 | 结果 |
|---|---|
| 点一条已完成 | 打开该会话 + 主窗口提到最前 + 该条从岛消失 |
| 点一条等审批 | 打开该会话（那里有审批框可操作）+ 主窗口提到最前；该条在审批被处理前仍然保留 |
| 点运行中那一行 | 打开此刻正显示的那条 + 主窗口提到最前 |
| 鼠标悬停在运行中那一行 | 轮播暂停，移开继续 |
| 全部处理完，仍有运行中 | 回落成单行走马灯（岛变矮、恢复胶囊圆角） |
| 全部处理完，无运行中 | 整个窗口隐藏 |

「消失」的语义是**从显示模型移除**，不是本地标记。完成项再次出现的前提是那个会话
又跑完了一轮（水位推进）；等审批项则在 `approval` 被处理或状态帧离开
`awaiting_approval` 时消失（`awaitingSince` 与 `approval` 同生共死）。

**主窗口提到最前**：现成的 `reveal_main_window`（`desktop/src-tauri/src/window.rs:143-161`）。不复用会得到「切了会话但窗口在别的 app 后面」的坏体验。

---

## 6. 窗口技术规格

### 6.1 窗口属性

| 属性 | 值 | 理由 |
|---|---|---|
| label | `dynamic-island` | capability 按 label 授权 |
| `transparent` | `true` | 胶囊外必须是真透明，否则是一块灰矩形 |
| `decorations` | `false` | 不要标题栏与边框 |
| `alwaysOnTop` | `true` | 浮在其它 app 之上 |
| `skipTaskbar` | `true` | 不占 Dock / 任务栏 |
| `focusable` | `false` | 点击不夺走用户当前输入焦点 |
| `acceptFirstMouse` | `true` | 不夺焦点的窗口默认会**吞掉第一次点击**（系统用它来激活窗口）。不设这条，用户点标题要点两下 |
| `shadow` | `false` | 系统阴影会画出圆角矩形的边，破坏胶囊形状 |
| `visibleOnAllWorkspaces` | `true` | 切 Space 时岛不消失 |
| `resizable` | `false` | 尺寸由前端按内容设定 |

以上属性在当前 Tauri 版本（2.11.6）全部支持，已逐个核实：
`transparent` / `always_on_top` / `skip_taskbar` / `focusable` / `accept_first_mouse` / `shadow` / `visible_on_all_workspaces` / `decorations` 均在 `WindowConfig`（`tauri-utils-2.9.3/src/config.rs:1917-2120`）与 `WebviewWindowBuilder`（`tauri-2.11.6/src/webview/webview_window.rs:899`）上。

### 6.2 位置

屏幕上方居中，与主窗口无关：

```
x = (屏幕宽 - 窗口宽) / 2
y = 屏幕顶 + 安全间距
```

用 `window.current_monitor()` 取屏幕尺寸，不用主窗口的坐标——主窗口可能被用户拖到任何地方，甚至另一块屏幕上。岛固定在「主显示器」。

### 6.3 尺寸随内容伸缩

窗口尺寸严格贴着胶囊本身，不是一个大透明窗口里放一个小胶囊。

**为什么必须这样**：一个永远置顶的大透明窗口会让下面所有窗口的点击失效（透明区域也会吃掉点击），等于把屏幕顶部锁死。尺寸贴内容 + `set_ignore_cursor_events` 一起，才能做到「只有胶囊那一小块响应」。

尺寸变化由前端测量 DOM 后通过 IPC 调 `set_size` + `set_position` 居中，带过渡动画。窗口尺寸变化本身不做动画（macOS 上会抖），只动画内容。

> **2026-11-25 修正**：宽度不再是内容宽度，改为固定 472px（见
> [走马灯翻页与固定宽度设计](./2026-11-25-island-marquee-paging-design.md) §3）。
> 本节「避免大透明窗口吃掉点击」的理由依然成立，只是改为施加在**高度**与横向
> 对齐上：高度仍严格贴内容，宽度对齐到胶囊边界。

### 6.4 鼠标穿透

**这一条需要纠正评审时的说法。** 我此前说「平时不挡鼠标、悬停才接管」，实际 API 语义要更精确：

`set_ignore_cursor_events(true)` 是**整窗忽略**，即整个窗口都不接收鼠标事件，包括悬停——开启后前端收不到 `mouseenter`，也就无从判断「鼠标移到岛上了」。

正确做法是两级：

1. 窗口尺寸始终贴着胶囊（6.3），所以「窗口范围」几乎等于「胶囊范围」，不存在大面积的无效遮挡。
2. `set_ignore_cursor_events(false)` 常开，让胶囊可点击。**不做**动态切换。

代价与取舍：胶囊本身会挡住它覆盖的那一小块（宽约 300px、高约 28-80px）。这与评审时「平时不挡鼠标」的字面承诺有偏差，但那个承诺在「仅靠悬停触发切换」的方案下技术上做不到。

补偿措施：位置选屏幕上方居中，这个位置在任何常规 app 里都是标题栏空白区，用户极少需要点那里。若将来确实冲突，再引入「胶囊区域外扩一圈透明边距 + 监听光标位置动态切换 ignore」——那是后续优化，不在本设计范围。

### 6.5 macOS 私有 API 前置条件

透明窗口在 macOS 上需要 `macOSPrivateApi: true`：

```json
"app": { "macOSPrivateApi": true }
```

代价说清楚：这让包**无法上架 Mac App Store**。当前分发方式是独立分发（`bundle.targets: ["app"]`），无实际影响。若将来要上架，这条需要重新设计（改成不透明窗口 + 系统圆角）。

### 6.6 Capability

浮窗必须有**最小权限**。参照插件窗口的原则（`host.rs:426-427`：前端能挑 label 就能绕过 capability），label 由 Rust 硬编码。

新增 `capabilities/dynamic-island.json`，只授权岛真正需要的：

```json
{
  "identifier": "dynamic-island",
  "windows": ["dynamic-island"],
  "permissions": [
    "core:event:default",
    "allow-island-open-thread",
    "allow-island-resize"
  ]
}
```

`island_report` **不在**这里，它只授权给 `main`（见 §7）。浮窗拿不到上报名额，也就无法伪造模型。

**不授权** `rpc`、`remote_*`、`runtime_*`、`plugin_*` 等任何主窗口拥有的业务命令。浮窗拿不到后台连接能力，这是「哑终端」约束的机械保证，而不是靠代码自觉。

---

## 7. 需要新增的 IPC 与事件

三个命令由 Rust 侧新写，均以 `island_` 前缀命名，明确归属：

| 命令 | 调用方 | 作用 | 授权窗口 |
|---|---|---|---|
| `island_report` | 主窗口 → Rust | 主窗口把显示模型交给 Rust | 只允许 `main` |
| `island_open_thread` | 浮窗 → Rust → 主窗口 | 浮窗请求打开某会话 | 只允许 `dynamic-island` |
| `island_resize` | 浮窗 → Rust | 浮窗报告新尺寸，Rust 设窗口大小并居中 | 只允许 `dynamic-island` |

另有一个事件（不是命令，不走 ACL）：

| 事件 | 方向 | 作用 |
|---|---|---|
| `island://model` | Rust → 浮窗 | Rust 把模型推给浮窗，由 `emit_to` 定向发送 |

### 7.1 为什么不让浮窗直接调主窗口

Tauri 没有窗口间直接调用的通道。走 Rust 中转是唯一路径，而且这正好是**权限收口点**：Rust 可以校验「这条 thread_id 是否真的存在于当前模型」，防止浮窗发来伪造的 id。

### 7.2 `island_report` 的载荷

```ts
type IslandModel = {
  // 取值为空数组时浮窗自行隐藏窗口
  running: Array<{ threadId: string; title: string }>;
  finished: Array<{
    threadId: string;
    title: string;
    outcome: "completed" | "failed" | "interrupted";
    completedAt: number;
  }>;
  finishedOverflow: number; // 「还有 N 个」
};
```

刻意用**扁平的、已经算好的字符串**，不传原始 `ThreadView`。原因：浮窗不该知道业务细节，传原始对象会让它慢慢长出业务判断，最终两份逻辑打架。

### 7.3 发送时机与去抖

主窗口在每次 `force` 重渲染后比较模型是否变化，变了才发。

**必须做浅比较**：`force` 是每次通知都会触发的 tick（`useNotificationRouter.ts:331-332`），流式输出期间每秒可能几十次。不做去抖会让浮窗每秒重排几十次。

比较粒度：长度 + 每条 id/title/outcome/completedAt。不做深比较（没必要，结构就三层）。

---

## 8. 浮窗前端

### 8.1 独立入口

浮窗需要自己的一份 HTML 入口，不能复用 `index.html`（那会加载整个 App）：

```
desktop/index.html          ← 主窗口
desktop/island.html         ← 浮窗，只有 <div id="root">
desktop/src/island.tsx      ← 浮窗入口，只渲染 <DynamicIsland/>
```

Rust 侧用 `WebviewUrl::App("island.html")` 加载。Vite 默认对 `index.html` 单入口打包，需要加 `build.rollupOptions.input` 把 `island.html` 也纳入（`vite.config.ts`）。

`island.html` 必须**不带**主题预加载脚本里的主窗口逻辑，但**要**同样读取 `localStorage` 的主题值——否则浮窗会是亮的，主窗口是暗的。

### 8.2 组件结构

```
DynamicIsland          // 根，接收模型、决定整体高度
├── FinishedList       // 最多 3 条 + 「还有 N 个」
│   └── FinishedRow    // 可点击，含标题、时间、结果图标
└── RunningMarquee     // 单行轮播
```

每个组件单一职责，可独立测试：

- `FinishedList`：输入 `finished[]`，输出点击回调。不含任何状态判断。
- `RunningMarquee`：输入 `running[]`，自己管轮播定时器与悬停暂停。轮播是纯展示逻辑，不该污染父组件。
- `DynamicIsland`：输入整个模型，负责「空闲则隐藏」与高度过渡。

### 8.3 纯函数优先

时间格式化（「3 分钟前」）与轮播索引推进都抽成纯函数，放 `desktop/src/lib/island/`，可独立单测。

参照现有做法：`desktop/src/lib/runningSessions.ts` 就是把判据与文案放一起，避免两者失配。同理，`「N 个运行中」`的文案与计数逻辑必须同处一个文件。

### 8.4 视觉约定

- 胶囊形状：`rounded-full`（单行）或 `rounded-2xl`（多行），背景用语义 token `bg-panel` + `border-line-strong`，与主窗口一致。
- 字号只用 `text-xs` / `text-sm`，自动跟随现有字号缩放机制（`index.css:151-165`）。
- 动效必须 `motion-safe:` 前缀，遵守「减少动态效果」；参照 `CacheNotice.tsx:45` 与 `RollingNumber.tsx:28-31`。
- 结果图标：完成 ✓、失败 ✗、中断 ⊘，颜色沿用侧栏映射（`ThreadSidebar.tsx:36-39`）。
- 运行中指示器：与侧栏同款的 12px 旋转圆环（`size-3 rounded-full border-2 border-line-strong border-t-fg`），旋转走 `useSpinPhase`（WAAPI，相位锚定墙钟）；`prefers-reduced-motion` 时静止保留。见 [运行中指示器设计](./2026-11-25-island-spinner-design.md)。

### 8.5 浮窗主键与背景

浮窗页面必须把 `html` / `body` 背景设为 `transparent`，否则透明窗口里会有一块不透明的页面底色。这是透明窗口最常见的坑：窗口透明了，页面不透明，等于白做。

---

## 9. 开关

复用现有 flag 机制，不改任何判定链：

```rust
// yi-agent-rs/crates/yi-agent-flags/src/registry.rs
pub const DYNAMIC_ISLAND_FLAG: &str = "dynamic_island";

FlagDef {
    name: DYNAMIC_ISLAND_FLAG,
    summary: "灵动岛：屏幕上方常驻浮窗，报告进行中与已完成的任务",
    owner: "yichen",
    expires_on: "2027-06-30",
    default: false,
}
```

配套测试照 `registry.rs:101-114` 的形状写一条。

**前端消费**：照 `lead_agent` 的路径（`useHandshakeRecovery.ts:165-174`）在握手时读一次，存进 App state。`null` 表示未知，此时不创建浮窗（fail-closed）。

**开关生效时机**：改完后**立即生效**——开则建窗口，关则销毁窗口。参照 `remote_ssh` 的处理（`App.tsx:1052-1063` 在 `flags/set` 成功后做清理）。不要求用户重启。

**已知局限（继承既有行为，不新增）**：flag 没有推送机制，别的进程改了开关，前端要等下一次重连才知道（`App.tsx:1002-1008` 的注释）。本设计不改变这一点。

---

## 10. Rust 侧模块

新增 `desktop/src-tauri/src/island.rs`，职责单一：

| 函数 | 作用 |
|---|---|
| `ensure_window(app, model)` | 开/关窗口，按模型决定显示还是隐藏 |
| `apply_model(app, model)` | 收到新模型：算尺寸、设位置、`emit_to` 通知浮窗 |
| `open_thread(app, thread_id)` | 校验 id 存在，转发给主窗口并前置 |
| `resize(app, w, h)` | 设窗口尺寸并重新居中 |

**窗口创建与销毁的条件**：
- flag 开 + 模型非空 → 建窗口（若不存在）
- flag 开 + 模型为空 → 隐藏窗口（保留，避免反复创建的开销）
- flag 关 → 销毁窗口

保活而非反复创建，因为 WebView 创建有几百毫秒的首帧白屏，反复开关会闪。

**单例约束**：`label` 固定为 `dynamic-island`，重复创建会被 Tauri 拒绝。用 `get_webview_window` 先查后建。

---

## 11. 测试

### 11.1 纯函数单测（vitest）

| 对象 | 用例 |
|---|---|
| 模型推导 | 空闲 → 空模型；只运行 → running 非空 finished 空；只完成 → 反之；两者都有 → 都非空 |
| 截断 | 4 条完成 → 3 条 + `finishedOverflow: 1` |
| 排序 | 完成按时间倒序 |
| 当前会话排除 | 当前会话 unread=true 时不进 finished |
| 等审批 | `awaitingSince !== null` 时进 awaiting 且不与 running/finished 重复；不受当前会话排除；按 `awaitingSince` 升序；与已完成共用 3 条配额且优先占位 |
| 时间格式化 | 30 秒内、分钟级、小时级、跨天 |
| 轮播推进 | 索引自动进位、悬停时不动、列表变化时索引不越界 |

### 11.2 组件测试（vitest + testing-library）

| 组件 | 用例 |
|---|---|
| `DynamicIsland` | 空模型不渲染内容；有内容时渲染对应区块 |
| `FinishedRow` | 点击回调带正确 threadId；三种 outcome 图标不同 |
| `RunningMarquee` | 多条目时轮播；悬停暂停；单条时不轮播 |

### 11.3 Rust 单测

| 对象 | 用例 |
|---|---|
| `island.rs` 的尺寸计算 | 给定屏幕尺寸与内容行数 → 得到居中的 x 与递增的 y |
| id 校验 | 模型中不存在的 thread_id 被拒绝 |
| flag 名与注册表一致 | 照 `side_gate` 的做法钉死字符串 |

### 11.4 截图验证

新增 fixture `desktop/scripts/browser/island.tsx` + `island.html`，在 `shot.mjs:20-26` 的 `PAGES` 注册三种状态：

- `island-idle`：空模型（验证不渲染）
- `island-running`：走马灯
- `island-mixed`：完成 + 运行并存（最复杂，重点看高度与对齐）

**边界声明**：headless Chrome 不是 WKWebView，截图只能验证布局与配色，**不能**验证透明窗口、置顶、鼠标穿透。这三项必须在真机上人工确认。

### 11.5 人工验收清单

真机上逐条确认（这是唯一能验证系统行为的方式）：

1. 开关打开，岛出现在屏幕上方居中
2. 主窗口移动/缩放/最小化，岛位置不变
3. 切 Space，岛仍在
4. 跑两个任务，切换是**向上翻页**，最后一条之后从底部无缝接回第一条
5. 一个跑完，出现完成项
6. 点标题，跳到对应会话且主窗口到前台
7. 全屏看视频，岛还在但只挡胶囊那一小块
8. 关掉开关，岛消失
9. 深浅色主题切换，岛跟随
10. 切换时岛宽纹丝不动（含长短标题交替的情况）
11. 系统设置里打开「减少动态效果」，切换变回瞬时无平移
12. 让一个会话进入等审批：岛上出现 `⏸ … 待审批`，且排在已完成之上
13. 点那条等审批：跳到该会话、审批框可见；处理掉之后该条从岛消失（不是永久残留）

---

## 12. 明确不做

| 不做 | 原因 |
|---|---|
| 远端项目会话 | 用户已确认。数据结构预留 `slot` 字段但本期不填 |
| 声音 / 闪烁提示 | 用户已确认（问题 6 选 A） |
| 岛上关闭按钮 | 用户已确认，只靠实验开关 |
| 进度百分比 / token 统计 | 无可用数据，造出来是假的 |
| 鼠标悬停动态切换穿透 | 现有 API 是整窗语义，做不到「只穿透透明区」 |
| 多显示器跟随 | 固定在主显示器。跟随会带来「岛跳来跳去」的困扰 |
| 主窗口内的一层浮层 | 切到别的 app 就看不见，不满足「系统浮窗」 |

---

## 13. 风险与代价

| 风险 | 影响 | 应对 |
|---|---|---|
| 私有 API 阻断 App Store | 无法上架 | 当前独立分发，无影响。若上架需重设计 |
| 胶囊遮挡屏幕顶部一小块 | 少数 app 的标题栏按钮可能被挡 | 位置选居中空白区；真机验收第 7 条覆盖 |
| 浮窗首帧白屏 | 开关瞬间闪一下 | 窗口先建成隐藏，收到首个模型后再显示 |
| 主窗口崩溃时浮窗成孤儿 | 显示过期信息 | 主窗口退出时 Rust 销毁浮窗；浮窗不自行推断 |
| WebView 内存占用 | 两个 WebView 各占一份 | dev-only 实验功能，可接受 |

---

## 14. 实现顺序建议

1. flag 注册 + 前端读取（可独立验证，不影响任何现有行为）
2. 浮窗窗口 + 独立入口页 + 透明样式（能显示一个静态胶囊）
3. 显示模型推导 + 纯函数单测（不涉及窗口）
4. IPC 三条命令 + capability
5. 组件实现 + 组件测试
6. 轮播 / 过渡动效
7. 截图 fixture
8. 真机验收

前 3 步都不碰系统行为，可以在没有真机确认的情况下推进；第 4 步之后每一步都建议真机看一眼。
