# Live Preview 全面加固设计（Hardening Spec）

> 日期：2026-12-15
> 范围：修复 2026-12-15 Live Preview 全面代码审查发现的全部 12 项问题（P0 × 3、P1 × 5、P2 × 4）
> 目标：消除 CI 红灯、防丢代码与并发写竞态、补齐 dev server URL 自动探测可靠性、收紧符号链接安全边界、解除同步磁盘 I/O 对 async 运行时的阻塞，并统一前后端体验与清理语义。

---

## 1. 背景与目标

Live Preview（实时预览台，实验开关 `live_preview`）已经完成基础录制、时间轴回放、自动刷新与 bash 文件捕获能力，但经过端到端代码审查与实测验证，暴露出 12 项缺陷：

| 级别 | 编号 | 问题摘要 |
|---|---|---|
| P0 | #1 | `desktop/src-tauri/tests/main_window_csp.rs` 两条安全测试因新增 `frame-src` 放行而直接失败（CI 红灯） |
| P0 | #2 | 运行中 Turn 与回放 `preview/checkout` 存在并发写竞态；`turn/start` 还原 LIVE 后未同步前端，自动播放定时器会覆写 AI 正在写的代码 |
| P0 | #3 | 关闭 `live_preview` 开关后，非当前会话的工作区仍卡在旧快照，且 `rpc/turn.rs` 在开关关闭时跳过 `ensure_live_head()`，导致后续 turn 在旧快照上开发 |
| P1 | #4 | Dev server URL 探测依赖 `process/updated` 重拉 `process/list` 且只读尾部 64KB：首次打印 URL 无事件触发、长日志运行后 URL 被顶出窗口 |
| P1 | #5 | Bash 捕获超过预缓存预算（>200 文件或 >256KB）时 fallback 调用 `capture_baseline_locked` 会把改后内容误存为基线，且把仅改 mtime（`touch`）误记为步骤 |
| P1 | #6 | `PreviewSnapshotStore::resolve` 仅做词法归一，未防御工作区内指向工作区外的符号链接，存在越界读/写风险 |
| P1 | #7 | `turn_driver.rs` 的 `write`/`edit` 钩子与 `rpc/preview.rs` 的三个 RPC 直接在 Tokio async 上下文执行同步磁盘 I/O 与 `sync_all` |
| P1 | #8 | 远端槽位（SSH remote）与远程客户端（手机/Web）未禁用 Live Preview，导致 RPC 操作远端工作区而 iframe 加载本机 `localhost` |
| P2 | #9 | `write`/`edit` 步骤摘要未统一为相对路径，传入绝对路径时胶囊条与 `bash` 摘要风格割裂 |
| P2 | #10 | 删除会话时未清理 `preview-snapshots/<thread_id>` 目录与 `ThreadStore.preview_stores` 内存缓存 |
| P2 | #11 | 自动刷新通过变更 `<iframe key>` 销毁重建实现，打断 HMR 状态且在 WebKit 下仍可能命中 HTTP 缓存 |
| P2 | #12 | 前后端 URL 校验与通知类型守卫存在细微不一致（句尾标点、端口范围、IPv6 `[::1]`、大小写规范化、无端口 localhost、`files` 数组元素类型校验） |

本文档为以上 12 项问题给出统一、自洽的修复设计。

---

## 2. 全局约束

1. **零新增第三方依赖**：所有修复均使用现有 Rust / TypeScript 依赖完成，不引入新 crate 或 npm 包。
2. **协议向后兼容**：新增事件或字段保持可选；不破坏既有 `preview/*` RPC 的入参/返回形状，仅在非法并发状态（运行中 turn 期间倒带）返回标准 `RpcError`。
3. **开关关闭零副作用**：当 `live_preview` 关闭且会话不存在历史回放态时，不得在磁盘创建 `preview-snapshots/<thread_id>` 目录。
4. **验证门禁**：
   - `cd desktop/src-tauri && cargo test --test main_window_csp` 全绿
   - `cd yi-agent-rs && cargo test -p yi-agent-app-server preview` 与相关 `process`/`turn` 测试全绿
   - `cd desktop && npx vitest run`（至少覆盖 `preview.test.ts`、`LivePreviewPanel.test.tsx`、新增的 hook/router 测试）全绿
   - 最终提交前执行 `cd yi-agent-rs && cargo fmt --all && just ci` 全绿

---

## 3. 详细设计

### 3.1 [P0 #1] 同步 Tauri CSP 安全护栏测试

