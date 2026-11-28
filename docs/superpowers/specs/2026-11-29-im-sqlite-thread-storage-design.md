# 手机端快速加载：IM 式 SQLite 消息存储与有界首屏分页

**状态：** 设计待审阅
**日期：** 2026-11-29
**前置阶段：**
- 第一阶段：`docs/superpowers/specs/2026-11-28-mobile-connect-stage1-design.md`（握手并发化、元数据同步索引）
- 第二阶段：`docs/superpowers/specs/2026-11-28-mobile-connect-stage2-design.md`（`thread/readItems` 分页协议、懒激活）
- 第三阶段：`docs/superpowers/specs/2026-11-28-mobile-connect-stage3-design.md`（前台探活、对账轻量化、meta 缓存）

---

## 1. 背景与问题诊断

前三个阶段把协议层改造为「只读尾部 + 向上翻页」，但手机端打开长会话依然很慢、甚至触发 15 秒超时（`SYNC_IDLE_TIMEOUT_MS`）。通过检查本机真实会话数据（`.yi-agent/threads/*.jsonl`）与前后端代码，定位到三个直接根因：

1. **服务端假分页 + `messages` 重复膨胀（核心根因）**：
   - 现有 `.jsonl` 每轮追加一行 `TurnLine::Turn { items, messages, usage, usage_total }`，而 `messages` 是给 LLM 续跑用的**全量上下文快照**，每轮重复写盘，导致单会话文件膨胀到 14~36 MB（其中 `messages` 占 85% 以上）。
   - `thread/readItems` 内部仍然调用 `ThreadStore::load()`，把整份 36 MB `.jsonl` 全量读入内存并反序列化所有历史 `messages` 和 3000+ 条 `items`，最后在内存里只切出尾部一小段丢弃其余 99%。
2. **手机端仍有 2 处无界拉取**：
   - `App.tsx` 中「运行态 / 缓存静默补齐」与「前台切回静默补齐」调用 `thread/readItems` 时未传 `limit`；当 `afterItemId` 为空或锚点失效时，服务端把全部数千条 item（5~9 MB JSON）一次性经 relay 下发，极易超时。
3. **手机首屏拉取条数偏大**：
   - 手机冷开目前沿用桌面端 `DEFAULT_LIMITS.initialSize = 60` 与翻页 `pageSize = 200`，而移动端用户默认只关心最新 10 条互动信息（实测本机最大 5 个 14~36 MB 会话的尾部 10 条 item 仅 7.4~64 KB）。

### 本期目标（最简闭环）

- **参考 IM 存储架构**：将「展示消息表」与「LLM 上下文快照」彻底分离，落地到每个项目目录的 SQLite `threads.db`（WAL 模式），实现 `O(log N)` 倒序分页与锚点查找；
- **懒迁移零中断**：存量 `.jsonl` 在首次读取/写入时自动迁入 SQLite 并重命名为 `.jsonl.migrated`，不阻塞启动、不丢历史；
- **手机端有界首屏与补齐**：手机冷开首屏拉最新 10 条 `Item`，向上滑动按每次 20 条翻页；消除所有远端无界 `thread/readItems` 调用。

### 显式非目标

- 不改 `.meta.json` 和 `.partial.json` 的格式与生命周期（`thread/list` / `thread/listAll` / `sandbox_baseline` / 崩溃恢复均保持原路径）；
- 不改桌面端（stdio 本地模式）的 `DEFAULT_LIMITS`（`initialSize: 60, pageSize: 200`）与 `historyFirst` 行为；
- 本期不做大 `toolCall` 输出截断与 `thread/readItem` 单条详情 RPC（10 条尾部实测仅 7~64 KB，后续按需再独立迭代）；
- 不改 `restore_for_driver` 对未迁移 `.jsonl` 的严格校验契约。

---

## 2. 后端存储设计（`yi-agent-app-server`）

### 2.1 数据库位置与连接参数

- 路径：`<workdir>/.yi-agent/threads/threads.db`（与现有 `.meta.json`、`.partial.json` 同目录）。
- 依赖：复用 workspace 已有的 `rusqlite`（`yi-agent-store` 已启用 `rusqlite 0.41.1 (bundled)`），在 `yi-agent-app-server/Cargo.toml` 中引入同一版本，不新增第三方依赖。
- PRAGMA 配置（每次打开连接时执行）：
  ```sql
  PRAGMA journal_mode = WAL;
  PRAGMA synchronous = NORMAL;
  PRAGMA busy_timeout = 5000;
  ```
