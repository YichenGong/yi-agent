# 灵动岛：把「等审批」显示为待确认条目

**日期**：2026-11-26
**状态**：待评审
**父设计**：[灵动岛：macOS 系统浮窗设计](./2026-11-24-dynamic-island-design.md)
**范围**：只改「待确认」这一类的判定、排序与渲染。浮窗的窗口生命周期、外观跟随、
去抖、保活等既有机制一律不动。

---

## 1. 问题

父设计 §4.2 把 `awaiting_approval` 判为「在等人，不算在跑」，同时它也不满足
「完成且未读」，于是落在两类条目之外。结果是：**一条会话进入等审批后，岛上看不见它**。
若当时没有别的运行中/已完成条目，整个岛会直接隐藏。

这与产品意图相反。等审批不是「已经结束」也不是「还在干活」，它是**任务停在那里、
必须由用户决定才能继续**。用户切到别的 app 做事时，这条状态恰恰最需要被看见。

## 2. 已拍板的决策

用户在 2026-11-26 逐项确认，以下十条是前提，不再讨论：

| # | 决策点 | 结论 |
|---|---|---|
| 1 | 与已完成的关系 | 同一列表平铺，只靠图标区分，不做颜色强调 |
| 2 | 排序位置 | 等审批整体排在最上面，已完成在其下 |
| 3 | 条数上限 | 与已完成共用 3 条配额，等审批优先占位 |
| 4 | 右侧文字 | 固定「待审批」，不显示等待时长，也不显示工具名 |
| 5 | 左侧图标 | `⏸`，与已完成的颜色相同（`text-fg-muted`），靠形状区分 |
| 6 | 点击行为 | 与点完成项同一条路径：打开该会话并把主窗口前置 |
| 7 | 当前会话 | 不排除。不管用户是否正选中那条会话，等审批一律进岛 |
| 8 | 与「已完成」重复 | 同一会话只出现在等审批里，不会两边都显示 |
| 9 | 判据来源 | 以收到的审批请求为准，不看服务端状态帧 |
| 10 | 关掉主窗口横幅 | 岛上的条目不跟着消失 |

## 3. 目标形态

```
只有等审批
┌─────────────────────────────────────┐
│ ⏸ 重构登录模块              待审批 │
└─────────────────────────────────────┘

等审批 + 已完成 + 运行中
┌─────────────────────────────────────┐
│ ⏸ 重构登录模块              待审批 │
│ ✓ 打包脚本修好了            3 分钟前 │
│ ✗ 部署到预发失败            8 分钟前 │
│ 还有 2 个 ›                          │
│ ○ 2 个运行中 · 修复侧栏滚动           │
└─────────────────────────────────────┘

只有运行中（形状不变，仍是胶囊）
┌─────────────────────────────────────┐
│ ○ 3 个运行中 · 重构登录模块           │
└─────────────────────────────────────┘
```

形状规则沿用父设计：只有运行中那一行时是胶囊（`rounded-full`），出现任何待确认
条目（等审批或已完成）就是多行的圆角矩形（`rounded-2xl`）。

## 4. 显示模型

### 4.1 输入的新增字段

`IslandInput`（`desktop/src/lib/island/model.ts`）增加一个字段，其余不变：

```ts
export interface IslandInput {
  threadId: string;
  title: string;
  status: "idle" | "running" | "awaiting_approval";
  unread: boolean;
  outcome: IslandOutcome | null;
  completedAt: number;
  /**
   * 有审批请求在等用户决定时，记「何时开始等」的本地毫秒时间；否则 `null`。
   *
   * 为什么不直接用 `status === "awaiting_approval"`：状态帧与审批请求是两个
   * 来源，状态可能先到（那一刻点进去还没有审批框）。以请求为准才能保证
   * 「岛上说有事、点进去就真有事」。
   */
  awaitingSince: number | null;
}
```