- **现状**：`desktop/src-tauri/tauri.conf.json:27` 已包含 `frame-src http://localhost:* http://127.0.0.1:*;`，而 `desktop/src-tauri/tests/main_window_csp.rs` 的 `the_main_window_has_a_policy_at_all` 断言整个 CSP 不含 `*`，`the_main_window_embeds_nothing` 断言 `frame-src` 为 `'none'`。
- **设计**：
  1. 在 `main_window_csp.rs` 中将通配符检查改为按指令粒度检查：除 `frame-src` 中显式允许的 `http://localhost:*` 和 `http://127.0.0.1:*` 外，任何指令均不得包含 `*`（防止有人误放 `https://*`、`*`、`http://0.0.0.0:*` 等宽源）。
  2. 将 `the_main_window_embeds_nothing` 演进为 `the_main_window_only_embeds_loopback_http`：精确断言 `frame-src` 只包含 `http://localhost:*` 和 `http://127.0.0.1:*`（顺序无关、无多余源），而 `object-src`、`frame-ancestors`、`worker-src`、`media-src` 仍严格为 `'none'`。
  3. 同步更新 `desktop/src-tauri/tauri.conf.json` 若需支持 IPv6 loopback（见 #12）：保留 `http://localhost:* http://127.0.0.1:*`，若加入 `http://[::1]:*` 需先确认 WebKit / Chromium CSP 对 `http://[::1]:*` 语法的兼容性；为稳妥起见，CSP 仅放行 `http://localhost:* http://127.0.0.1:*`，并在 `preview_urls.rs` 中将 `http://[::1]:<port>` 归一化为 `http://localhost:<port>`（与 `0.0.0.0` 同策略），这样既兼容 IPv6 输出又不扩大 CSP 语法风险。

### 3.2 [P0 #2] 消除运行中 Turn 与回放 Checkout 的并发写竞态

