# 侧栏会话列表按「用户最后一次输入时间」排序设计

日期：2026-11-28

## 1. 背景与问题

桌面端与 mobile 共用同一套 `desktop/src` 前端、同一个 app-server。用户观察到的现象是：**我发了一条消息，这个会话没有立刻跳到侧栏最前面**，要等模型把这一轮跑完才跳。一轮跑得越久，观感越怪——「我刚跟它说话，它却排在十分钟前那个已经跑完的会话下面」。

根因是排序键选错了语义。

### 1.1 排序键实质上是「模型最后输出时间」

`ThreadMeta.updated_at` 有两个刷新点：

- **回合开始**：driver 收到 prompt 后 `store.touch(...)`（`server/driver/turn_driver.rs:693`），写 `updated_at = now`。
- **回合结束落盘后**：`persist_and_finish_turn` 再 `touch` 一次（`server/turn/persist.rs:191`）。

第二次必然晚于第一次（中间隔着整轮模型调用与工具执行）。列表按 `updated_at` 降序，于是**同一个会话在一轮里会被刷新两次，而最终决定位置的是后一次**——即「模型最后输出那一刻」。这就是「发消息不跳、跑完才跳」。

### 1.2 列表顺序只有服务端一个来源，前端不排序

前端 `desktop/src/lib/sessionGroups.ts:1-8` 明确写着：分组**只改变哪些行被收进框里，不重排**，行序完全由服务端下发。因此修前端排序是错的方向，必须修服务端的排序键。

### 1.3 客户端只在 `turn/completed` 重拉列表，顺序变化还滞后一步

`desktop/src/hooks/useNotificationRouter.ts:373` 只在 `turn/completed` 时 `refreshThreads()`。所以即使服务端排序键修好了，用户发完消息、侧栏也**不会立刻**重排——要等这一轮跑完、`turn/completed` 到达才重拉。这是第二层问题，必须和排序键一起修。

## 2. 设计目标与非目标

### 目标

1. 用户一发消息（任何一轮开跑，含看板/插件驱动的轮），该会话立刻排到侧栏最前。
2. 升级平滑：旧会话不因为缺新字段而突然重排。
3. 保持既有语义不被牵连：`updated_at` 仍是「会话最近活跃」的通用时间戳，`lead_loop` 的唤醒判据、未读判据、置顶分区优先级都不变。
4. 排序来源收敛到**一处定义**，防止不同列表路径悄悄漂移。

### 非目标

- 不改置顶分区的优先级（`pin_seq` 仍第一优先）。
- 不改未读判定（仍是 `last_completed_at > last_read_at`）。
- 不改 `lead_loop` 的活跃度判据（仍是 `updated_at`）。
- 不做「任一端发消息、所有端侧栏都即时重排」的完整广播（见 §7 已知限制）。
- 不引入新的 wire 通知类型。

## 3. 核实结论：三处与初始假设不符

初始设计把「`ThreadStore::list()` 是全局唯一排序来源」当作前提。实测**不成立**，另有两处细节需要修正。

### 3.1 【必须修正】`thread/listAll` 不走 `ThreadStore::list()`

桌面端与 iOS 的主列表走 `thread/listAll`，而它经 `scan_workspace_metas` → `ThreadMetaCache::list_dir`（`rpc/thread/content/list_all.rs:102`、`rpc/thread/content/meta_cache.rs:86`）。

`meta_cache.rs:186-190` 自带一份独立的排序：

```rust
out.sort_by(|a, b| {
    b.updated_at
        .cmp(&a.updated_at)
        .then_with(|| a.thread_id.cmp(&b.thread_id))
});
```

`ThreadStore::list()`（`thread_store.rs:1065-1069`）另有一份同形排序。**只改其中一份，桌面主列表完全不受影响**——这正是本设计最容易踩空的地方。两份都必须改用同一个排序键定义。

### 3.2 【必须修正】`turn/started` 按订阅过滤，且组长热路径绕过 `prepare_turn_core`

核对源码发现两处与初始假设不符的事实：