「何时开始等」由前端在 `ThreadStore.setApproval` 收到请求时记录，**不改服务端协议**。

### 4.2 判据

```ts
// 等审批：以收到的审批请求为准（`awaitingSince !== null`），
//        且不受「是不是当前会话」影响（决策 7）。
const awaiting = input.awaitingSince !== null;

// 运行中：严格 running，且不在等审批。
// 一条会话同一时刻只有一个真实状态，两处都显示会让人以为是两个任务。
const running = input.status === "running" && !awaiting;

// 待关注：完成且未读，且不是当前正在看的会话；已在等审批的不算（决策 8）。
const needsAttention = input.unread && input.threadId !== currentId && !awaiting;
```

三条判据互斥，由构造保证：`awaiting` 优先吸收，`running` 与 `needsAttention`
都显式排除它。因此不需要「先收集再删重」。

### 4.3 排序与截断

- 等审批按 `awaitingSince` **升序**——卡得最久的在最上面。同值按 `threadId`
  稳定排序，保证同一状态永远产出同一顺序。
- 已完成按 `completedAt` 倒序（不变）。
- 两者共用 `ISLAND_MAX_FINISHED = 3`：等审批先占位，剩余额度给已完成。
  超出部分合并成「还有 N 个」，N 只统计被截掉的条目，两类合计。
- 运行中按 `threadId` 稳定排序后轮播（不变）。

配额顺序的后果要明确：等审批 3 条时，已完成一条都不显示，只显示「还有 N 个」。
这是决策 3 的直接结果，不是缺陷。

### 4.4 已知的下限

「何时开始等」是本地收到的时刻。应用重启或断线重连后服务端会重推仍在等待的
审批，前端会把它当成刚开始等，于是排序可能重排一次。**不影响正确性**：该显示的
照样显示、该隐藏的照样隐藏，只是先后顺序可能与真实等待时长不符。

要让排序跨重启也准确，需要让 app-server 在审批请求里带上创建时刻——那是跨
Rust/协议/前端三层的改动，本次不做（YAGNI：审批积压通常不会跨重启）。

## 5. 数据流

```
app-server ──审批请求──▶ RpcClient.onApproval
                              │
                              ▼
                       ThreadStore.setApproval
                       （记录 approval 与 awaitingSince）
                              │
                    App 每轮重渲染（既有 force 机制）
                              │
                              ▼
                collectIslandInputs（补 awaitingSince）
                              │
                              ▼
                     buildIslandModel（三条互斥判据）
                              │
                    islandModelsEqual 去抖（变了才发）
                              │
                              ▼
                     invoke("island_report")
                              │
                              ▼
                  Rust apply_model → 推模型 → 浮窗渲染
```

去抖比较要加上新增字段：`islandModelsEqual` 对等审批逐条比较 `threadId` 与
`awaitingSince`。漏掉它会导致「另一条开始等审批了，但岛没更新」。

## 6. 渲染

### 6.1 行的形态

等审批行与 `FinishedRow` 结构相同（整行是热区、标题截断），差异有三处：图标
`⏸`、右侧文字固定「待审批」、点击时用的是同一条 `onOpen(threadId)`。

右侧辅助信息**是否对读屏隐藏，两类条目相反**（见 §6.3）：已完成的相对时间要
隐藏，等审批的固定标签要朗读。因此共用行外壳必须把它做成参数（
`IslandRow` 的 `ariaMetaHidden`），不能统一写死。

不复用 `FinishedRow` 本身：它按 `IslandOutcome` 查图标表，而等审批没有 outcome，
硬塞一个进那个联合类型会让「三种结束状态」这个语义变脏。改为在同一组件内按
条目种类分支渲染，或抽一个共用的行外壳（`IslandRow`）由两个消费者提供
图标与右侧内容。实施时优先后者——行的热区、截断、无障碍属性都是共用的。

### 6.2 播报区

