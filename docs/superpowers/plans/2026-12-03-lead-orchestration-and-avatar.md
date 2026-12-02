# Lead Agent 会话编排、双向通信与自定义头像实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为项目组长（Lead Agent）落地三项能力：(1) 创建/关闭/删除本项目普通会话；(2) 普通会话与组长全异步双向通信 + 可配置的防乒乓熔断上限（集成到「设置 → 实验功能」页）；(3) 侧栏组长可定制 Emoji 头像（存 `ThreadMeta`，远程 SSH 自动同步）。

**Architecture:** 采用双通道 + 主循环集中裁决。上行通道 `LeadInbox` 由 `broadcast` 改为带 `oneshot` 入队回执的 `mpsc`（容量 64）；新增下行通道 `LeadActionInbox`（`mpsc` 容量 64），由组长工具发送 `LeadActionRequest` 并等待 `oneshot` 回执，主循环独占 `Receiver` 并在 `tokio::select!` 中统一操作 `threads`、`ThreadStore`、`auto_exchange_counts` 熔断计数与通知广播。头像作为 `ThreadMeta.avatar: Option<String>` 落盘，通过 `thread/setAvatar` RPC 与 `thread/avatarChanged` 广播同步所有客户端。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-flags`, `tokio`, `serde_json`, `ts-rs`, `unicode-segmentation`), TypeScript/React (`desktop`, Vitest, Tailwind CSS), `just bindings` 生成 TS 协议类型。

**Global Constraints:**
- 严禁在 `main` 分支直接修改；在独立 worktree 分支开发。
- 主循环 `tokio::select!` 内绝不对 `prompt_tx` 调用 `send().await`；所有投递使用 `try_send`，队列满即返回明确错误。
- `thread_summary_json` 与 `thread_summary_json_with_status` 保持字段逐字一致（前者委托后者，确保 `avatar` 仅在 `Some` 时下发）。
- 新增 `Notification::AvatarChanged` 后必须运行 `just bindings` 更新 `desktop/src/lib/generated/`，保证 `just bindings-check` 通过。
- 新增 `thread/setAvatar` 后必须同步更新 `rpc/thread/settings/mod.rs` 的 `owns()` 与 `rpc/thread_methods_baseline.txt`。
- 所有 Rust 改动提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`；合并前全量通过 `just ci`。
- 非目标（绝不实现）：不转正 `lead_agent` flag、不做阻塞式 `ask_lead`、不允许组长操作看板卡片（`driver_project.is_some()`）、不在聊天区顶部新增会话 header。

---

## 文件结构总览

| 路径 | 职责 |
|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` | 新增 `LEAD_MAX_AUTO_EXCHANGES_KEY`、默认/范围常量与 `load`/`save` helper |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs` | `ui/settings/read` 与 `ui/settings/write` 读写与校验 `lead_max_auto_exchanges` |
| `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` | `LeadInbox` 改为带回执 `mpsc`；新增 `LeadActionInbox`、`LeadActionRequest`、4 个组长写工具、`LEAD_SYSTEM_PROMPT` 更新 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead.rs` | 归属校验 `validate_lead_target_thread`、熔断计数器 `LeadExchangeGuard` |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs` | 抽出可复用的 `delete_thread_core` 与 `close_thread_core` helper |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs` | 泛化冷/热投递逻辑，供 `deliver_to_lead` 与 `lead_send_message` 共用 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` | 主循环新增 `lead_action_rx` 分支、`auto_exchange_counts` 状态、更新 `lead_rx` 分支回填 receipt |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs` | 用户 `turn/start` 成功后重置 `auto_exchange_counts` |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs` | 透传 `lead_action_inbox`，当 `lead_enabled && is_lead` 时注册 4 个写工具 |
| `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` | `ThreadMeta.avatar`、`is_valid_avatar`、`ThreadStore::set_avatar` |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` | 新增 `Notification::AvatarChanged` 及其 `thread_key()` / `delivery()` 分支 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs` | `thread_summary_json_with_status` 条件下发 `"avatar"` |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs` | `owns()` 与 `thread/setAvatar` handler |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt` | 登记 `thread/setAvatar` |
| `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` | 更新 `lead_agent` summary 文案 |
| `desktop/src/lib/generated/` | 由 `just bindings` 自动刷新 `Notification*.ts` |
| `desktop/src/lib/protocol.ts` | `ThreadSummary` 新增 `avatar?: string` |
| `desktop/src/components/LeadAvatar.tsx` | 默认 `🧭`、支持 `avatar` prop、`bg-raised ring-1 ring-line` 样式 |
| `desktop/src/components/LeadAvatarPicker.tsx` | 新建：30 个精选 emoji 网格 + 自定义输入 + 恢复默认 |
| `desktop/src/components/ThreadSidebar.tsx` | 组长头像按钮触发 `Popover` + `LeadAvatarPicker`，阻止冒泡 |
| `desktop/src/hooks/useNotificationRouter.ts` | 监听 `thread/avatarChanged` 就地更新 `threads` |
| `desktop/src/App.tsx` | `onSetLeadAvatar` 乐观更新 + `thread/setAvatar` RPC + 失败回滚 |
| `desktop/src/components/SettingsFlagsTab.tsx` | `lead_agent` 条目下内联「双向自动交互上限（次）」数字输入 |
| `desktop/src/lib/toolSummary.ts` | 5 个组长/通信工具的中文摘要标签 |
| `docs/project-management/{yi-agent-app-server,desktop,README}.md` | 同步进度与计数 |

---