1. **`turn/started` 无法覆盖未订阅客户端与组长投递。** 看板/插件的 `prepare_and_deliver`（`launcher.rs:511-540`）实际上会发 `turn/started` 和 `thread/status/updated(Running)`，真正刻意不发 `turn/started`（也不发 `status`）的是组长投递 `deliver_to_lead`（`launcher.rs:614-616`、`:798`）。但即便看板发了 `turn/started`，它属于 `Delivery::Content`（`protocol.rs:831`），按会话订阅过滤——没打开该会话的客户端根本收不到。而 `thread/status/updated(Running)` 是 `Delivery::List`（`protocol.rs:815`）全端推送，`useNotificationRouter.ts:209-219` 已有一条「未知 thread + running ⇒ 重拉」，放宽去掉「未知」限制即可全端覆盖所有 `turn/start` 与看板驱动轮，且不需要再对 `turn/started` 重复触发（见 §5.4）。
2. **组长热路径绕过 `prepare_turn_core`。** `deliver_to_lead` 在组长已在线（warm，`launcher.rs:639-667`）时直接 `session.prompt_tx.send(...)` 并返回，只有冷启动（`:786`）才走 `prepare_turn_core`。按方案 B「任何一轮开跑都算」，warm 路径必须在 `send` 成功后补记 `mark_input`（见 §5.1）。

### 3.3 【必须记录】新增字段会让 40 处 `ThreadMeta` 字面量构造编译失败

`#[serde(default)]` 只影响**反序列化**；Rust 结构体字面量构造必须列全字段。盘中 `last_completed_at:` 出现 41 次（含字段声明与读取；真正的生产字面量 3 处：`thread_store.rs:528`（fork）、`:1828`（rebuild）、`server/turn/start.rs:213`），其余在测试与 `lead.rs` 等。加 `last_input_at` 时它们全部要补，属机械改动但要一次做完——靠 `cargo test --no-run` 的 `missing field` 报错逐个收，不要凭记忆。

## 4. 数据模型与排序定义

### 4.1 新字段

`ThreadMeta` 新增：

```rust
/// 用户**最后一次输入**的时间（epoch 毫秒）。`0` = 未知（本字段上线前的旧 meta）。
///
/// 与 `updated_at` 分开记：`updated_at` 在回合**结束**落盘时也会刷新，故它实质是
/// 「模型最后输出时间」；而侧栏要的是「我最后一次跟它说话的时间」。两者在一轮里
/// 必然不同（结束晚于开始），这就是「发消息不跳、跑完才跳」的根因。
#[serde(default)]
pub last_input_at: i64,
```

`#[serde(default)]` ⇒ 旧 meta 零迁移读成 `0`。

### 4.2 单一定义的排序键

```rust
impl ThreadMeta {
    /// 列表排序键。旧 meta 无 `last_input_at`（= 0）时回落 `updated_at`，
    /// 保证升级后既有会话的相对顺序不变。
    pub fn sort_key(&self) -> i64 {
        if self.last_input_at > 0 {
            self.last_input_at
        } else {
            self.updated_at
        }
    }
}
```

**三处排序全部改用它**（缺一处就有一条列表路径行为不一致）：

| 位置 | 现状 | 改为 |
|---|---|---|
| `thread_store.rs:1065`（`ThreadStore::list`） | `b.updated_at.cmp(&a.updated_at)` | `b.sort_key().cmp(&a.sort_key())` |
| `meta_cache.rs:186`（`ThreadMetaCache::list_dir`） | 同上 | 同上 |
| `thread_index.rs:556`（`collect_pinned` 第二键） | `b.updated_at.cmp(&a.updated_at)` | `b.sort_key().cmp(&a.sort_key())` |

三处都保留 `thread_id` 升序作为最终兜底（稳定性不变）。

### 4.3 写入口

```rust
/// 记录一次**用户输入**，返回写入后的值；`None` = 未知 thread 或 meta 不可读。
///
/// 取 `max(旧值, now)`，与 `mark_turn_completed` 同口径：乱序调用、时钟回拨、
/// 同一轮的两条路径都走一遍，都不会让排序键倒退。
pub fn mark_input(&self, id: &str) -> io::Result<Option<i64>> { /* 同 mark_turn_completed 结构 */ }
```

实现完全照抄 `mark_turn_completed`（`thread_store.rs:1423-1435`）的结构：`update_meta_with` + `max` + `advanced` 判据（值没推进时不写盘，避免白推 mtime）。

## 5. 写入点与刷新点

### 5.1 写入点 1：`prepare_turn_core` + 组长热路径 `deliver_to_lead`

`prepare_turn_core` 是 `turn/start`（RPC）、看板 `launch`、组长**冷启动**投递的汇聚点（调用点：`server/turn/mod.rs:419`、`server/driver/launcher.rs:474`、`:786`）。

落点必须在**占住 `active_turn_id` 之后**（`server/turn/mod.rs:278`），理由有二：