等审批行与已完成行放进**同一个** `role="status"` 区域（现有 `FinishedList` 的
容器）。新审批出现时会被播报一次。父设计里「播报区必须常驻、不能等到第一条
才插入」的约束原样适用。

运行中那行仍然不进播报区（它每 4 秒变一次，会把审批/完成提示淹掉）。

### 6.3 无障碍

- 图标 `aria-hidden="true"`，与 `✓✗⊘` 一致。
- 右侧「待审批」是可见文本，读屏会读到，因此不需要额外的 `aria-label`。
  这与已完成行的相对时间**刻意相反**：相对时间每分钟变一次，进了可访问名会让
  读屏反复重播整张表，所以对辅助技术隐藏。共用行外壳用 `ariaMetaHidden` 参数
  表达这个差异——已完成传 `true`，等审批不传（默认朗读）。
- 整行仍是 `button`，键盘可达。

> 这条容易在重构共享外壳时被抹平：若把 meta 统一设为 `aria-hidden`，读屏用户
> 只会听到标题，分不出「卡着等你」与「已完成」——恰好废掉本功能存在的理由。
> `DynamicIsland.test.tsx` 里 `exposes the awaiting label to assistive tech` 与
> `keeps the finished relative time hidden from assistive tech` 两例互为一组钉子。

## 7. 会影响到的既有代码
| 位置 | 改动 |
|---|---|
| `desktop/src/lib/island/model.ts` | `IslandInput` 加 `awaitingSince`；`IslandModel` 加 `awaiting`；`buildIslandModel` 三条互斥判据与新排序；`islandModelIsEmpty` 把 `awaiting` 计入非空 |
| `desktop/src/lib/island/report.ts` | `islandModelsEqual` 比较 `awaiting` |
| `desktop/src/lib/islandBridge.ts` | 从 `store.peek` 的 view **透传** `awaitingSince`（不读 `approval`、不自造时间戳、不凭 `status` 推断） |
| `desktop/src/lib/threadStore.ts` | `setApproval` 记录 `awaitingSince`；`clearApproval` 清掉它；**另外三处直接清 `approval` 的分支也要清**（见 §7.1） |
| `desktop/src-tauri/src/island.rs` | `IslandModel` 加 `awaiting` 字段；`is_empty` 计入它 |
| `desktop/src/components/FinishedList.tsx` | 改为渲染两类条目（或拆出 `IslandRow` 外壳） |
| `docs/superpowers/specs/2026-11-24-dynamic-island-design.md` | §4.2 判据与 §4.3 排序同步改写，否则文档与代码互相矛盾 |

Rust 侧只加一个透传字段：判据全部在前端算，Rust 不认识「等审批」这个概念，
与既有的「哑终端」分工一致。

### 7.1 `awaitingSince` 必须与 `approval` 同生共死

这是本次最容易漏、且漏了后果最难看的地方：`awaitingSince` 一旦残留，岛会**永远**
显示一条「待审批」，用户点进去却什么都没有。

`ThreadView.approval` 有四条退出路径，全部要同时清 `awaitingSince`：

| 路径 | 位置 | 何时发生 |
|---|---|---|
| 状态帧离开 `awaiting_approval` | `threadStore.ts:263`（`if (n.params.status !== "awaiting_approval")` 分支里清 `approval` 与 `awaitingSince`） | 用户做了决定、审批超时、或这一轮被中断 |
| 显式清除 | `threadStore.ts:382`（`clearApproval`） | 主窗口提交决定后主动清 |
| 连接作废 | `threadStore.ts:445`（`forgetPushStatuses`，遍历全部 view） | sidecar 崩溃重启：审批请求是**一次性**反向阻塞推送，新进程既不重放它、也没有内存 agent 会用状态帧把会话带离 `awaiting_approval` |

`drop(id)` 与 `reset()` 直接删掉整个 view / 清空全部 view，字段随之消失，不必额外处理。