- **后端防线 1：运行中 Turn 禁止倒带**
  - 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs` 中，执行 `preview/checkout` 且 `step.is_some()` 时，先检查 `state.threads.get(&thread_id)` 对应会话是否持有活跃 turn（`session.active_turn_id.is_some()`）。
  - 若有活跃 turn，立即返回 `RpcError::invalid_params("cannot rewind preview while a turn is running")`，拒绝写入工作区。
  - `step.is_none()`（还原到 LIVE）不受此限制，仍允许执行（但通常由 `turn/start` 提前保证已在 LIVE）。
- **后端防线 2：`turn/start` 还原 LIVE 后显式通知前端**
  - 在 `PreviewSnapshotStore::ensure_live_head()` 返回 `anyhow::Result<bool>`（`true` 表示本次确实从历史快照还原到了 LIVE，`false` 表示原本就在 LIVE 或尚无仓库）。
  - 在 `rpc/turn.rs` 的 `turn/start` 路径中，若 `ensure_live_head()` 返回 `Ok(true)`，立即广播通知或依赖前端 `turn/started` 同步——两者结合最稳妥：
    - 前端在 `useNotificationRouter.ts` 处理 `turn/started` 时，经 `previewBus` 发布 `notifyPreviewTurnStarted({ threadId })`。
    - `usePreviewState.ts` 订阅 `onPreviewTurnStarted`：当 `event.threadId === threadIdRef.current` 时，立即将 `playing` 置 `false`、清除播放定时器、将 `checkoutStep` 与 `checkoutRef.current` 置 `null`。
  - 这样无论用户是在自动播放还是静态停留在某一步，只要发出新消息（甚至由其他客户端发起的 turn），前端都会在收到 `turn/started` 时立刻退出回放态并恢复 `autoReload` 自动刷新。

### 3.3 [P0 #3] 关闭开关后彻底防止非当前会话卡在旧快照

- **根因**：`rpc/turn.rs:80` 在 `preview_enabled() == false` 时跳过了 `ensure_live_head()`，且 `App.tsx` 关开关只还原了当前会话。
- **设计**：
  1. **轻量存在性探测**：在 `PreviewSnapshotStore` 增加静态/只读方法 `has_replayed_checkout(&self) -> bool`（或让 `ensure_live_head()` 内部先检查 `manifest.json` 是否存在：若目录/manifest 不存在则直接 `return Ok(false)`，**绝不创建任何目录**）。
  2. **解除 `rpc/turn.rs` 对 `preview_enabled()` 的门控**：`turn/start` 始终调用 `ensure_live_head()`（在 `spawn_blocking` 中执行）。因为无 manifest 时它是一次轻量 `exists()` 零副作用 no-op，开关关闭且从未使用过的会话不会创建目录；而曾经倒带过、随后关掉开关的会话（包括非当前会话）在下次发消息前一定会被自动还原到 LIVE。
  3. **服务端关开关时统一收口**：在 `rpc/flags.rs` 处理 `flags/set` 将 `live_preview` 设为 `false` 时，遍历所有已加载的 `ThreadStore`（`state.workspaces`）中缓存的 `preview_stores`，在 `spawn_blocking` 中对每个 store 调用 `ensure_live_head()`，确保后台其他会话也立即回到 LIVE。

### 3.4 [P1 #4] 可靠的 Dev Server URL 自动探测（增量提取 + 持久化缓存）

- **根因**：
  1. `watchers.rs` 忽略 `ProcessEvent::Output`，dev server 打印 URL 时前端收不到任何通知。
  2. `rpc/process.rs` 每次 `process/list` 用 `read(None, 64 * 1024)` 读尾部，日志刷屏后启动横幅中的 URL 会被顶出 64KB。
- **设计**：
  1. 在 `yi-agent-app-server` 引入每会话/每进程的 URL 缓存（或在 `watch_processes` + `rpc/process.rs` 共享的 `Arc<Mutex<HashMap<String, Vec<String>>>>` 挂载到 `ThreadSession` 或 `ProcessManager` 旁路，推荐直接挂在 `ThreadSession` 上，命名为 `detected_urls: Arc<std::sync::Mutex<HashMap<String, Vec<String>>>>`）：
     - 保持 `yi-agent-tools` 的 `ProcessManager` 职责纯粹（不把 preview URL 规则塞进 tools crate）。
  2. `watch_processes` 收到 `ProcessEvent::Output { process_id }` 时：
     - 用每个 `process_id` 维护一个 `cursor: u64`（初始 `0`），增量调用 `manager.read(Id(process_id), Some(cursor), 64 * 1024)` 读取新增输出并推进 `cursor`。
     - 对新增文本调用 `preview_urls::extract_local_urls`，与 `detected_urls[process_id]` 合并去重（最新在前）。
     - **仅当发现此前未见过的新 URL 时**，才发送 `Notification::ProcessUpdated { thread_id, process_id, state: "running" }`。这样既不会把高频日志转发给前端，又能在 dev server 打印 URL 的毫秒级内触发前端刷新 `process/list`。
     - 进程收到 `Exited` / `Killed` 时保留该进程条目或按需清空（已退出进程不再运行，前端只展示运行中进程的 URL，清理对应 `cursor` 防止内存增长）。
  3. `rpc/process.rs` 处理 `process/list` 时：
     - 优先合并 `session.detected_urls` 缓存与当前 `read_tail(64 * 1024)` 的结果（去重、最新在前），保证即使进程在 watcher 追赶前刚启动、或者已运行数小时输出超过 64KB，启动横幅里的 URL 都不会丢失。

### 3.5 [P1 #5] 修复 Bash 捕获超预算时的基线污染与 `touch` 误判

- **现状**：`WorkspaceScanner` 超过 `PRECACHE_MAX_FILES` (200) 或 `PRECACHE_MAX_FILE_BYTES` (256KB) 时不预缓存文件内容；后续 `record_step_with_hints` 找不到 hint 时调用 `capture_baseline_locked`，读到的是 bash 执行**之后**的磁盘内容。
- **设计**：
  1. 在 `Manifest` 中新增可选字段（`#[serde(default)]` 保持旧 manifest 兼容）：
     - `baseline_unavailable: BTreeSet<String>`（记录因超预算未能在首次修改前捕获原始基线的相对路径）。
  2. `WorkspaceDiff` 增加区分信息：把「新建文件（扫描前不存在）」、「修改且有预缓存 pre-content」、「修改但未预缓存（超预算）」、「删除」明确区分。
     - 对于「修改但未预缓存」：
       - **不得**把改后内容写入 `baseline/`（禁止调用 `capture_baseline_locked` 覆盖）。
       - 若该文件尚未在 `baseline_exists` 中登记，将其加入 `manifest.baseline_unavailable`（而非 `baseline_exists`）。
       - 回放 `checkout(Some(step))` 遇到目标步之前没有任何快照覆盖且文件在 `baseline_unavailable` 中时，**跳过该文件不动**（而不是误删或还原成错误版本）。
  3. 缓解 `touch` 误判：
     - `WorkspaceScanner` 在 `FileMeta` 中除 `(len, mtime)` 外，对 `len <= 1MB` 且不在预缓存里的文件在扫描时计算轻量内容哈希（例如 `std::collections::hash_map::DefaultHasher` 或 `blake3`/FNV-1a 64-bit，无新依赖可直接写 10 行 FNV-1a / SipHash）。
     - 若文件 `len` 相同且 `mtime` 变化，仅当内容哈希确实变化时才判定为 `modified`。这样 `touch` 或构建工具重写同内容不会再被误记为一步。