- 占位之前的所有失败返回（`UnknownThread` / `TurnInProgress` / 附件不可读 / 图片不可用）都不该算「用户输入有效」。尤其 `TurnInProgress`——撞上一个正在跑的轮，用户的这条消息并没有被接受。
- 占位之后到函数返回之间没有任何失败点（`launcher.rs:481-495` 的注释已把这条不变量写明），所以「占位成功 ⇔ 这一轮真的会起」，在此落盘不会出现「标了输入却没有轮」。

`prepare_turn_core` 的签名里没有 store，但 `ThreadSession.store: Arc<ThreadStore>`（`session.rs:191`）就有。在占位块内 clone 出来：

```rust
let store = {
    let Some(session) = threads.get_mut(&thread_id) else { ... };
    if session.active_turn_id.is_some() { ... }
    session.active_turn_id = Some(turn_id.clone());
    Arc::clone(&session.store)
};
// 尽力而为：写失败不阻断起轮，与 `touch` 同口径。
if let Err(e) = store.mark_input(&thread_id) {
    eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
}
```

同步落盘（`update_meta_with` 内部就是 `std::fs` 阻塞 IO，与既有 `touch` / `rename` 一致），**在任何帧发出之前**完成。因此 RPC 路径上「客户端收到 `turn/started` / `thread/status/updated(running)` 或响应后再重拉」必然读到新顺序。

**组长热路径补充（`launcher.rs:639-667`）：** 组长已在线时 `deliver_to_lead` 直接 `session.prompt_tx.send(...)`，不走 `prepare_turn_core`。按方案 B「任何一轮开跑都算」，在 `send` 返回 `Ok(())` 之后同样调用 `session.store.mark_input(&target.thread_id)`（写失败记 stderr、不阻断投递）。

### 5.2 写入点 2：`turn/interject` 投递成功之后

`turn/interject` 是「往在途回合里追加一句」，不开新轮、不发 `turn/started`（`rpc/turn.rs:119-190`）。用户在这里说的话同样是「用户输入」，同样应该把会话顶到最前。

落点：`tx.send(...).await` 返回 `Ok` 之后、写响应之前（`rpc/turn.rs:170` 的 `is_err()` 分支之后）。失败（driver 已退出 → `not_running`）不记：

```rust
if tx.send(InterjectionRequest { ... }).await.is_err() {
    /* 既有失败分支 */
}
if let Some(session) = state.threads.get(&thread_id)
    && let Err(e) = session.store.mark_input(&thread_id)
{
    eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
}
```

### 5.3 刻意不动的地方

- `updated_at` 的刷新点全部保留（改名、换模型、回合开始、回合结束）。它的「最近活跃」语义仍被 `lead_loop`（`lead_loop.rs:48` 的 `max_by_key(|s| s.updated_at)`）与其它读取方使用。
- 置顶分区仍以 `pin_seq` 第一优先。
- 未读判定仍是 `last_completed_at > last_read_at`。
- `thread/start` 建 meta 时不写 `last_input_at`（建 meta 那一刻用户还没输入任何东西；`last_input_at == 0` 会经 `sort_key()` 回落到 `updated_at = now`，因此新建空会话仍排在最前，首轮 `prepare_turn_core` 时再正式写入）。

### 5.4 前端：两处刷新触发

**(a) 本端发送成功后立即重拉。** `desktop/src/App.tsx:3486-3491` 的 `send` 成功分支加一次 `void sess.refreshThreads()`。放在这里是因为：

- 服务端 `mark_input` 在 `prepare_turn_core` / `turn/interject` 里就落了盘，响应返回时已可读到新顺序；
- `turn/interject` 往在途回合追加时会话已经是 `running`，不再推送 `thread/status/updated(running)`，只有发送成功分支能覆盖它；
- 发送失败（如 `turn_in_progress`）不进入该分支，不会白拉列表。

**(b) 放宽 `thread/status/updated(running)` 的重拉条件。** 把 `useNotificationRouter.ts:209-219` 现有的「**未知** thread + running ⇒ 重拉」放宽为「running ⇒ 重拉」，即删掉那两个 `!sess.groupsRef.current.some(...)` / `!sess.pinnedRef.current.some(...)` 条件。`thread/status/updated` 是 `Delivery::List` 全端推送，既覆盖「另一端发起 `turn/start`」，也覆盖「看板/插件驱动轮（即使当前未订阅该会话）」。