进入时记录时间的是 `setApproval`（`threadStore.ts:367`，仅当 `awaitingSince === null`
时写，重复推送不重置计时）。

实现上把「记时间」与「清时间」放在对应位置，并在 `threadStore.test.ts` 各钉一条
断言（`setApproval` 后有值、各条退出路径后回到 `null`）。若只在 `clearApproval`
里清，会漏掉第一条——超时或中断后岛会留下一个点不掉的幽灵条目；漏掉第三条则
更糟：崩溃重启后那条审批没有任何东西能把它清掉，只能靠用户拨开关或重启 App。

## 8. 测试

### 8.1 判据（`model.test.ts`，先红后绿）

1. 有审批请求时进入 `awaiting`，且不进入 `running`。
2. 有审批请求时即使 `unread` 为真也不进入 `finished`（决策 8）。
3. 当前正在看的会话等审批照样进入 `awaiting`（决策 7）。
4. 只有 `status === "awaiting_approval"` 但没有审批请求时**不**进入 `awaiting`（决策 9）。
5. 等审批按 `awaitingSince` 升序，同值按 id 稳定。
6. 等审批与已完成共用 3 条配额，等审批优先；超出的计入 `finishedOverflow`。
7. 等审批 3 条时已完成全部折叠。
8. `islandModelIsEmpty` 对只有等审批的模型返回 `false`。

现有的 `does not treat awaiting_approval as running` 仍成立（判据是
`status === "running"`），但要补一条注释说明「它现在由 awaiting 那一支接管，
而不是被丢弃」。

### 8.2 渲染（`DynamicIsland.test.tsx`）

9. 等审批行渲染 `⏸` 与「待审批」。
10. 等审批行与已完成行在同一个播报区里。
11. 等审批行排在已完成行之前。
12. 点等审批行回报该 threadId。
13. 只有等审批时岛是多行形状（`rounded-2xl`），只有运行中时仍是胶囊。

### 8.3 Rust

14. `IslandModel` 加了 `awaiting` 后，`is_empty` 对「只有 awaiting」返回 `false`，
    并据此不隐藏窗口。
15. 现有序列化快照测试补上 `awaiting` 字段。

### 8.4 ThreadStore（`threadStore.test.ts`）

16. `setApproval` 之后 `awaitingSince` 有值。
17. 状态帧离开 `awaiting_approval` 后 `awaitingSince` 回到 `null`。
18. `clearApproval` 后 `awaitingSince` 回到 `null`。

第 17 条是本组的关键：它钉住的是「超时/中断后岛不会留下幽灵条目」。

### 8.5 判据

```
cd desktop && npx vitest run src/lib/island src/components/DynamicIsland.test.tsx src/lib/threadStore.test.ts
cd desktop && npx tsc --noEmit
cd desktop/src-tauri && cargo test --lib island
cd desktop/src-tauri && cargo clippy --all-targets
```

## 9. 明确不做

- 不在岛上直接批准/拒绝。决定必须回主窗口看完整上下文——截断的标题与工具名
  不足以做安全判断。
- 不给等审批加声音、闪烁或颜色强调（决策 1）。
- 不显示等待时长，也不显示工具名（决策 4）。
- 不让主窗口「关掉横幅」联动岛（决策 10）。
- 不为排序去改 app-server 协议（§4.4）。
- 不动窗口生命周期、保活、外观跟随、去抖机制。

## 10. 人工验收（真机）

除父设计 §11.5 的 11 条仍然适用外，本次新增四条：

1. 触发一次需要审批的操作，把主窗口切到后台：岛应出现 `⏸ … 待审批`，且**不需要**
   先手动拨一次开关。
2. 点该条目：主窗口前置，并停在那条会话的审批框上。
3. 在主窗口关掉审批横幅：岛上的条目仍在。
4. 同时有等审批与已完成：等审批在上，两类合计不超过 3 条 + 一句「还有 N 个」。