### 3.6 [P1 #6] 路径解析防御符号链接越界

- **现状**：`PreviewSnapshotStore::resolve` 仅做 `lexical_normalize`。
- **设计**：
  1. 在 `PreviewSnapshotStore::resolve(&self, rel_path: &Path)` 词法归一得到相对路径 `relative` 后，补充符号链接越界校验：
     - 计算 `canonical_root = fs::canonicalize(&self.workspace_root)`（若 workspace_root 尚不存在则回退词法路径）。
     - 对 `self.workspace_root.join(&relative)` 逐段检查或检查其自身及已存在的最近祖先目录：
       - 若目标路径自身存在 `symlink_metadata` 且 `file_type().is_symlink()`，解析 `fs::canonicalize(&target)`：若目标不存在（悬空软链）或 `!canonical_target.starts_with(&canonical_root)`，直接 `bail!("符号链接越出 workspace")` 拒绝。
       - 对已存在的最近祖先目录调用 `fs::canonicalize`，若 `!canonical_ancestor.starts_with(&canonical_root)`，同样直接 `bail!` 拒绝。
  2. 这样既不影响普通新建文件（目标尚未存在、父目录在工作区内），又彻底阻断通过工作区内 symlink 读写工作区外文件。

### 3.7 [P1 #7] 隔离同步磁盘 I/O，不再阻塞 Tokio async 任务与 RPC 主循环

- **改动点**：
  1. `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`：
     - `write`/`edit` 的 `ToolCallStart` 中 `capture_baseline_if_needed` 改为 `tokio::task::spawn_blocking`。
     - `write`/`edit` 的 `ToolCallEnd` 中 `record_step` 改为 `tokio::task::spawn_blocking`。
  2. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs`：
     - `handle()` 中将 `timeline`、`checkout`、`set_step_skipped` 的同步磁盘执行统一放进 `tokio::task::spawn_blocking`（`store` 已有 `Arc` 或可 clone `Arc<PreviewSnapshotStore>` 移入 closure）。
  3. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`：
     - `ensure_live_head()` 同样经 `tokio::task::spawn_blocking` 调用。

### 3.8 [P1 #8] 远端槽位与远程客户端禁用 Live Preview

- **位置**：`desktop/src/App.tsx`
- **设计**：
  - 定义派生布尔值：
    ```ts
    const effectiveLivePreviewEnabled =
      livePreviewEnabled && !isRemoteClient() && activeSlot === LOCAL_SLOT;
    ```
  - 将 `usePreviewState` 的 `enabled`、`prevLivePreviewEnabledRef` 收拾 effect、以及传给 `ThreadDetailPanel` 的 `preview.enabled` 与 `preview.props` 全部改用 `effectiveLivePreviewEnabled`。
  - 这样当用户切换到 SSH 远端槽位或使用手机/网页远程客户端时：
    - 不会渲染「实时预览」Tab；
    - 不会发出任何 `preview/*` RPC；
    - 从本地槽位切到远端槽位时，若当前停在 `preview` Tab，自动切回 `subagents` Tab。

### 3.9 [P2 #9] `write`/`edit` 步骤摘要统一使用工作区相对路径

- **位置**：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:1425-1435`
- **设计**：
  - 在 `PreviewSnapshotStore` 增加 `pub(crate) fn display_rel_path(&self, path: &Path) -> String`（复用 `resolve(path)`，成功则 `path_to_wire(&rel)`，失败则回退 `path.to_string_lossy()`）。
  - `turn_driver.rs` 构造 `summary` 时改用 `preview_store.display_rel_path(&rel)`，使 `write`/`edit` 与 `bash` 产生的摘要格式完全统一为 `更新 src/App.tsx`。

### 3.10 [P2 #10] 删除会话时清理快照目录与内存缓存

- **位置**：
  - `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
- **设计**：
  1. `ThreadStore` 新增方法 `pub(crate) fn purge_preview_store(&self, thread_id: &str, storage_root: &Path)`：
     - 从 `self.preview_stores` 锁表移除 `thread_id`；
     - 删除 `storage_root.join("preview-snapshots").join(thread_id)`（若存在；删除失败仅打 `tracing::warn!`，不阻断会话删除）。
  2. 在 `rpc/thread/lifecycle/delete.rs` 会话成功删除（`DeleteOutcome::Deleted`）后，在 `spawn_blocking` 中调用 `store.purge_preview_store(&thread_id, &storage_root)`。