### Task 1: `settings_store` 增加 `lead_max_auto_exchanges` 持久化与范围校验

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`

**Interfaces:**
- `pub const LEAD_MAX_AUTO_EXCHANGES_KEY: &str = "lead_max_auto_exchanges";`
- `pub const DEFAULT_LEAD_MAX_AUTO_EXCHANGES: u32 = 6;`
- `pub const MIN_LEAD_MAX_AUTO_EXCHANGES: u32 = 1;`
- `pub const MAX_LEAD_MAX_AUTO_EXCHANGES: u32 = 50;`
- `pub fn parse_lead_max_auto_exchanges(value: &serde_json::Value) -> Option<u32>`
- `pub fn load_lead_max_auto_exchanges(workdir: &Path) -> u32`
- `pub fn save_lead_max_auto_exchanges(workdir: &Path, limit: u32) -> std::io::Result<()>`

- [ ] **Step 1: 在 `settings_store.rs` 测试模块末尾编写失败测试**

```rust
#[test]
fn lead_max_auto_exchanges_defaults_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        load_lead_max_auto_exchanges(dir.path()),
        DEFAULT_LEAD_MAX_AUTO_EXCHANGES
    );

    save_lead_max_auto_exchanges(dir.path(), 12).unwrap();
    assert_eq!(load_lead_max_auto_exchanges(dir.path()), 12);

    // 越界或非法 JSON 值回落默认值
    let pref = dir.path().join(".yi-agent").join("preferences.json");
    std::fs::write(&pref, r#"{"lead_max_auto_exchanges": 0}"#).unwrap();
    assert_eq!(
        load_lead_max_auto_exchanges(dir.path()),
        DEFAULT_LEAD_MAX_AUTO_EXCHANGES
    );
    std::fs::write(&pref, r#"{"lead_max_auto_exchanges": 51}"#).unwrap();
    assert_eq!(
        load_lead_max_auto_exchanges(dir.path()),
        DEFAULT_LEAD_MAX_AUTO_EXCHANGES
    );
    std::fs::write(&pref, r#"{"lead_max_auto_exchanges": "10"}"#).unwrap();
    assert_eq!(
        load_lead_max_auto_exchanges(dir.path()),
        DEFAULT_LEAD_MAX_AUTO_EXCHANGES
    );
}

#[test]
fn parse_lead_max_auto_exchanges_validates_bounds() {
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(1)), Some(1));
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(50)), Some(50));
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(0)), None);
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(51)), None);
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(-1)), None);
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(6.5)), None);
    assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!("6")), None);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib settings_store::tests::lead_max_auto_exchanges`
Expected: 编译失败（未定义常量与函数）。

- [ ] **Step 3: 实现常量与 `parse` / `load` / `save`**

在 `settings_store.rs` 合适位置（`FONT_SCALE_*` 下方）添加：

```rust
/// 组长与普通会话连续自动双向交互上限的 preferences 键。
pub const LEAD_MAX_AUTO_EXCHANGES_KEY: &str = "lead_max_auto_exchanges";
pub const DEFAULT_LEAD_MAX_AUTO_EXCHANGES: u32 = 6;
pub const MIN_LEAD_MAX_AUTO_EXCHANGES: u32 = 1;
pub const MAX_LEAD_MAX_AUTO_EXCHANGES: u32 = 50;

/// 校验并解析 JSON 中的 `lead_max_auto_exchanges`：仅接受 `1..=50` 的整数。
pub fn parse_lead_max_auto_exchanges(value: &serde_json::Value) -> Option<u32> {
    let raw = value.as_u64()?;
    let n = u32::try_from(raw).ok()?;
    (MIN_LEAD_MAX_AUTO_EXCHANGES..=MAX_LEAD_MAX_AUTO_EXCHANGES)
        .contains(&n)
        .then_some(n)
}

/// 读取连续自动交互上限；缺文件、坏文件或越界一律回落默认值 6。
pub fn load_lead_max_auto_exchanges(workdir: &Path) -> u32 {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return DEFAULT_LEAD_MAX_AUTO_EXCHANGES;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return DEFAULT_LEAD_MAX_AUTO_EXCHANGES;
    };
    value
        .get(LEAD_MAX_AUTO_EXCHANGES_KEY)
        .and_then(parse_lead_max_auto_exchanges)
        .unwrap_or(DEFAULT_LEAD_MAX_AUTO_EXCHANGES)
}