- WAL 模式允许并发读（`read_items_page` / `contains_item_id`）与写（`append_turn`）互不阻塞；`busy_timeout = 5000` 容忍跨进程短暂写锁竞争。

### 2.2 表结构（2 张表）

```sql
-- 1) IM 消息表：每条 Item 一行，按 (thread_id, seq) 聚簇索引
CREATE TABLE IF NOT EXISTS thread_items (
    thread_id  TEXT    NOT NULL,
    seq        INTEGER NOT NULL, -- 从 1 起单调递增，同一会话内严格有序
    item_id    TEXT,             -- crate::server::item_id(&item)
    item_json  TEXT    NOT NULL, -- serde_json 序列化后的单条 Item
    PRIMARY KEY (thread_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_thread_items_item_id
    ON thread_items (thread_id, item_id)
    WHERE item_id IS NOT NULL;

-- 2) LLM 上下文快照表：每会话只保留最新一份，与消息展示完全解耦
CREATE TABLE IF NOT EXISTS thread_context (
    thread_id      TEXT PRIMARY KEY,
    messages_json  TEXT NOT NULL, -- 最新一轮 Vec<Message>
    usage_json     TEXT,          -- 最新一轮 Option<TurnUsage>
    totals_json    TEXT NOT NULL  -- 累计 UsageTotals
);
```

不使用单独的迁移状态表：`<thread_id>.jsonl` 是否存在本身就是是否需要迁移的唯一真相源（见 §2.3）。

### 2.3 懒迁移流程（`ensure_migrated`）

在 `ThreadStore` 内维护进程级缓存 `migrated_checked: Mutex<HashSet<String>>` 与 `migrate_lock: Mutex<()>`：

1. **热路径**：查 `migrated_checked`，若已包含 `thread_id` 则直接返回 `Ok(())`（零磁盘 stat、零 SQL）。
2. **冷路径**：获取 `migrate_lock`，再次检查 `migrated_checked`：
   - 检查 `log_path(id)`（`<id>.jsonl`）是否存在：
     - 不存在：记入 `migrated_checked` 并返回 `Ok(())`。
     - 存在：流式按行读取 `.jsonl`（损坏行沿用现有容错：跳过并记 stderr），在**单个 SQLite 事务**内：
       - 若 `thread_items` 中该 `thread_id` 尚无记录，则按顺序分配 `seq = 1..N` 批量插入全部 `items`；
       - 写入最终的 `thread_context`（最新非空 `messages`、最新非空 `usage`、累计 `totals`）。
     - 事务 `COMMIT` 成功后，将 `<id>.jsonl` 原子重命名为 `<id>.jsonl.migrated`；若重命名遇到 `NotFound`（被并发进程先迁移），视为成功。
     - 将 `thread_id` 记入 `migrated_checked`。
3. **崩溃安全性**：
   - 若事务提交前进程崩溃，SQLite 自动回滚、`<id>.jsonl` 原样保留，下次访问重新迁移；
   - 若事务已提交但重命名 `.jsonl` 前崩溃，下次进入迁移检查到 `thread_items` 已有该 `thread_id` 数据（幂等保护），跳过插入直接完成重命名。

### 2.4 `ThreadStore` 核心读写方法

所有现有外部接口签名保持兼容，内部切换至 SQLite，并新增 `read_items_page`：