**刻意不另加 `turn/started` 重拉：** 凡发 `turn/started` 的路径（`start_turn_core_inner` 与 `launcher::prepare_and_deliver`）紧跟着都会发 `thread/status/updated(Running)`，再在 `turn/started` 上加重拉完全冗余，还会导致本端一次发送并发打出 3 次 `thread/listAll`（`refreshThreads` 无 in-flight 合并）。同时注意 `turn/started` 在 `useNotificationRouter.ts` 里必须继续走到 `store.applyNotification(n)`（`session.ts:899` 靠它置 `turnActive = true`），绝不能提前 `return`。

代价是每次起轮多一次 `thread/listAll`（本端 `turn/start` 时 (a) 与 (b) 各触发一次；远端或驱动轮只触发 (b) 一次）。可接受：`listAll` 走 `ThreadMetaCache`（按 `(mtime, len)` 命中缓存，`meta_cache.rs:36-42`），未变更的 meta 不读盘；且起轮频率远低于内容帧频率。

> 若后续需要进一步消除本端 `turn/start` 时 (a)+(b) 的双触发，可在 `useSessionState.ts` 给 `refreshThreads` 加 in-flight 合并，或把 (a) 收窄到 `method === "turn/interject"`。本次保持简单直接。

### 5.5 前端：相对时间标签改用同一口径

侧栏那行紧凑时间目前读 `t.updated_at`（`ThreadSidebar.tsx:1200` 与 `:1482` 两处）。改为优先取 `last_input_at`：

```ts
const at = t.last_input_at || t.updated_at;   // 0 与 undefined 都回落
sidebarAge(at)
```

必须用 `||` 而不是 `??`：旧服务端不发该字段（`undefined`）与新服务端发 `0`（旧 meta）都要回落 `updated_at`，而 `??` 只处理前者。`sidebarAge` 的「0 判未知留空」语义（`ThreadSidebar.tsx:47-52`）保持不变。

不改这一处就会出现「显示 1 分钟前的排在显示 5 分钟前的下面」的观感矛盾——排序键换了、显示的还是旧键。

## 6. wire 与类型

- `thread_summary_json_with_status`（`server/thread_index.rs:725`）增 `"last_input_at": m.last_input_at`。一处改，`thread/list` / `thread/listAll` / `collect_pinned` 三条路径同时生效。
- `desktop/src/lib/protocol.ts` 的 `ThreadSummary` 加 `last_input_at?: number | null;`，注释写明「旧服务端缺字段 ⇒ 按 `updated_at` 回落」。
- **不需要**动 ts-rs 生成的绑定：`ThreadSummary` 在 wire 上不是 ts-rs 导出的枚举，而是手写 JSON（`serde_json::json!`）。`Notification.ts` / `NotificationEnvelope.ts` 不变（不新增通知）。

## 7. 已知限制（如实记录）

1. **组长投递与远端 `turn/interject` 的即时重排。** 按 §5.4 的 (a)(b)：本端发消息（含 `turn/interject`）靠 (a) 立刻重排；远端 `turn/start` 与看板驱动轮恒推 `thread/status/updated(running)`（`Delivery::List`），靠 (b) 全端即时重排。唯独「组长投递（不推 `status`）」与「远端 `turn/interject`（已在 `running`，不重推 `status`）」在其他端会滞后到 `turn/completed`（不新增 wire 通知是既定非目标）。
2. **同一轮内不会二次重排。** `last_input_at` 只在输入时刻写一次，回合结束的 `touch` 不再影响排序。这正是「钉住回合结束不再重排」的测试判据。
3. **`lead_index::list_summaries` 会跟着变。** 它直接调 `store.list()`（`lead_index.rs:156`），因此组长看到的「我手下有谁」顺序也会变成按输入时间——与侧栏一致，不视为回归（§4.2 已把定义收敛到一处，这是预期的连带效果）。若日后需要保留活跃度排序，应显式改那一处调用，不能在 `list()` 里分叉。
4. **跨 worktree 折拢的看板驱动会话（`cards`）暂不跨目录混排。** `build_list_all_response`（`list_all.rs:182-201`）按工作区目录遍历顺序收集 `cards` 并 `append` 到 `plain` 之后，单个 worktree 内已按 `sort_key()` 排序，但不同卡片 worktree 折拢进同一项目组时仍保持目录顺序。本次不改该折拢结构。

## 8. 测试判据（TDD，先红后绿）

### 8.1 存储层（`thread_store.rs` 的 `mod tests`）