/// 写入连续自动交互上限（调用方须先经 `parse_lead_max_auto_exchanges` 校验）。
pub fn save_lead_max_auto_exchanges(workdir: &Path, limit: u32) -> std::io::Result<()> {
    read_write_key(
        workdir,
        LEAD_MAX_AUTO_EXCHANGES_KEY,
        Some(serde_json::Value::Number(serde_json::Number::from(limit))),
    )
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib settings_store::tests`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs
git commit -m "feat(app-server): persist lead_max_auto_exchanges in settings_store"
```

---

### Task 2: `ui/settings/read` 与 `ui/settings/write` 接入 `lead_max_auto_exchanges`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/`（在现有 `ui/settings` 测试所在文件中追加）

- [ ] **Step 1: 定位现有 `ui/settings/read` 测试文件**

Run: `rg -l "ui/settings/read" yi-agent-rs/crates/yi-agent-app-server/src/`

- [ ] **Step 2: 编写失败的 RPC 测试**

在对应测试文件追加两个测试：
1. `ui_settings_read_and_write_lead_max_auto_exchanges`：首次 `ui/settings/read` 返回 `lead_max_auto_exchanges == 6`；调用 `ui/settings/write` 写 `{ "lead_max_auto_exchanges": 15 }` 返回 `ok: true`；再次 `ui/settings/read` 返回 `15`。
2. `ui_settings_write_rejects_out_of_range_lead_max_auto_exchanges`：分别传入 `0`、`51`、`"10"`、`-3`，均返回 RPC 错误 `-32602`，且磁盘值保持原状。

- [ ] **Step 3: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server ui_settings_read_and_write_lead_max_auto_exchanges`
Expected: FAIL（响应中无 `lead_max_auto_exchanges` 键）。

- [ ] **Step 4: 在 `rpc/ui.rs` 实现读写**

1. 在 `"ui/settings/read"` 分支加载并返回：
```rust
let lead_max_auto_exchanges =
    crate::settings_store::load_lead_max_auto_exchanges(workdir);
```
并在 `json!({ ... })` 中加入：
```rust
crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY: lead_max_auto_exchanges,
```

2. 在 `"ui/settings/write"` 分支（与 `font_scales`、`dynamic_island` 并列的校验逻辑处）添加：
```rust
if let Some(raw_limit) = req
    .params
    .get(crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY)
{
    let Some(limit) = crate::settings_store::parse_lead_max_auto_exchanges(raw_limit) else {
        write_response(
            state.hub,
            state.client,
            err_response(
                id,
                RpcError::invalid_params(format!(
                    "{} must be an integer between {} and {}",
                    crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY,
                    crate::settings_store::MIN_LEAD_MAX_AUTO_EXCHANGES,
                    crate::settings_store::MAX_LEAD_MAX_AUTO_EXCHANGES,
                )),
            ),
        )
        .await?;
        return Ok(Flow::Continue);
    };
    let workdir = state.theme_handle.workdir();
    if let Err(error) = crate::settings_store::save_lead_max_auto_exchanges(workdir, limit) {
        write_response(
            state.hub,
            state.client,
            err_response(id, RpcError::internal(error.to_string())),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    write_response(
        state.hub,
        state.client,
        ok_response(
            id,
            json!({
                "ok": true,
                crate::settings_store::LEAD_MAX_AUTO_EXCHANGES_KEY: limit,
            }),
        ),
    )
    .await?;
    return Ok(Flow::Continue);
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server ui_settings_`
Expected: PASS。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/
git commit -m "feat(app-server): expose lead_max_auto_exchanges via ui/settings RPC"
```

---

### Task 3: `LeadActionInbox` 通道类型 + 归属校验 + 熔断计数结构 + 主循环分支骨架

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/session_driver_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/*.rs`（透传 `lead_action_inbox` 默认值）

**Interfaces:**
- `pub enum LeadActionKind`:
  - `CreateThread { title: Option<String>, initial_message: Option<String> }`
  - `CloseThread { thread_id: String }`
  - `DeleteThread { thread_id: String }`
  - `SendMessage { thread_id: String, message: String }`
- `pub struct LeadActionRequest { pub project_key: String, pub from_lead_thread_id: String, pub kind: LeadActionKind, pub reply: oneshot::Sender<Result<String, String>> }`
- `#[derive(Clone)] pub struct LeadActionInbox`（内部 `mpsc::Sender<LeadActionRequest>` + `Arc<StdMutex<Option<mpsc::Receiver<LeadActionRequest>>>>`，这样现有 `LeadActionInbox::new()` 与 `take_receiver()` 签名干净、零测试破坏）
- `pub const LEAD_ACTION_TIMEOUT: Duration = Duration::from_secs(15);`
- `pub(crate) struct LeadExchangeGuard`（封装 `HashMap<(String, String), u32>`，提供 `check(project_key, thread_id, limit) -> Result<(), String>`、`increment(project_key, thread_id)`、`reset_thread(project_key, thread_id)`、`reset_project(project_key)`）
- `pub(crate) fn validate_lead_target_thread(store: &ThreadStore, project_key: &str, thread_id: &str) -> Result<ThreadMeta, String>`

- [ ] **Step 1: 编写失败单测（`server/driver/lead.rs` 与 `lead.rs`）**

在 `server/driver/lead.rs` 增加 `#[cfg(test)] mod tests`：
1. `exchange_guard_blocks_at_limit_and_resets_per_thread_and_per_project`：
   - limit=2 时，两次 `check`+`increment` 通过，第 3 次 `check` 返回 `Err`，错误文案包含 `已达到组长与该会话的连续自动交互上限（2 次）`。
   - `reset_thread("p1", "t1")` 后 `("p1", "t1")` 可再次通过，而 `("p1", "t2")` 仍保持原计数。
   - `reset_project("p1")` 清空 `"p1"` 下全部键，不影响 `"p2"`。
2. `validate_lead_target_thread_rejects_lead_kanban_and_other_project`：
   - 同项目普通会话 → `Ok(meta)`
   - 组长自身（`role == Some("lead")`）→ `Err`（含「组长」）
   - 看板卡片（`driver_project.is_some()`）→ `Err`（含「看板卡片」）
   - 另一项目的会话 → `Err`（含「不属于当前项目」或不存在）

在 `lead.rs` 单测中增加：
3. `lead_action_inbox_round_trip_and_closed_error`：`send_and_wait` 正常收到主循环回复；receiver drop 后立即返回明确错误；超过自定义短超时返回超时错误。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib exchange_guard_blocks_at_limit`
Expected: 编译失败。

- [ ] **Step 3: 实现 `LeadActionInbox`、`LeadExchangeGuard`、`validate_lead_target_thread`**

在 `lead.rs` 添加 `LeadActionKind`、`LeadActionRequest`、`LeadActionInbox`：
```rust
pub const LEAD_ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Debug)]
pub enum LeadActionKind {
    CreateThread {
        title: Option<String>,
        initial_message: Option<String>,
    },
    CloseThread {
        thread_id: String,
    },
    DeleteThread {
        thread_id: String,
    },
    SendMessage {
        thread_id: String,
        message: String,
    },
}

pub struct LeadActionRequest {
    pub project_key: String,
    pub from_lead_thread_id: String,
    pub kind: LeadActionKind,
    pub reply: tokio::sync::oneshot::Sender<Result<String, String>>,
}

#[derive(Clone)]
pub struct LeadActionInbox {
    tx: tokio::sync::mpsc::Sender<LeadActionRequest>,
    rx: std::sync::Arc<std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<LeadActionRequest>>>>,
}

impl LeadActionInbox {
    pub fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Self {
            tx,
            rx: std::sync::Arc::new(std::sync::Mutex::new(Some(rx))),
        }
    }

    pub fn take_receiver(&self) -> Option<tokio::sync::mpsc::Receiver<LeadActionRequest>> {
        self.rx.lock().ok()?.take()
    }

    pub async fn send_and_wait(
        &self,
        project_key: String,
        from_lead_thread_id: String,
        kind: LeadActionKind,
    ) -> Result<String, String> {
        self.send_and_wait_with_timeout(project_key, from_lead_thread_id, kind, LEAD_ACTION_TIMEOUT)
            .await
    }

    pub async fn send_and_wait_with_timeout(
        &self,
        project_key: String,
        from_lead_thread_id: String,
        kind: LeadActionKind,
        timeout: std::time::Duration,
    ) -> Result<String, String> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let req = LeadActionRequest {
            project_key,
            from_lead_thread_id,
            kind,
            reply: reply_tx,
        };
        match self.tx.try_send(req) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                return Err("组长动作队列已满，请稍后重试。".to_string());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                return Err("组长动作通道未连接（服务已关闭）。".to_string());
            }
        }
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("组长动作执行中断，未收到主循环回执。".to_string()),
            Err(_) => Err("组长动作执行超时（超过 15 秒未收到回执）。".to_string()),
        }
    }
}

impl Default for LeadActionInbox {
    fn default() -> Self {
        Self::new()
    }
}
```

在 `server/driver/lead.rs` 添加 `LeadExchangeGuard` 与 `validate_lead_target_thread`：
```rust
#[derive(Default)]
pub(crate) struct LeadExchangeGuard {
    counts: std::collections::HashMap<(String, String), u32>,
}

impl LeadExchangeGuard {
    pub(crate) fn check(&self, project_key: &str, thread_id: &str, limit: u32) -> Result<(), String> {
        let current = self
            .counts
            .get(&(project_key.to_string(), thread_id.to_string()))
            .copied()
            .unwrap_or(0);
        if current >= limit {
            return Err(format!(
                "已达到组长与该会话的连续自动交互上限（{limit} 次），为防止循环已暂停自动投递，请等待用户介入。"
            ));
        }
        Ok(())
    }

    pub(crate) fn increment(&mut self, project_key: &str, thread_id: &str) {
        let entry = self
            .counts
            .entry((project_key.to_string(), thread_id.to_string()))
            .or_insert(0);
        *entry = entry.saturating_add(1);
    }

    pub(crate) fn reset_thread(&mut self, project_key: &str, thread_id: &str) {
        self.counts
            .remove(&(project_key.to_string(), thread_id.to_string()));
    }

    pub(crate) fn reset_project(&mut self, project_key: &str) {
        self.counts.retain(|(pk, _), _| pk != project_key);
    }
}

pub(crate) fn validate_lead_target_thread(
    store: &crate::thread_store::ThreadStore,
    project_key: &str,
    thread_id: &str,
) -> Result<crate::thread_store::ThreadMeta, String> {
    let Some(meta) = store
        .read_meta(thread_id)
        .map_err(|e| format!("读取目标会话元数据失败：{e}"))?
    else {
        return Err(format!("会话 {thread_id} 不存在或不属于当前项目。"));
    };
    let meta_pk = crate::thread_store::ThreadStore::new(Path::new(&meta.cwd)).project_key();
    if meta_pk != project_key {
        return Err(format!("会话 {thread_id} 不属于当前项目，禁止跨项目操作。"));
    }
    if crate::thread_store::is_lead_meta(&meta) {
        return Err("不能对项目组长会话自身执行该操作。".to_string());
    }
    if meta.driver_project.is_some() {
        return Err(format!("会话 {thread_id} 是看板卡片会话，禁止由组长直接操作。"));
    }
    Ok(meta)
}
```

- [ ] **Step 4: 把 `lead_action_inbox: LeadActionInbox` 接入 `ServeOptions` / 主循环 `select!`**

在 `server/transport/mod.rs`：
- `ServeOptions` 新增 `pub lead_action_inbox: crate::lead::LeadActionInbox`（所有构造点补 `lead_action_inbox: crate::lead::LeadActionInbox::new()`）。
- `serve()` 中取 `let mut lead_action_rx = lead_action_inbox.take_receiver();` 与 `let mut lead_exchange_guard = crate::server::driver::lead::LeadExchangeGuard::default();`。
- 在 `tokio::select!` 中增加分支（当 `lead_action_rx` 为 `Some` 时 poll，先占位回复 `Err("not implemented".into())`，后续 Task 5–8 填充）：
```rust
Some(req) = async {
    match lead_action_rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
} => {
    if !crate::lead_gate::is_lead_agent_enabled(Some(&lead_gate)) {
        let _ = req.reply.send(Err("lead_agent 开关已关闭，操作已拒绝。".to_string()));
        continue;
    }
    let _ = req.reply.send(Err("lead action handler not yet wired".to_string()));
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib exchange_guard validate_lead_target_thread lead_action_inbox`
Expected: PASS，且 `cargo check -p yi-agent-app-server --all-targets` 零错误。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): add LeadActionInbox, target validator, and exchange guard"
```

---

### Task 4: 抽取 `close_thread_core` 与 `delete_thread_core` 共享 helper

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`

**Design:**
把 `thread/delete` 中「中断活跃轮并等落盘 → 释放运行态」与「删磁盘文件 + 清理附件/分组/worktree + 广播 `listChanged`」拆成两个 `pub(crate)` helper，不改变现有 `thread/delete` RPC 的任何行为：
- `pub(crate) async fn close_thread_runtime(ctx, thread_id, wait_timeout) -> Result<bool, String>`：返回该会话关闭前是否非 Idle（供决定是否广播 `thread/status/updated` Idle）；有活跃轮先 `interrupt_and_wait_for_persist`（带 5s 超时保护），随后 `paused.stop()`、移除 `threads` / `pending_activation` / `thread_roots.detach()` / `stop_thread_watches` / `view_frames.remove` / `detach_unused_runtimes`；**不删磁盘文件**。冷会话幂等返回 `Ok(false)`。
- `pub(crate) async fn delete_thread_core(ctx, thread_id, force) -> Result<DeleteOutcome, RpcError>`：供 `thread/delete` RPC 与 `lead_delete_thread` 共用。

- [ ] **Step 1: 阅读 `rpc/thread/lifecycle/delete.rs` 完整删除路径（行 70–310）**

确认每一步副作用（`side_bridge`、子代理检查/取消、`interrupt_and_wait_for_persist`、`store.delete`、`paused.stop`、`threads.remove`、`pending_activation`、`thread_roots.detach`、`stop_thread_watches`、`view_frames`、`detach_unused_runtimes`、`group_store::remove_thread`、`attachments::remove_attachments`、`uploads.drop_thread`、worktree reclaim、`thread/listChanged`）。

- [ ] **Step 2: 重构提取 `close_thread_runtime` 与 `delete_thread_core`**

确保：
1. `close_thread_runtime` 在调用 `interrupt_and_wait_for_persist` 时用 `tokio::time::timeout(Duration::from_secs(5), ...)` 包裹；超时记录 `tracing::warn!` 并继续释放运行态，避免主循环被卡死。
2. `delete_thread_core` 保持严格顺序：**先等 writer 落盘，再删磁盘文件**；`force = true` 时不阻断于子代理确认。
3. 现有 `"thread/delete"` 分支直接调用 `delete_thread_core` 并映射返回值到现有 JSON 响应。

- [ ] **Step 3: 跑现有 `thread_lifecycle` 全部测试确认零回归**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server thread_lifecycle`
Expected: 全部 PASS。

- [ ] **Step 4: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs
git commit -m "refactor(app-server): extract close_thread_runtime and delete_thread_core helpers"
```

---

### Task 5: 实现 `lead_create_thread` 工具与主循环处理

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Tool Schema:**
- name: `lead_create_thread`
- parameters: `{ title?: string, initial_message?: string }`（均为可选）
- metadata: `ToolMetadata::new().with_read_only(false).with_requires_confirmation(false).with_source(ToolSource::Extension { name: "lead".into() })`

**主循环行为:**
1. 由 `project_key` 反推项目根 `cwd = project_root_of(&req.project_key)`。
2. 用 `ThreadStore::new(&cwd)` 建新普通会话（`ThreadMode::Normal`，非组长）；若传入非空 `title`，调用 `store.rename(&thread_id, title.trim())`。
3. 若传入非空 `initial_message`：
   - 构建并启动普通会话（`with_session_is_lead(false, ...)` + `start_thread_core` + `prepare_turn_core`），投递 `[来自项目组长] {initial_message}`（`display_text` 相同）；
   - 成功投递后 `lead_exchange_guard.increment(&req.project_key, &thread_id)`，并 `store.mark_input(&thread_id)`。
4. 广播 `Notification::ListChanged {}`。
5. 通过 `req.reply` 返回含 `thread_id` 与 `title` 的 JSON 文本（如 `{"thread_id":"...","title":"..."}`）。

- [ ] **Step 1: 在 `server/tests/lead.rs` 编写失败测试**

添加两个集成测试：
1. `lead_create_thread_creates_normal_thread_and_broadcasts_list_changed`：发送 `LeadActionKind::CreateThread { title: Some("排查构建".into()), initial_message: None }`，验证返回 `thread_id` 与标题，磁盘 meta `role.is_none()`、`driver_project.is_none()`、`title == Some("排查构建")`，且订阅客户端收到 `thread/listChanged`。
2. `lead_create_thread_with_initial_message_starts_turn_with_prefix`：传入 `initial_message: Some("请检查 cargo test".into())`，验证普通会话启动并收到前缀 `[来自项目组长] 请检查 cargo test` 的用户消息，且熔断计数初始化为 1。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_create_thread_`
Expected: FAIL。

- [ ] **Step 3: 在 `lead.rs` 实现 `LeadCreateThreadTool`，在 `transport/mod.rs` 接入 `CreateThread` 分支**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_create_thread_`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): implement lead_create_thread tool and handler"
```

---

### Task 6: 实现 `lead_close_thread` 工具与主循环处理

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Tool Schema:**
- name: `lead_close_thread`
- parameters: `{ thread_id: string }`（必填）
- 行为：先 `validate_lead_target_thread`，再调用 Task 4 的 `close_thread_runtime`；若关闭前原状态非 Idle，广播 `Notification::ThreadStatusUpdated { thread_id, status: ThreadStatus::Idle }`；磁盘 meta 与 jsonl 完整保留；对已处于冷态的同项目普通会话幂等成功。

- [ ] **Step 1: 在 `server/tests/lead.rs` 编写失败测试**

添加三个测试：
1. `lead_close_thread_releases_runtime_and_preserves_history`：活跃普通会话调用 `CloseThread`，验证运行态已从 `threads` 移除、收到 `thread/status/updated`（Idle）、磁盘 meta 与 jsonl 仍在。
2. `lead_close_thread_is_idempotent_on_cold_thread`：对未加载进内存的普通会话调用 `CloseThread`，返回 `Ok`。
3. `lead_close_thread_rejects_lead_self_and_kanban_card`：对组长自身与看板卡片调用返回 `Err`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_close_thread_`
Expected: FAIL。

- [ ] **Step 3: 在 `lead.rs` 实现 `LeadCloseThreadTool`，在 `transport/mod.rs` 接入 `CloseThread` 分支**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_close_thread_`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): implement lead_close_thread tool and handler"
```

---

### Task 7: 实现 `lead_delete_thread` 工具与主循环处理

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Tool Schema:**
- name: `lead_delete_thread`
- parameters: `{ thread_id: string }`（必填）
- 行为：先 `validate_lead_target_thread`，再调用 `delete_thread_core(..., force = true)`，随后 `lead_exchange_guard.reset_thread(&req.project_key, &thread_id)`；`delete_thread_core` 已广播 `thread/listChanged`。

- [ ] **Step 1: 在 `server/tests/lead.rs` 编写失败测试**

添加两个测试：
1. `lead_delete_thread_removes_meta_and_broadcasts_list_changed`：删除普通会话后 `store.exists(&tid) == false`，客户端收到 `thread/listChanged`，熔断计数被清理。
2. `lead_delete_thread_rejects_lead_self_kanban_and_other_project`：三类非法目标均返回 `Err` 且目标文件未被删。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_delete_thread_`
Expected: FAIL。

- [ ] **Step 3: 在 `lead.rs` 实现 `LeadDeleteThreadTool`，在 `transport/mod.rs` 接入 `DeleteThread` 分支**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_delete_thread_`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): implement lead_delete_thread tool and handler"
```

---

### Task 8: 实现 `lead_send_message` 与泛化冷/热投递 helper

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Design:**
在 `launcher.rs` 中将 `deliver_to_lead` 的核心逻辑泛化为：
```rust
pub(crate) async fn deliver_prompt_to_thread(
    &mut self,
    cwd: &Path,
    thread_id: &str,
    is_lead_target: bool,
    text: String,
) -> Result<(), String>
```
关键语义：
- 热路径：`session.prompt_tx.try_send(...)`。若 `TrySendError::Full(_)`，返回 `Err("目标会话消息队列已满，投递失败，请稍后重试。".into())`（**不再静默丢弃**）；若 `Closed(_)`，返回 `Err(...)`；成功后 `session.store.mark_input(thread_id)`。
- 冷路径：`with_session_is_lead(is_lead_target && lead_enabled, ...)` 建空 agent → `store.load` 恢复历史与 token 用量 → `apply_session`（就地替换保留 `Arc`）→ `start_thread_core` → `prepare_turn_core` → 投递 → `mark_input`。
- `deliver_to_lead` 与 `lead_send_message` 都复用 `deliver_prompt_to_thread`。
- `lead_send_message` 流程：`validate_lead_target_thread` → 读取 `load_lead_max_auto_exchanges(theme.workdir())` → `lead_exchange_guard.check` → `deliver_prompt_to_thread(cwd, thread_id, false, format!("[来自项目组长] {message}"))` → 成功则 `lead_exchange_guard.increment`。

- [ ] **Step 1: 在 `server/tests/lead.rs` 编写失败测试**

添加四个测试：
1. `lead_send_message_wakes_cold_thread_and_preserves_history`：对历史已落盘但未加载进内存的普通会话发消息，验证历史消息保留、新消息带 `[来自项目组长] ` 前缀并触发新一轮。
2. `lead_send_message_delivers_to_hot_thread`：对已打开的普通会话发消息，走热路径成功投递。
3. `lead_send_message_returns_error_when_queue_full`：塞满 `prompt_tx`（容量 8）后发送，返回 `Err`（包含「队列已满」），且**不增加**熔断计数。
4. `lead_send_message_trips_circuit_breaker_at_configured_limit`：通过 `save_lead_max_auto_exchanges(workdir, 2)` 设为 2，连续发送两次成功，第 3 次返回熔断错误文案。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_send_message_`
Expected: FAIL。

- [ ] **Step 3: 重构 `launcher.rs` 并实现 `LeadSendMessageTool` + 主循环 `SendMessage` 分支**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_send_message_`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): implement lead_send_message with cold/hot delivery and circuit breaker"
```

---

### Task 9: 升级 `ask_lead` 为带回执 `mpsc` + 熔断联防 + 用户 `turn/start` 重置钩子

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`（`AppState` 透传 `&mut LeadExchangeGuard`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`（用户删会话时也清理计数）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` & `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Design:**
1. `LeadInbox` 改为内部 `mpsc::Sender<LeadEnvelope>` + `Arc<StdMutex<Option<mpsc::Receiver<LeadEnvelope>>>>`（保留 `LeadInbox::new()` 零参数构造，全部既有夹具无需改调用点；主循环改用 `lead_inbox.take_receiver()`，原 `subscribe()` 删除或仅在单测迁移为 `take_receiver()`）。
2. `LeadEnvelope` 新增 `pub reply: Option<tokio::sync::oneshot::Sender<Result<(), String>>>`（`Debug`/`Clone` 手动或去掉 `Clone`，单测按需调整）。
3. `AskLeadTool::execute`：
   - 工具描述更新为：「向本项目组长发送一条异步汇报或确认请求，消息入队后立即返回，不阻塞等待。如果需要等组长答复，可以先结束本轮，组长回复时会自动唤醒本会话。」
   - `deliver_and_wait` 发送带 `reply` 的 `LeadEnvelope`，等待 `oneshot`（15s 超时）；`Ok(())` 返回成功文本，`Err(msg)` 返回 `ToolResult::error(msg)`。
4. 主循环 `lead_rx` 分支：
   - 查 `lead_gate`（关闭则回 `Err("lead_agent 开关已关闭")`）；
   - 读取 `limit = load_lead_max_auto_exchanges(theme.workdir())`，调 `lead_exchange_guard.check(&envelope.project_key, &envelope.from_thread_id, limit)`（超限则回 `Err(熔断文案)`）；
   - 调 `deliver_to_lead`（队列满返回 `Err`）；
   - 成功则 `lead_exchange_guard.increment(&envelope.project_key, &envelope.from_thread_id)`，回 `Ok(())`。
5. 重置钩子：
   - `rpc/turn.rs` 中 `"turn/start"` 成功投递后：读取目标会话 meta，若是组长会话则 `lead_exchange_guard.reset_project(&project_key)`，若是普通会话则 `lead_exchange_guard.reset_thread(&project_key, &thread_id)`。
   - `rpc/thread/lifecycle/delete.rs` 删除成功后也调 `reset_thread`。

- [ ] **Step 1: 在 `server/tests/lead.rs` 编写失败测试**

添加三个测试：
1. `ask_lead_returns_error_on_circuit_breaker_and_resets_on_user_turn_start`：设上限 2，`ask_lead` + `lead_send_message` 累计 2 次后第 3 次 `ask_lead` 返回 `ToolResult::error` 且含熔断文案；用户对该普通会话发 `turn/start` 后再次 `ask_lead` 成功。
2. `user_turn_start_on_lead_resets_all_threads_in_project`：普通会话 A、B 均触顶；用户对组长发 `turn/start` 后 A、B 均恢复可自动投递。
3. `ask_lead_returns_error_when_lead_queue_full`：组长 `prompt_tx` 满时 `ask_lead` 返回 `ToolResult::error` 而非静默成功。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server ask_lead_returns_error_`
Expected: FAIL。

- [ ] **Step 3: 改造 `LeadInbox` / `AskLeadTool` / 主循环 `lead_rx` / `turn/start` 重置钩子**

- [ ] **Step 4: 运行全量 lead 与 app-server 单元测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead`
Expected: PASS（含旧 `lead.rs` 与 `server/tests/lead.rs` 全部通过）。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): upgrade ask_lead to mpsc with receipt and bidirectional circuit breaker"
```

---

### Task 10: 装配注册 4 个写工具 + 更新 `LEAD_SYSTEM_PROMPT` 与 `yi-agent-flags` 描述

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs`

- [ ] **Step 1: 在 `server/tests/assembly.rs` 编写失败测试**

添加测试 `lead_thread_registers_orchestration_tools_only_when_flag_enabled`：
- `is_lead = true` 且 `lead_gate = true`：注册表包含 `lead_create_thread`、`lead_close_thread`、`lead_delete_thread`、`lead_send_message`，且均 `requires_confirmation == false`、`read_only == false`，不包含 `ask_lead`。
- `is_lead = true` 且 `lead_gate = false`：4 个工具均不注册。
- `is_lead = false` 且 `lead_gate = true`：不包含这 4 个工具，仅包含 `ask_lead`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server lead_thread_registers_orchestration_tools`
Expected: FAIL。

- [ ] **Step 3: 修改 `assembly.rs`、`lead.rs`、`registry.rs`**

1. `assembly.rs`：`build_runtime_tooling` 透传 `lead_action_inbox: crate::lead::LeadActionInbox`；在 `if lead_enabled && is_lead` 块内注册：
   - `LeadCreateThreadTool::new(lead_action_inbox.clone(), project_key.clone(), thread_id.to_string())`
   - `LeadCloseThreadTool::new(lead_action_inbox.clone(), project_key.clone(), thread_id.to_string())`
   - `LeadDeleteThreadTool::new(lead_action_inbox.clone(), project_key.clone(), thread_id.to_string())`
   - `LeadSendMessageTool::new(lead_action_inbox, project_key, thread_id.to_string())`
2. `lead.rs` 更新 `LEAD_SYSTEM_PROMPT`：
```rust
pub const LEAD_SYSTEM_PROMPT: &str = "\
你是当前项目的常驻组长（Project Lead）。\n\
职责：跨本项目的普通会话与看板卡片汇总进展、回答项目全局问题、沉淀长期决策与跨会话约定，并在需要时编排本项目的普通会话。\n\
工具规范：\n\
- 使用 lead_list_threads 与 lead_read_thread 按需只读查看本项目会话与看板卡片，不要臆测未读内容。\n\
- 使用 lead_remember 记录不可再生的决策理由与长期约定，使用 lead_recall 按需检索；不要把可从会话现算的瞬时状态写入记忆。\n\
- 可使用 lead_create_thread、lead_send_message、lead_close_thread、lead_delete_thread 编排本项目的普通会话，但禁止操作看板卡片会话。\n\
- 所有会话间通信均为异步投递：发出消息或派发任务后不必空等；避免与同一会话反复来回确认，触及连续自动交互上限时应暂停并交由用户介入。";
```
3. `yi-agent-flags/src/registry.rs` 更新 `LEAD_AGENT_FLAG` 的 `summary`：
```rust
summary: "组长（lead agent）：项目级常驻协调会话，可查看会话与看板、编排普通会话、双向异步沟通并记录决策",
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server assembly && cargo test -p yi-agent-flags`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/ yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(app-server): register lead orchestration tools and update prompt/flag summary"
```

---

### Task 11: 后端头像协议（`ThreadMeta.avatar`、`thread/setAvatar`、`thread/avatarChanged`、`just bindings`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`（确认是否已有 `unicode-segmentation`，无则按 workspace 依赖引入或自写单簇校验）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`
- Regenerate: `desktop/src/lib/generated/`（via `just bindings`）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` & `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/`

**Validation Rules (`normalize_avatar`):**
- `None` 或 trim 后为空串 → `Ok(None)`（恢复默认）
- 非空（取 trim 后值）：
  - 不得包含控制字符（`c.is_control()`，含 `\n`/`\r`/`\t`）
  - 字节长度 `<= 16`（若支持 ZWJ 组合如 `👨‍💻` 为 11 字节、国旗 8 字节，16 字节足够且防滥用；spec 要求 `<= 16` 字节且 `<= 1` 个扩展字形簇，标量数 `<= 8`）
  - 使用 `unicode_segmentation::UnicodeSegmentation::graphemes(trimmed, true).count() == 1` 且 `trimmed.chars().count() <= 8`
  - 非法返回 `Err("avatar must be a single emoji or character (<= 16 bytes)")`

- [ ] **Step 1: 检查 `unicode-segmentation` 是否已在 workspace 依赖中**

Run: `rg "unicode-segmentation" yi-agent-rs/Cargo.toml yi-agent-rs/crates/*/Cargo.toml`
若已在 workspace 中，直接在 `yi-agent-app-server/Cargo.toml` 引用；若不在，先检查 MSRV 兼容性（`unicode-segmentation` 1.x MSRV 很低）并在 `Cargo.toml` 添加。

- [ ] **Step 2: 编写失败测试**

1. `thread_store.rs` 单测 `set_avatar_persists_clears_and_validates`：
   - 合法值 `"🦊"`、`"🧭"`、`"👨‍💻"`（ZWJ 11 字节）、`"A"` → `Ok(Some(...))`
   - `""` / `"   "` / `None` → `Ok(None)`
   - `"🦊🐶"`（2 字形簇）、`"hello"`、`"a\nb"`、超过 16 字节 → `Err`
   - `set_avatar` 写入后 `read_meta` 读回 `Some("🦊")`，传 `None` 后清空为 `None`，不存在的 thread 返回 `Ok(false)`。
2. `protocol.rs` 单测：仿 `TagChanged` 为 `Notification::AvatarChanged { thread_id, avatar }` 添加序列化与 `Delivery::List` / `thread_key()` 断言（注意检查 `TagChanged` 的 `Delivery` 是 `List` 还是 `Content`，保持与 `TagChanged` 同一级，使侧栏无需订阅该会话即可收到头像变更）。
3. RPC 集成测试 `thread_set_avatar_persists_broadcasts_and_rejects_invalid`：
   - `thread/setAvatar` 传 `{ threadId, avatar: "🦊" }` → `ok`，`thread/listAll` 返回该行含 `"avatar": "🦊"`，广播 `thread/avatarChanged { thread_id, avatar: "🦊" }`；
   - 普通会话无 `avatar` 时 `thread/listAll` 的 JSON 对象**不含** `"avatar"` 键；
   - 传非法值 `{ threadId, avatar: "abc" }` → `-32602`；
   - 传 `avatar: null` 或 `""` → 清空并广播 `avatar: null`。

- [ ] **Step 3: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server set_avatar`
Expected: 编译失败。

- [ ] **Step 4: 实现 `ThreadMeta.avatar`、`set_avatar`、`thread_summary_json_with_status`、`Notification::AvatarChanged`、`thread/setAvatar`**

1. `thread_store.rs`：`ThreadMeta` 增加：
```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub avatar: Option<String>,
```
实现 `normalize_avatar(raw: Option<&str>) -> Result<Option<String>, String>` 与 `ThreadStore::set_avatar(&self, thread_id: &str, avatar: Option<&str>) -> io::Result<bool>`（仿 `set_tag`）。

2. `server/thread_index.rs`：`thread_summary_json_with_status` 末尾（`role` 之后）增加：
```rust
if let Some(avatar) = m.avatar.as_deref() {
    value["avatar"] = json!(avatar);
}
```

3. `protocol.rs`：
   - `Notification` 枚举在 `TagChanged` 后增加：
   ```rust
   #[serde(rename = "thread/avatarChanged")]
   AvatarChanged {
       thread_id: String,
       avatar: Option<String>,
   },
   ```
   - 同步 `thread_key()` 与 `delivery()` 的 match 分支（与 `TagChanged` 同行）。

4. `rpc/thread/settings/mod.rs`：
   - `owns()` 加入 `"thread/setAvatar"`。
   - `handle()` 增加 `"thread/setAvatar"` 分支（仿 `"thread/setTag"`：先校验 `avatar` 参数为 `Null` 或 `String` 并经 `normalize_avatar` 校验，非法返回 `-32602`；再调用 `store.set_avatar`，`Ok(true)` 应答 `{}` 后广播 `Notification::AvatarChanged`）。

5. `rpc/thread_methods_baseline.txt` 按字母序插入 `thread/setAvatar`。

- [ ] **Step 5: 重新生成 TS 绑定并跑测试**

```bash
cd yi-agent-rs
just bindings
cargo test -p yi-agent-app-server set_avatar
cargo test -p yi-agent-app-server owns_coverage
cargo test -p yi-agent-app-server protocol::tests
```
Expected: 全部 PASS，`just bindings-check` PASS。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/ desktop/src/lib/generated/
git commit -m "feat(app-server): add thread avatar storage, thread/setAvatar RPC, and notification"
```

---

### Task 12: 前端可定制组长头像（`LeadAvatar`、`LeadAvatarPicker`、`ThreadSidebar`、`App`）

**Files:**
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/components/LeadAvatar.tsx`
- Create: `desktop/src/components/LeadAvatarPicker.tsx`
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/App.tsx`
- Create: `desktop/src/components/LeadAvatarPicker.test.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx` & `desktop/src/App.test.tsx`

**UI Specs:**
- 默认 emoji：`export const DEFAULT_LEAD_AVATAR = "🧭";`
- `LeadAvatar` props：`{ avatar?: string | null; size?: number }`，默认 `size = 22`，样式 `inline-flex shrink-0 items-center justify-center rounded-full bg-raised ring-1 ring-line leading-none select-none`，保留 `data-lead-avatar=""`。
- 30 个精选 emoji（6×5 网格）：
  `["🧭","🦉","🦊","🐙","🦁","🐉","🤖","🧠","👑","🎯","⚡","🔥","🌟","🚀","🛠️","📐","📋","🗂️","🔭","🛰️","⚓","🛡️","♟️","🎭","🪴","🌵","☕","🎧","💎","🪩"]`
- `LeadAvatarPicker`：
  - 6 列 emoji 按钮网格，当前生效值（`current || DEFAULT_LEAD_AVATAR`）带高亮框（`ring-1 ring-fg bg-raised`）。
  - 自定义输入框（`placeholder="粘贴或输入 emoji"`），支持回车或点「应用」提交；非法（空串除外）或失败时展示内联错误。
  - 底部「恢复默认」按钮，调用 `onSelect(null)`。
- `ThreadSidebar`：
  - 接收可选回调 `onSetLeadAvatar?: (threadId: string, avatar: string | null) => Promise<void> | void`。
  - 组长行头像包裹在 `<button type="button" aria-label="更换组长头像">` 中，`onClick` / `onPointerDown` / `onContextMenu` 均 `e.stopPropagation()`，打开绝对定位的 `Popover` + `LeadAvatarPicker`。
- `App.tsx` & `useNotificationRouter.ts`：
  - `App.tsx` 实现 `handleSetLeadAvatar(threadId, avatar)`：先乐观更新本地 `threads` 中对应项的 `avatar`，调用 `c.request("thread/setAvatar", { threadId, avatar })`，若失败回滚到旧值并提示错误。
  - `useNotificationRouter.ts` 处理 `n.method === "thread/avatarChanged"`：就地更新 `threads` 中该 `thread_id` 的 `avatar`（`null` → `undefined`），无需重拉 `thread/listAll`。

- [ ] **Step 1: 编写失败的前端测试**

1. `desktop/src/components/LeadAvatarPicker.test.tsx`：
   - 渲染 30 个预设 emoji，点击 `"🦊"` 触发 `onSelect("🦊")`；
   - 输入自定义 emoji `"🐧"` 并按 Enter 触发 `onSelect("🐧")`；
   - 点击「恢复默认」触发 `onSelect(null)`。
2. `desktop/src/components/ThreadSidebar.test.tsx`：
   - 组长行渲染默认 `🧭` 头像按钮；点击头像按钮弹出选择器且**不触发** `onSelect` 切换会话；
   - 在选择器中选择 `"🦊"` 调用 `onSetLeadAvatar(leadId, "🦊")` 并关闭浮层。
3. `desktop/src/App.test.tsx`：
   - 收到 `thread/avatarChanged { thread_id, avatar: "🦊" }` 通知后侧栏组长头像立刻更新且不触发额外 `thread/listAll`；
   - `thread/setAvatar` 失败时回滚到原头像。

- [ ] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npx vitest run src/components/LeadAvatarPicker.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实现 `protocol.ts`、`LeadAvatar.tsx`、`LeadAvatarPicker.tsx`、`ThreadSidebar.tsx`、`useNotificationRouter.ts`、`App.tsx`**

- [ ] **Step 4: 运行前端测试确认通过**

```bash
cd desktop
npx vitest run src/components/LeadAvatarPicker.test.tsx src/components/ThreadSidebar.test.tsx src/hooks/useNotificationRouter.test.ts src/App.test.tsx
```
Expected: 全部 PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/
git commit -m "feat(desktop): add customizable emoji avatar picker for lead agent"
```

---

### Task 13: 前端「设置 → 实验功能」页接入熔断上限设置

**Files:**
- Modify: `desktop/src/components/SettingsFlagsTab.tsx`
- Modify / Create: `desktop/src/components/SettingsFlagsTab.test.tsx`

**UI Specs:**
- 进页并行调用 `call("flags/list")` 与 `call("ui/settings/read")`，取出 `lead_max_auto_exchanges`（缺省 6）。
- 在 `row.name === "lead_agent"` 卡片内（现有 `data-lead-flag-hint` 下方）渲染：
  - 标签「双向自动交互上限（次）」与数字输入框 `<input type="number" min={1} max={50} aria-label="双向自动交互上限" ... />`；
  - 辅助说明：「防止组长与普通会话连续自动对话失控；用户发消息后计数自动归零（1–50，默认 6）。」
  - `onBlur` 或按 `Enter` 时校验整数范围 `1..=50`：非法显示内联红字提示不发请求；合法且值变化时调用 `call("ui/settings/write", { lead_max_auto_exchanges: n })`，保存失败显示内联错误并恢复原值。

- [ ] **Step 1: 编写失败测试（`SettingsFlagsTab.test.tsx`）**

1. 进页加载 `ui/settings/read` 返回 `{ lead_max_auto_exchanges: 10 }`，`lead_agent` 行内输入框回显 `"10"`。
2. 修改为 `"12"` 后 blur，发送 `ui/settings/write` 且 params 为 `{ lead_max_auto_exchanges: 12 }`。
3. 输入 `"0"` 或 `"99"` 后 blur，显示范围错误提示且不发送 `ui/settings/write`。
4. 其他 flag 行（如 `remote_ssh`）不渲染该输入框。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsFlagsTab.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实现 `SettingsFlagsTab.tsx` 改动**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/SettingsFlagsTab.test.tsx`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/SettingsFlagsTab.tsx desktop/src/components/SettingsFlagsTab.test.tsx
git commit -m "feat(desktop): add lead_max_auto_exchanges setting to experimental flags tab"
```

---

### Task 14: 前端工具卡片摘要 `toolSummary.ts` 补齐 5 个标签

**Files:**
- Modify: `desktop/src/lib/toolSummary.ts`
- Modify: `desktop/src/lib/toolSummary.test.ts`（若不存在则新建）

**Mapping:**
- `lead_create_thread`: 有 `title` → `创建会话：${title}`，无 `title` → `创建会话`
- `lead_send_message`: 有 `message` → `向会话发消息：${message}`，否则 `向会话发消息`
- `lead_close_thread`: 有 `thread_id` → `关闭会话：${thread_id}`，否则 `关闭会话`
- `lead_delete_thread`: 有 `thread_id` → `删除会话：${thread_id}`，否则 `删除会话`
- `ask_lead`: 有 `message` → `向组长发消息：${message}`，否则 `null`（与 spec §4.5 对齐）

- [ ] **Step 1: 编写失败测试**

在 `desktop/src/lib/toolSummary.test.ts` 覆盖上述 5 个工具名及缺参/超长截断情况（同步更新既有 `ask_lead` 断言从「向组长留言」到「向组长发消息」）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/toolSummary.test.ts`
Expected: FAIL。

- [ ] **Step 3: 更新 `desktop/src/lib/toolSummary.ts`**

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/toolSummary.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/toolSummary.ts desktop/src/lib/toolSummary.test.ts
git commit -m "feat(desktop): add tool call summaries for lead orchestration tools"
```

---

### Task 15: 项目进度文档更新与最终验证

**Files:**
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 更新项目进度文档**

按 `CLAUDE.md`「项目进度维护」规则：
1. 在 `docs/project-management/yi-agent-app-server.md` 登记并标记 `[x]`：组长会话编排工具（`lead_create_thread`/`lead_close_thread`/`lead_delete_thread`/`lead_send_message`）、`ask_lead` 带回执 mpsc + 双向熔断与 `lead_max_auto_exchanges` 设置、会话自定义头像 `ThreadMeta.avatar` + `thread/setAvatar` + `thread/avatarChanged`，每条附代码位置与测试命令。
2. 在 `docs/project-management/desktop.md` 登记并标记 `[x]`：组长 Emoji 头像选择器（`LeadAvatar`/`LeadAvatarPicker`/`ThreadSidebar`）、实验功能页熔断上限配置（`SettingsFlagsTab`）、组长编排工具摘要（`toolSummary`）。
3. 同步更新 `docs/project-management/README.md` 对应模块的「完成 / 总计」计数与 spec/plan 链接。

- [ ] **Step 2: 运行后端与前端完整门禁**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run build
```
Expected: 全部绿灯，零 warning/error。

- [ ] **Step 3: 提交**

```bash
git add docs/project-management/
git commit -m "docs: record lead orchestration, circuit breaker, and avatar progress"
```