| 方法 | 行为 |
|---|---|
| `append_turn(id, turn)` | 先 `ensure_migrated(id)`；单事务内取 `MAX(seq)` 批量写入 `turn.items`；若 `turn.messages` 非空则更新 `thread_context.messages_json`；更新 `usage_json` 并累加 `totals_json`。不再写 `.jsonl`。 |
| `read_items_page(id, query)`（新增） | 先 `ensure_migrated(id)`；**绝不读取 `messages_json`**。按模式查询 `thread_items` + `SELECT usage_json, totals_json FROM thread_context` + `SELECT COUNT(*) FROM thread_items WHERE thread_id = ?`，并合并未提交的 `.partial.json`（若存在）。 |
| `contains_item_id(id, item_id)` | 先 `ensure_migrated(id)`；直接走 `idx_thread_items_item_id`（`SELECT 1 FROM thread_items WHERE thread_id = ? AND item_id = ? LIMIT 1`），未命中再检查 `.partial.json`。 |
| `load(id)` / `load_for_activation(id)` | 先 `ensure_migrated(id)`；从 `thread_items`（按 `seq ASC`）和 `thread_context` 读取完整 `LoadedThread`，并合并 `.partial.json`；meta 读取策略（Tolerant / Strict）不变。 |
| `truncate(id)` | 单事务内 `DELETE FROM thread_items WHERE thread_id = ?` + `DELETE FROM thread_context WHERE thread_id = ?`；若旧 `.jsonl` 存在则删除；清理 `.partial.json`。 |
| `delete(id)` | 除删 `.meta.json` / `.partial.json` / `.jsonl` / `.jsonl.migrated` 外，单事务内删除该 `thread_id` 在 `thread_items` 和 `thread_context` 中的行，并从 `migrated_checked` 移除。 |
| `fork_thread(from, new_id)` | 先对 `from` 执行 `load(from)`（自动触发懒迁移），做附件路径重写与目录拷贝后，通过 `append_turn(new_id, ...)` 直接写入 SQLite。 |
| `log_exists(id)` | 检查 `.jsonl` 是否存在，或 SQLite 中 `thread_items` / `thread_context` 是否存在该 `thread_id` 的行。 |
| `restore_for_driver(id, expected_cwd)` | 若 `<id>.jsonl` 仍存在（未迁移），走原有严格文本校验路径；若已迁移（`.jsonl` 不存在），从 SQLite 严格读取（JSON 解析失败返回错误，不吞错）并保持完全一致的边界校验（空历史、缺 messages、坏 partial）。 |

### 2.5 `read_items_page` 查询语义（与既有 `slice_read_items` 完全等价）

输入：`ReadItemsQuery { after: Option<String>, before: Option<String>, limit: Option<usize> }`（`limit` 上限仍为 `MAX_READ_ITEMS_LIMIT = 500`，`before` 缺省 `DEFAULT_BEFORE_PAGE_LIMIT = 200`）。

1. **尾部窗口（无 `after`、无 `before`、有 `limit`）**：
   - `SELECT item_json FROM thread_items WHERE thread_id = ? ORDER BY seq DESC LIMIT ?`（多取 1 条或与 `total_count` 比较即可准确得出 `has_older`），内存反转成从旧到新；
   - 若存在未提交的 `.partial.json`，将其 items 拼在尾部后再按 `limit` 截取最新 N 条，确保返回总数不超过 `limit` 且 `has_older` 准确。
2. **向上翻页（`before` 存在且无 `after`）**：
   - 先查 `SELECT seq FROM thread_items WHERE thread_id = ? AND item_id = ? LIMIT 1`；
   - 若命中 `anchor_seq`：查 `WHERE thread_id = ? AND seq < ? ORDER BY seq DESC LIMIT ?` 并反转为从旧到新，`has_older` 由是否还有 `seq < oldest_seq` 决定；
   - 若未命中但在未提交 `.partial.json` 中命中：返回 `.partial.json` 中位于锚点之前的部分 + SQLite 尾部补足至 `page_limit`；
   - 若两边都未命中：返回空数组并设 `anchor_missing = true`。
3. **增量补齐（`after` 存在）**：
   - 查 `anchor_seq`；命中则查 `WHERE thread_id = ? AND seq > ? ORDER BY seq ASC`（再拼未提交的 `.partial.json`）；
   - 未命中（如已被清空或锚点无效）：若传了 `limit` 则退化为尾部窗口 `limit` 条并如实置 `has_older`；未传 `limit` 则返回全部。
4. **全量兼容（三者皆无）**：
   - `SELECT item_json FROM thread_items WHERE thread_id = ? ORDER BY seq ASC` + 未提交 `.partial.json`（依然不读 `messages_json`）。

### 2.6 `thread/readItems` RPC 改动