### 3.11 [P2 #11] 改进自动刷新策略：避免强制销毁重建 `<iframe>` 破坏 HMR

- **现状**：`LivePreviewPanel.tsx:368` 使用 `key={state.reloadNonce}` 销毁重建 iframe；默认 `autoReload = true`，AI 每次写文件都把整个页面重载掉。
- **设计**：
  1. 在 `LivePreviewPanel.tsx` 中给 `<iframe>` 挂 `iframeRef = useRef<HTMLIFrameElement | null>(null)`，移除 `key={state.reloadNonce}`。
  2. 新增 `buildIframeSrc(baseUrl: string, reloadNonce: number): string`（放在 `desktop/src/lib/preview.ts`）：
     - 当 `reloadNonce === 0` 时直接返回 `baseUrl`（保持地址干净）；
     - 当 `reloadNonce > 0`（手动点刷新、checkout 回放、或用户开启 `autoReload` 触发刷新）时，通过 URL search param `_yi_reload=<reloadNonce>` 驱动同源/跨端口导航刷新（真正实现 `usePreviewState.ts:49` 注释所说的 cache-buster，不销毁 DOM 节点、不闪烁白屏、且绕过 WebKit HTTP 缓存）。
  3. 保留 `autoReload` 开关和默认行为（仍可按需关闭让 Vite/Next HMR 接管），同时保留手动刷新按钮始终递增 `reloadNonce`。

### 3.12 [P2 #12] 统一 URL 提取、校验与通知类型守卫

- **后端 `preview_urls.rs`**：
  1. 候选串结尾剥除常见句尾标点：`.`、`;`、`:`、`!`、`?`（循环 `trim_end_matches` 直到不再命中）。
  2. 端口校验改为 `port.parse::<u16>().is_ok_and(|p| p > 0)`（拒绝 `0` 与 `> 65535`）。
  3. 支持 `http://[::1]:<port>` 并归一化为 `http://localhost:<port>`（与 `0.0.0.0` 一致）。
- **前端 `desktop/src/lib/preview.ts`**：
  1. `validatePreviewUrl` 校验必须包含有效数字端口（`parsed.port !== ""` 且 `1..=65535`），与 CSP `http://localhost:*` / 注释及后端口径一致。
  2. 返回规范化后的 URL（将 `parsed.hostname` 统一小写、去除多余默认格式差异，例如 `http://LOCALHOST:5173/app` → `http://localhost:5173/app`），确保与 `detectedUrls` 去重一致。
- **前端 `desktop/src/hooks/useNotificationRouter.ts`**：
  1. `isPreviewStep` 补充校验：`s.files.every((f) => typeof f === "string")` 以及 `s.turn_id === null || s.turn_id === undefined || typeof s.turn_id === "string"`。

---

## 4. 任务拆分与依赖关系

全部 12 项修复可拆分为 7 个高内聚、可独立测试的任务（无跨任务循环依赖）：

1. **Task 1（P0 #1）**：更新 `main_window_csp.rs` 安全护栏测试，恢复 CI 绿灯。
2. **Task 2（P1 #6 + P2 #9 + P1 #5）**：加固 `preview_snapshot.rs` 核心存储——符号链接越界防御、相对路径显示、`baseline_unavailable` 与内容哈希防 `touch` 误判、`ensure_live_head() -> Result<bool>`。
3. **Task 3（P0 #2 + P0 #3 + P1 #7 + P2 #10）**：后端 RPC 与驱动层加固——运行中 turn 禁止倒带、`turn/start` 无条件安全回正、关开关批量回正、`spawn_blocking` 隔离 I/O、`thread/delete` 清理快照。
4. **Task 4（P1 #4 + P2 #12 后端）**：增强 `preview_urls.rs`（标点/端口/IPv6）并实现 `watch_processes` 增量 URL 探测缓存与 `process/list` 合并。
5. **Task 5（P2 #11 + P2 #12 前端）**：前端纯逻辑 `preview.ts`（强制端口、规范化返回、`buildIframeSrc`）与 `useNotificationRouter.ts` 类型守卫加固。
6. **Task 6（P0 #2 前端 + P1 #8 + P2 #11 UI）**：前端状态机与 UI 收口——`previewBus` 增加 `turnStarted` 复位回放态、`App.tsx` 远端槽位/远程客户端门控、`LivePreviewPanel.tsx` 改用 `buildIframeSrc` 替代 `key` 销毁重建。
7. **Task 7（全量验收）**：运行 `cargo fmt --all`、`main_window_csp`、`vitest` 与 `just ci` 全量验证。