| 测试 | 断言的**生产改动**（回退即红） |
|---|---|
| `list_orders_by_last_input_at_not_updated_at` | 构造 A：`updated_at` 更晚但 `last_input_at` 更早；构造 B 反之。断言 B 排前。回退 `list()` 的 `sort_key()` 即红。 |
| `list_falls_back_to_updated_at_for_legacy_meta` | 两条旧 meta（`last_input_at` 缺省/0），断言仍按 `updated_at` 降序。回退回落逻辑（改成直接比 `last_input_at`）会把两条都当 0 而退化为按 id 排序，即红。 |
| `mark_input_is_monotonic_and_no_op_for_unknown_id` | 连写两次、第二次注入更早的时间戳，断言值不倒退；`mark_input("missing")` 返回 `Ok(None)` 且不建文件。 |
| `sort_key_prefers_last_input_when_present` | 纯函数级：`last_input_at=10, updated_at=20` ⇒ 10。 |

### 8.2 Meta 缓存（`meta_cache.rs` 的 `mod tests`）

| 测试 | 说明 |
|---|---|
| `list_dir_orders_by_last_input_at` | **必加**：这是 `thread/listAll` 的真实排序路径（§3.1）。只改 `list()` 不改这里时该测试红。 |

### 8.3 置顶（`server/tests/thread_index.rs` 或 `thread_store`）

| 测试 | 说明 |
|---|---|
| `collect_pinned_orders_by_last_input_inside_the_pinned_partition` | 三条都带 `pin_seq`：同档位两条断言按 `sort_key`（输入新者前），高一条断言仍排最前（防止把 `pin_seq` 第一优先改掉）。 |

### 8.4 RPC 时序（`server/tests/turn.rs`）

| 测试 | 说明 |
|---|---|
| `turn_started_arrives_after_last_input_at_is_persisted` | 发 `turn/start`，在读到 `turn/started` 的那一刻直接读磁盘 `.meta.json`（`tests/mod.rs:3299` 的 `read_meta`），断言 `last_input_at > 0`。**回退 §5.1 的落盘点（例如挪到 `start_turn_core` 的后半段）即红**——这是「客户端收到 turn/started 再重拉不会读到旧顺序」的直接证据。 |
| `a_finished_turn_does_not_bump_last_input_at` | 跑完整轮 + 等落盘，再读 meta：`last_input_at` 与 `turn/started` 时刻读到的值相等（未被 `persist_and_finish_turn` 的 `touch` 推动）。 |
| `interjecting_records_last_input_at` | 起一轮（阻塞在 provider），发 `turn/interject`，响应后读 meta 断言 `last_input_at` 已更新。 |

### 8.5 wire（`server/tests/thread_index.rs`）

| 测试 | 说明 |
|---|---|
| `list_all_reports_last_input_at` | `listAll` 的条目带该字段，新会话为 0、跑过一轮后 > 0。 |

### 8.6 前端

| 测试 | 说明 |
|---|---|
| `useNotificationRouter.test.ts`：`re-lists threads when a known thread starts running` | 收到已知 thread 的 `thread/status/updated(running)` ⇒ 重拉（§5.4 b，回退「未知」条件即红）。 |
| `App.test.tsx`：`re-lists threads right after a successful send` | `turn/start` 成功 ⇒ `thread/listAll` 被再次请求；失败（如 `turn_in_progress`）则**不**重拉（§5.4 a）。 |
| `ThreadSidebar.test.tsx`：`prefers last_input_at for the row age` | 同一行 `updated_at` 与 `last_input_at` 相对时间不同档，断言显示后者；`last_input_at` 缺省/0 时回落 `updated_at`。 |

## 9. 验收命令

```bash
cd yi-agent-rs
cargo fmt --all
cargo test -p yi-agent-app-server --lib -- thread_store::tests::list_ thread_store::tests::mark_input thread_store::tests::sort_key meta_cache::tests::list_dir_
cargo test -p yi-agent-app-server --lib -- turn_started_arrives_after_last_input_at a_finished_turn_does_not_bump_last_input_at interjecting_records_last_input_at list_all_reports_last_input_at collect_pinned_orders_by_last_input
cargo test -p yi-agent-app-server --lib
cd ../desktop
npx vitest run
npx tsc --noEmit
```

合并前按项目规范跑 `just ci`（在 `yi-agent-rs/` 下）。

## 10. 文档同步

- `docs/project-management/yi-agent-app-server.md`：登记 `ThreadMeta.last_input_at` / `ThreadMeta::sort_key()` / `ThreadStore::mark_input` / 三处排序收敛 / 两个写入点。
- `docs/project-management/desktop.md`：登记两处刷新触发（send 成功、`running` 放宽）与侧栏时间标签改口径。