文件：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`

- `spawn_blocking` 内从 `load_store.load(&load_tid)` 改为 `load_store.read_items_page(&load_tid, query)`；
- 响应 JSON 字段完全不变（`items`、`usage`、`totals`、`hasOlder`、`oldestItemId`、`totalCount`、可选 `anchorMissing`），零协议破坏。

---

## 3. 前端设计（`desktop/src/`，仅作用于远端 `isRemoteClient()`）

### 3.1 远端分页常量

文件：`desktop/src/lib/remoteHistory.ts`

```ts
export const REMOTE_HISTORY_LIMITS = {
  /** 手机端冷开首屏：只拉最新 10 条 Item。 */
  initialSize: 10,
  /** 手机端向上滑动翻页：每次补拉 20 条 Item。 */
  pageSize: 20,
} as const;
```

`desktop/src/lib/transcriptWindow.ts` 中的 `DEFAULT_LIMITS`（`60 / 200 / 400 / 20`）保持原样，不影响桌面端虚拟滚动窗口。

### 3.2 统一收口手机端 4 处 `thread/readItems` 调用

文件：`desktop/src/App.tsx`

1. **冷开尾部读**（`selectThread` 远端冷开分支）：
   - `limit` 从 `DEFAULT_LIMITS.initialSize`（60）改为 `REMOTE_HISTORY_LIMITS.initialSize`（10）。
2. **向上滑动翻页**（`loadOlderItems` 与 `anchorMissing` 重拉）：
   - 翻页 `limit` 从 `DEFAULT_LIMITS.pageSize`（200）改为 `REMOTE_HISTORY_LIMITS.pageSize`（20）；
   - `anchorMissing` 重拉尾部改为 `REMOTE_HISTORY_LIMITS.initialSize`（10）。
3. **运行态 / 缓存静默补齐**（`selectThread` 中 `catchingUp || silentTopUp` 分支）：
   - 现状：`after ? { threadId: id, afterItemId: after } : { threadId: id }`（无 `limit`）；
   - 改为：`after ? { threadId: id, afterItemId: after, limit: REMOTE_HISTORY_LIMITS.initialSize } : { threadId: id, limit: REMOTE_HISTORY_LIMITS.initialSize }`；
   - 响应返回后：当 `!after` 或服务端因锚点失效退化为尾部窗口（`r.hasOlder === true`）时，用 `derivePaginationFromRead` 更新 `v.hasOlder` 与 `v.oldestItemId`，保证用户能继续向上翻页（若 `after` 正常命中增量，不覆盖已有 `v.hasOlder`）。
4. **前台切回静默补齐**（`onSlotAlive` 回调）：
   - 当 `isRemoteClient()` 为真时，同样始终携带 `limit: REMOTE_HISTORY_LIMITS.initialSize`，并按第 3 条同等逻辑维护 `v.hasOlder` / `v.oldestItemId`。

---

## 4. 风险与边界

1. **旧版客户端 / 旧版服务端双向兼容**：
   - `thread/readItems` 请求与响应字段完全复用第二阶段契约，无新增必填字段；
   - 新手机连老电脑端：老电脑端按 `limit: 10` 切片（二阶段服务端）或忽略 `limit`（一阶段服务端），均平稳降级；
   - 老手机连新电脑端：老手机发 `limit: 60` 或不发 `limit`，均直接受益于 SQLite 查询且不读 `messages_json`。
2. **多进程访问同一 `threads.db`**：
   - 桌面 sidecar 与 CLI / 测试进程可能同时访问同一工作区目录。WAL 模式 + `busy_timeout = 5000ms` + 现有 `acquire_thread_lock` 确保读写不冲突；单次懒迁移使用 `INSERT OR IGNORE` / 存在性检查保证跨进程幂等。
3. **首屏 10 条不足一屏时的上翻入口**：
   - `ChatView` 顶部在 `hasOlder === true` 时已渲染「加载更早消息」按钮，同时支持 `scrollTop <= bufferPx` 自动触发；10 条未撑满视口时用户可直接点击顶部按钮或下拉触顶翻页。

---

## 5. 验证与测试策略

### 5.1 后端单测（`yi-agent-app-server`）

- **SQLite 存储基础能力**：`append_turn`、`load`、`load_for_activation`、`contains_item_id`、`truncate`、`delete`、`fork_thread`、`log_exists`、`restore_for_driver`；
- **真分页语义**：`read_items_page` 覆盖尾部窗口、`beforeItemId` 连续翻页到顶、`beforeItemId` 锚点缺失（`anchor_missing: true`）、`afterItemId` 增量与锚点失效带 `limit` 退化、空会话、与未提交 `.partial.json` 合并；
- **懒迁移**：旧 `.jsonl` 自动迁入 SQLite 并重命名为 `.jsonl.migrated`、损坏行跳过容错、重复调用幂等、并发迁移不重复写行、迁移后 `messages` 只留最新一份；
- **真实大文件验证**：用本机 36 MB 级别样本验证迁移后 `read_items_page(limit=10)` 延迟 < 5ms 且不加载 `messages_json`。

### 5.2 前端单测（`desktop`）

- `desktop/src/App.test.tsx`：
  - 手机冷开 `thread/readItems` 携带 `limit: 10`；
  - 向上翻页 `thread/readItems` 携带 `limit: 20`；
  - 运行态补齐与前台切回补齐在远端模式下均携带 `limit: 10`，且在无 `afterItemId` 时正确更新 `hasOlder` / `oldestItemId`；
  - 桌面端测试不受影响。
