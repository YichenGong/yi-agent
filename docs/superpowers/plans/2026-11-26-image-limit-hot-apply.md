# 图片张数上限热生效 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 探测到的单请求图片张数上限写回后，正跑在该模型条目上的会话在下一个轮次边界自动采用新上限，不打断进行中的回答。

**Architecture:** 复用 app-server 已有的 `SessionCommand` 通道。新增一条无回执命令 `HotApplyImageLimit`，在会话主循环里享受既有的「忙则暂存、本轮落盘后执行」语义。探测写回成功后由 `spawn_probe` 的任务找出该条目名下的活会话并逐个投递。命令处理照 `SetReasoningEffort` 的形状：复用 provider，只换 `AgentConfig.request_max_images` 后重建 agent。

**Tech Stack:** Rust 2024 edition，tokio，cargo nextest，serde_json。

## Global Constraints

- 工作目录：`.worktrees/feat-image-limit-hot-apply`（分支 `feat/image-limit-hot-apply`）。
- 所有源码改动在 `yi-agent-rs/` 下；提交前必须跑 `cargo fmt --all`。
- 每个任务结束必须 `cargo nextest run --all-features -p <crate>` 通过。
- 严禁在 `main` 上直接改动。
- Commit message 用 conventional commits，首行 ≤72 字符，不写 `Co-Authored-By`。
- 新增 `SessionCommand` 变体时，`refuse` 的 `match` 必须同步补分支，否则编译失败。
- 图片上限是**模型属性**，不得写入 `settings.json` 或并入 live settings 通道。
- 探测失败（`max_images: None`）时**不得**投递命令、不得把上限当作 0。

---

## File Structure

| 文件 | 责任 | 本次动作 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/session.rs` | `SessionCommand` 定义与 `refuse` | 新增变体 + refuse 分支 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs` | 命令在 driver 侧的执行 | 新增处理臂：重建 agent 换上限 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | 主循环：忙时暂存命令 | 新增两处 `match` 分支（忙时排队拒绝、暂存消费） |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs` | 探测写回后广播 | 新增：找出目标会话并投递命令 |
| `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | 请求体投影与裁剪提示 | 裁剪提示补「为什么裁」 |
| `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`（测试） | 命令 refuse 语义 | 新增测试 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` | 命令驱动生产函数 | 新增测试 |

---

## Task 1: 裁剪提示说清「为什么裁」

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:1492-1512`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（同文件 `#[cfg(test)] mod tests`）

**Interfaces:**
- Consumes: `crate::image_projection::ProjectionStep`（已有 `AsIs` / `Deduped` / `Downscaled` / `Trimmed` / `Placeheld` 五个变体），`ProjectedImages` 上的 `step` / `bytes_before` / `bytes_after` / `placeheld` / `downscaled` 字段。
- Produces: 无新 API。仅改提示文案。

**背景：** 现状已有裁剪提示，但文案只说「省略 N 张」，没说是因为模型单请求张数上限。用户看到图片变少却找不到原因。本任务只在 `ProjectionStep::Trimmed` 时追加原因说明，不新增提示条数。

- [ ] **Step 1: 写失败测试**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的测试模块里新增。先确认现有测试如何驱动一次带图请求并捕获 `AgentEvent::Notice`，照抄其装配方式。

```rust
/// 张数超限时，提示必须说明「因模型上限」而不只是「少了几张」。
#[tokio::test]
async fn a_trimmed_request_explains_the_model_image_cap() {
    let (events, _handle) = run_one_turn_with_images(11, Some(10)).await;

    let notice = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Notice { level: NoticeLevel::Info, text } if text.contains("上限") => {
                Some(text.clone())
            }
            _ => None,
        })
        .expect("a trim must emit an info notice naming the model image cap");

    assert!(
        notice.contains("10"),
        "the notice should name the actual limit, got: {notice}"
    );
}
```

若 `run_one_turn_with_images` 这类辅助不存在，用现有端到端测试
`the_request_body_respects_the_image_limit` 的装配方式改写本测试，保持它驱动真实的 `Agent::run()`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(a_trimmed_request_explains_the_model_image_cap)'`
Expected: FAIL，因为当前文案不含「上限」二字。

- [ ] **Step 3: 实现**

把 `agent.rs:1502-1511` 的 `AgentEvent::Notice` 构造改为区分是否 `Trimmed`：

```rust
                // 裁剪提示要把**原因**说清：只说「省略了几张」，用户看到图片
                // 变少却找不到理由。`Trimmed` 是唯一由模型张数上限引起的降级，
                // 此时补一句上限值，其余降级保持原文案不变。
                let cap_note = if projected.step == crate::image_projection::ProjectionStep::Trimmed
                {
                    match effective.request_max_images {
                        Some(cap) => format!("（模型单请求最多 {cap} 张图片）"),
                        None => String::new(),
                    }
                } else {
                    String::new()
                };
                let _ = tx.try_send(AgentEvent::Notice {
                    level: NoticeLevel::Info,
                    text: format!(
                        "请求体 {} → {}（省略 {} 张、缩放 {} 张历史图片）{}",
                        human_bytes(projected.bytes_before),
                        human_bytes(projected.bytes_after),
                        projected.placeheld,
                        projected.downscaled,
                        cap_note
                    ),
                });
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(a_trimmed_request_explains_the_model_image_cap)'`
Expected: PASS

- [ ] **Step 5: 跑整个 core crate 确认没回归**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core`
Expected: 全部 PASS（上一轮基线为 522 passed）

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(core): 张数裁剪的提示说明上限来源

只说「省略几张」会让用户看到图片变少却找不到原因。Trimmed 是唯一由模型
张数上限引起的降级，此时补一句上限值，其余降级文案不变。"
```

---

## Task 2: 新增 HotApplyImageLimit 命令并编译打通

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs:73-146`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`（同文件测试模块）

**Interfaces:**
- Consumes: 无（仅类型定义）。
- Produces: `SessionCommand::HotApplyImageLimit { max_images: u32 }` —— **注意没有 `reply` 字段**。后续任务依赖这个精确形态。

**背景：** 该命令由后台探测任务投递，没有任何人在等回执，所以刻意不带 `reply`。这与现有五个带 `reply` 的变体不同，`refuse` 里要单独处理。

- [ ] **Step 1: 写失败测试**

在 `session.rs` 的测试模块里新增：

```rust
/// 后台投递的热生效命令没有回执通道，`refuse` 必须能安全吞掉它。
#[test]
fn refusing_a_hot_apply_command_is_silent_and_does_not_panic() {
    // 没有 reply 可回，只能断言「不 panic」——这正是它的语义。
    SessionCommand::HotApplyImageLimit { max_images: 10 }.refuse("turn could not be saved".into());
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(refusing_a_hot_apply_command_is_silent_and_does_not_panic)'`
Expected: 编译失败，`SessionCommand::HotApplyImageLimit` 不存在。

- [ ] **Step 3: 实现变体定义**

在 `SessionCommand` 枚举末尾（`ReloadMcp` 之后）新增：

```rust
    /// 后台探测出新图片张数上限后，让本会话在下一个轮次边界采用它。
    ///
    /// **没有 `reply`**：这条命令由探测任务投递，没有调用方在等结果，也不该
    /// 因为会话正忙而让谁拿到一个永远不会被读取的回执。
    ///
    /// 与 [`SessionCommand::SetReasoningEffort`] 同构：上限不烤进 provider
    /// （URL / key / model 都未变），故复用当前 provider 重建 agent。
    HotApplyImageLimit {
        /// 上游允许的单请求图片张数。
        max_images: u32,
    },
```

- [ ] **Step 4: 补 refuse 分支**

在 `refuse` 的 `match` 里新增一个独立臂（**不能并进现有带 `reply` 的分组**）：

```rust
            // 没有回执可送：静默丢弃。图片上限是尽力而为的改进，落盘失败或
            // 已有命令排队时跳过它，比让探测任务拿一个不存在的回执要好。
            Self::HotApplyImageLimit { .. } => {}
```

- [ ] **Step 5: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(refusing_a_hot_apply_command_is_silent_and_does_not_panic)' --no-capture`
Expected: PASS

- [ ] **Step 6: 确认所有 match 已穷尽**

Run: `cd yi-agent-rs && cargo check --all-features --all-targets -p yi-agent-app-server 2>&1 | grep -E "^error" | head -20`
Expected: 无 `error`。若报 `non-exhaustive patterns`，按报错位置逐个补臂——这正是在本任务把编译打通的意义。

- [ ] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): 新增图片上限热生效命令（无回执）

由探测任务后台投递，没有调用方在等结果，故刻意不带 reply。refuse 单独
处理该变体：没有回执可送，静默丢弃。"
```

---

## Task 3: 命令在 driver 侧重建 agent

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`（在 `SetReasoningEffort` 臂之后新增）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: `SessionCommand::HotApplyImageLimit { max_images: u32 }`（Task 2）。
- Produces: `apply_session_command` 能处理该命令，重建后的 agent 其 `config().request_max_images == Some(max_images as usize)`。

- [ ] **Step 1: 写失败测试**

在 `model_settings.rs` 里新增。照抄该文件已有测试（如 effort 那条，约 179-245 行）驱动 `apply_session_command` 的装配方式：

```rust
/// 热生效命令唯一该改的东西就是 `request_max_images`；三样状态必须原样保留。
#[tokio::test]
async fn a_hot_image_limit_command_rebuilds_with_only_the_cap_changed() {
    let (mut agent, provider, store, hub, status, tx, dir, thread_id) =
        harness_with_cap(None).await;

    let session_before = agent.session_handle();
    let ctx = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 10 },
        &provider,
        &agent_config_with_cap(None),
        &store,
        &thread_id,
        &hub,
        &tx,
        &status,
        None,
        std::path::Path::new("."),
        &mut Default::default(),
    )
    .await;

    let (agent, result) = ctx;
    assert!(result.is_ok(), "hot apply must not report an error: {result:?}");
    assert_eq!(agent.config().request_max_images, Some(10));

    // 会话本体必须是同一个 Arc：换掉会让委派调用方读不到本会话。
    assert!(
        std::sync::Arc::ptr_eq(&session_before, &agent.session_handle()),
        "the session Arc must survive the rebuild"
    );
    assert!(agent.permission_checker().is_some(), "approval path must survive");
    let _ = dir;
}
```

若 `harness_with_cap` / `agent_config_with_cap` 不存在，照该文件已有测试的辅助函数实现补齐（同一目录、同一风格）。**不要**mock `apply_session_command`，它必须走生产函数。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_hot_image_limit_command_rebuilds_with_only_the_cap_changed)'`
Expected: FAIL——命令未被处理，`request_max_images` 仍为 `None`（或匹配不到分支）。

- [ ] **Step 3: 实现处理臂**

在 `command.rs` 的 `SessionCommand::SetReasoningEffort { .. } => { ... }` 臂之后新增：

```rust
        SessionCommand::HotApplyImageLimit { max_images } => {
            // 探测出的上限到了。上限不烤进 provider（URL/key/model 都未变），
            // 故复用当前 provider,只换 `request_max_images` 后重建 agent——
            // 与 `SetReasoningEffort` 的重建语义逐条一致。
            //
            // 三样必须原样保留:session `Arc`(否则委派 caller 读不到本会话)、
            // 工具注册表、审批路径(checker + decision_rx)。
            let mut next_config = agent.config().clone();
            next_config.request_max_images = Some(max_images as usize);
            let session_handle = agent.session_handle();
            let tools = agent.tools();
            let permission = agent.permission_checker();
            let decision = agent.decision_rx();
            let mut rebuilt = yi_agent_core::Agent::new(provider.clone(), tools, next_config)
                .with_session_arc(session_handle);
            if let (Some(checker), Some(rx)) = (permission, decision) {
                rebuilt = rebuilt.with_permission(checker, rx);
            }
            rebuilt = carry_live_bindings(rebuilt, &agent);
            tracing::info!(max_images, "session image limit applied from probe");
            agent = rebuilt;
        }
```

注意：该臂**不**发送任何 reply（命令没有 reply 字段），也**不**返回错误。执行的返回值仍是 `(agent, Ok(()))`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_hot_image_limit_command_rebuilds_with_only_the_cap_changed)'`
Expected: PASS

- [ ] **Step 5: 跑 app-server 的 turn 相关测试确认没回归**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(model_settings)'`
Expected: 全部 PASS

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): 热生效命令换上限并重建 agent

照 SetReasoningEffort 的形状：复用 provider，只换 request_max_images。
会话 Arc、工具注册表、审批路径原样保留，并带过 live 绑定。"
```

---

## Task 4: 主循环在轮次边界执行该命令

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:1112-1146`（忙时暂存的 match）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: `SessionCommand::HotApplyImageLimit`（Task 2）、`apply_session_command` 支持它（Task 3）。
- Produces: 忙时到来的该命令被暂存，本轮落盘后应用；若已有命令在排队，则静默丢弃（不是拒绝报错）。

**背景：** 主循环有两处 `match command`，Task 2 的 Step 6 已让编译器点名。本任务补齐语义：忙时排队的分支要**静默丢弃**（因为没有回执），而不是像其它命令那样回 `Err`。

- [ ] **Step 1: 写失败测试**

在 `model_settings.rs` 新增，驱动真实 driver：

```rust
/// 会话正忙时到来的热生效命令不打断本轮：本轮正常结束，下一轮才用新上限。
#[tokio::test]
async fn a_hot_image_limit_lands_at_the_turn_boundary_not_mid_turn() {
    let mut h = harness_with_running_turn().await;

    h.send(SessionCommand::HotApplyImageLimit { max_images: 1 }).await;

    // 正在跑的这一轮必须不受影响地跑完。
    h.finish_current_turn().await;
    assert!(h.turn_completed_ok(), "the in-flight turn must not be disturbed");

    // 下一轮请求必须按新上限裁剪。
    let blocks = h.run_one_turn_and_count_image_blocks().await;
    assert!(blocks <= 1, "the next turn must respect the new cap, got {blocks}");
}
```

若上述 harness 方法不存在，用该文件/`server/tests/turn.rs` 现成的 driver 装配辅助实现，保持驱动真实主循环。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_hot_image_limit_lands_at_the_turn_boundary_not_mid_turn)'`
Expected: FAIL——命令未被暂存/应用，下一轮仍发全部图片。

- [ ] **Step 3: 实现忙时分支（静默丢弃）**

在 `turn_driver.rs` 约 1112-1146 的「本轮已有一个待执行命令时保留先到的那个」match 中新增：

```rust
                            // 没有回执可送，也没有调用方在等：直接丢弃即可。
                            // 探测已经成功、上限已落盘，下一次切模型或新开会话
                            // 自然用上，不值得为此打断或报错。
                            SessionCommand::HotApplyImageLimit { .. } => {}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_hot_image_limit_lands_at_the_turn_boundary_not_mid_turn)'`
Expected: PASS

- [ ] **Step 5: 跑 driver 相关测试确认没回归**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(turn)'`
Expected: 全部 PASS

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): 热生效命令在轮次边界执行

忙时到来的命令走既有的暂存路径，本轮落盘后再应用，不打断进行中的回答。
已有命令排队则静默丢弃——它没有回执，也没有调用方在等。"
```

---

## Task 5: 探测写回后投递给目标会话

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs:170-215`（`spawn_probe` 的 tokio::spawn 体）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` 或 `rpc` 层测试

**Interfaces:**
- Consumes: `SessionCommand::HotApplyImageLimit`（Task 2）、`ThreadSession.model`（生效串）、`ThreadStore::load(id) -> io::Result<Option<LoadedThread>>`、`ThreadMeta.model_ref: Option<String>`、`effective_entry_with_injection(catalog, session_override, model_injected) -> Option<&ModelEntry>`。
- Produces: 探测写回成功后，该条目名下的活会话各收到一条命令。

**关键约束：** 目标会话的判定**必须按清单条目名**，不能用 provider 或 URL。理由：同一 provider 下的别的条目不该被牵连。

**实现要点：** `spawn_probe` 目前只有 `hub` / `probes` / `path` / `name` / `entry`，拿不到 `threads`。需要给它加一个能投递命令的句柄。选型见 Step 3 说明。

- [ ] **Step 1: 先写可测的纯函数测试**

把「哪些会话该收到」抽成纯函数，先测它。在 `rpc/model.rs` 的测试模块新增：

```rust
/// 判定只看条目名：同一 provider 下别的条目不该被牵连。
#[test]
fn only_sessions_on_the_probed_entry_are_selected() {
    let catalog = catalog_with_entries(&[
        ("Neon", "openai", "https://same/v1"),
        ("Sol", "openai", "https://same/v1"),
        ("Luna", "openai", "https://same/v1"),
    ]);
    let sessions = vec![
        session_meta("t-neon", Some("Neon")),
        session_meta("t-sol", Some("Sol")),
        session_meta("t-default", None), // 跟随全局默认
    ];
    // 默认条目是 Luna
    let chosen = sessions_on_entry(&catalog, &sessions, "Neon", /* default_model */ "Luna");
    assert_eq!(chosen, vec!["t-neon".to_string()]);
}

/// 跟随默认模型的会话，在默认条目被探测时也要命中。
#[test]
fn sessions_following_the_default_are_selected_when_the_default_is_probed() {
    let catalog = catalog_with_entries(&[("Luna", "openai", "https://same/v1")]);
    let sessions = vec![session_meta("t-default", None)];
    let chosen = sessions_on_entry(&catalog, &sessions, "Luna", "Luna");
    assert_eq!(chosen, vec!["t-default".to_string()]);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(only_sessions_on_the_probed_entry_are_selected)'`
Expected: 编译失败，`sessions_on_entry` 不存在。

- [ ] **Step 3: 实现纯函数**

在 `rpc/model.rs` 新增（放 `spawn_probe` 附近）：

```rust
/// 挑出「当前生效条目就是 `probed` 这条」的会话 id。
///
/// 判定走 `effective_entry_with_injection` 这条**唯一规则**（会话覆盖 >
/// 整包注入 > 清单默认），而不是自己比 provider/url：同一 provider 下常有
/// 多个条目，按连接字段比会误伤。
///
/// `model_injected` 传 `false`：`--model` 注入的会话不来自清单，没有条目可
/// 归属，自然也不该被某个条目的探测结果波及。
fn sessions_on_entry(
    catalog: &yi_agent_runtime::models::ModelCatalog,
    sessions: &[(String, Option<String>)],
    probed: &str,
    default_model: &str,
) -> Vec<String> {
    sessions
        .iter()
        .filter(|(_, model_ref)| {
            let chosen = yi_agent_runtime::models::effective_entry_with_injection(
                catalog,
                model_ref.as_deref(),
                false,
            );
            match chosen {
                Some(entry) => entry.name == probed,
                // 会话覆盖指向一个已删除的条目 → 回落到默认条目。
                None => default_model == probed,
            }
        })
        .map(|(id, _)| id.clone())
        .collect()
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(sessions_on_entry) or test(sessions_following_the_default)'`
Expected: PASS

- [ ] **Step 5: 连同投递一起接通**

在 `spawn_probe` 的 `tokio::spawn` 体内，广播之后追加投递。注意该函数体里**没有**名为 `catalog` 的变量：它目前只 `load_catalog_from(&path)` 取了一次 `entry`（挑出目标条目后所有权已移走）。因此投递段要再读一次清单——这两次读之间若有一次写回，最多让这次投递用上一份稍旧的清单，代价是错过一次投递；下次探测或下次装配会补上，可以接受。**不要**为了复用而重构已有的 `entry` 取值逻辑。

`spawn_probe` 拿不到 `threads`（它在 `AppState` 里是 `&'a mut HashMap<String, ThreadSession>`，按可变借用搬进主循环，无法克隆进独立 task）。因此新增一个只读句柄：

```rust
/// 探测任务用来找到「当前活会话」的最小句柄。
///
/// 只暴露两个动作：列出 (thread_id, model_ref)，投递一条命令。探测任务在
/// 独立 task 里跑，不该拿到 `AppState` 的完整读写能力——那会把 `&mut threads`
/// 的可变借用拖进一个 'static task，编译器也不会允许。
pub(crate) trait LiveSessionIndex: Send + Sync {
    /// 当前在内存里的会话：(thread_id, 该会话的 model_ref)。
    fn snapshot(&self) -> Vec<(String, Option<String>)>;
    /// 向指定会话投递命令。会话已消失时返回 `false`，调用方忽略即可。
    fn deliver(&self, thread_id: &str, command: SessionCommand) -> bool;
}
```

由于 `threads` 是可变借用、不能直接共享，实现方式取「命令投递端 + 元数据」的注册表：会话建立时（`ThreadSession` 构造处，共 12 处，生产路径是 `server/turn/start.rs:268` 与 `rpc/thread/lifecycle/resume.rs:376`）把自己登记进去，drop 时按指针比较摘除——照抄 `side_conversation/live_parents.rs` 的 `LiveSideParents` 模式（它解决的正是同一个问题：一个按名字索引、随生命周期自动增减的表）。

登记内容为 `mpsc::Sender<SessionCommand>`（即 `ThreadSession.session_tx` 的克隆）与 `model_ref`。`model_ref` 在该会话切模型时要更新，与 `rpc/thread/settings/model.rs:143` 处已有的 `session.model = effective.model.clone()` 同行更新。

在投递处：

```rust
        // 广播之后：让正在跑这条模型的会话在下一个轮次边界用上新上限。
        // 只在探测确实得出上限时才投递——`None` 表示没结论，保持不设限。
        if let Some(max_images) = limits.and_then(|l| l.max_images)
            && let Some(index) = live_sessions.as_ref()
        {
            // 再读一次清单：上面的 `entry` 已把所有权移走，且要在最新清单上
            // 解析默认条目（探测写回刚改过它所在的文件）。
            let catalog = yi_agent_runtime::models::load_catalog_from(&path);
            let default_model = catalog.default_model.clone().unwrap_or_default();
            let sessions = index.snapshot();
            for thread_id in sessions_on_entry(&catalog, &sessions, &name, &default_model) {
                // 投递失败（会话刚好退出）不是错误：它下次装配自然读到新值。
                let _ = index.deliver(&thread_id, SessionCommand::HotApplyImageLimit { max_images });
            }
        }
```

`spawn_probe` 签名相应加 `live_sessions: Option<Arc<dyn LiveSessionIndex>>`，并在两个调用点（`rpc/model.rs:113` 与 `:254`）传入 `state.live_sessions.clone()`。

**实现自由度：** 若登记表在 `AppState` 里不可得（`spawn_probe` 的两个调用点都持有 `state`，可以取到），则退一步：让 `AppState` 持有 `Arc<...>`，`spawn_probe` 只收这个 `Arc`。以 `LiveSideParents` 的实际存放位置为准。

- [ ] **Step 6: 跑 rpc/model 与 model_settings 全量测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(model)'`
Expected: 全部 PASS

- [ ] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "feat(app-server): 探测后把上限投递给该条目的活会话

判定走 effective_entry_with_injection 这条唯一规则，只看条目名：同一
provider 下别的条目不该被牵连。探测没有结论时不投递，保持不设限。"
```

---

## Task 6: 端到端回归与真机验收清单

**Files:**
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- Modify: `docs/project-management/yi-agent-app-server.md`、`yi-agent-core.md`

**Interfaces:**
- Consumes: 前五个任务的全部产出。
- Produces: 一条端到端用例 + 进度文档登记。

- [ ] **Step 1: 写端到端用例**

```rust
/// 从探测写回一路走到下一轮请求体：上限真的进了请求。
#[tokio::test]
async fn a_probe_result_reaches_the_next_request_body() {
    let mut h = harness_with_live_session_on_entry("Neon", 11 /* 预置 11 张图 */).await;

    // 模拟探测写回：清单里 Neon 得到上限 10，然后触发投递。
    h.write_probe_result("Neon", 10).await;
    h.deliver_hot_apply("Neon").await;

    // 本轮（或下一轮）请求的图片块数必须 ≤ 10。
    let blocks = h.next_request_image_blocks().await;
    assert!(blocks <= 10, "the probe result must reach the request body, got {blocks}");
}
```

- [ ] **Step 2: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_probe_result_reaches_the_next_request_body)'`
Expected: PASS

- [ ] **Step 3: 全量测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server`
Expected: 全部 PASS。注意本仓有 5 条环境既有的进程/守护类失败（`runtime_status::*` 等），它们在**未改动的 main 上同样失败**；确认失败集合与基线一致即可，不要试图修它们。

- [ ] **Step 4: 进度文档登记**

在 `docs/project-management/yi-agent-app-server.md` 与 `yi-agent-core.md` 各加一条 `[x]`，判据必须是可执行命令 + 实际通过条数，例如：
`- [x] 探测到的图片上限在轮次边界热生效 —— 判据：\`cargo nextest run --all-features -p yi-agent-app-server -E 'test(hot_image_limit)'\` → N 通过`

同步更新 `docs/project-management/README.md` 索引表的计数。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A && git commit -m "test+docs: 图片上限热生效的端到端回归与进度登记

端到端用例从探测写回一路走到下一轮请求体，钉住上限真的进了请求，而不只是
落盘。"
```

---

## Task 7: 真机验收（不可跳过）

**Files:** 无代码改动。

**背景：** 上一轮的教训是单测全绿而真机不生效。本任务必须在**真实进程**上验证，不能用单测代替。

- [ ] **Step 1: 构建并安装新二进制**

```bash
cd desktop && npm run build
npx tauri build --bundles app
```

- [ ] **Step 2: 让 Neon 处于被选中状态**

当前默认模型是 `HORIZON-DeepSeek`（无上限），Neon 已有 `max_images: 10` 但未被使用。**必须**新建一个选中 Neon 的会话，否则看不到任何效果。验证完记得切回。

- [ ] **Step 3: 制造一次超限，确认探测写入**

在 Neon 会话里发送超过 10 张图，确认 `~/.yi-agent/models.json` 里 Neon 的
`limits.max_images` 有值、`probed_at` 是刚才。

- [ ] **Step 4: 确认不打断**

探测完成时若有轮次在跑，该轮必须正常结束，不出现中断。

- [ ] **Step 5: 确认下一轮按新上限裁剪**

```bash
grep -c '"message":"request images projected"' ~/.yi-agent/trace/session-*.jsonl
```

确认出现 `step=Trimmed`，且实际请求的图片块数 ≤ 上限。**这是关键验收点：**
上一轮正是因为这条日志完全没出现，才暴露了「探测写回但会话没刷新」的问题。

- [ ] **Step 6: 确认提示只说了该说的**

分两种情况核对：
- 触发了裁剪 → 出现一条信息级提示，文案说明「模型单请求最多 N 张图片」。
- 未触发裁剪 → 没有这条提示。

---

## Self-Review

**Spec 覆盖检查：**

| Spec 章节 | 对应任务 |
|---|---|
| §5 探测写回后投递给活会话 | Task 5 |
| §6 命令语义（无 reply、保留三样） | Task 2、Task 3 |
| §7 提示只在裁剪时、说明原因 | Task 1 |
| §8 边界：忙且排队→静默跳过 | Task 4 Step 3 |
| §8 边界：探测无结论→不投递 | Task 5 Step 5 |
| §8 边界：只按条目名判定 | Task 5 Step 1/3 |
| §9 三条真机验收 | Task 7 |
| §10 风险：refuse 静默 | Task 2 Step 4 |

**类型一致性检查：**
- `HotApplyImageLimit { max_images: u32 }` 在 Task 2 定义，Task 3/4/5 使用——字段名与类型一致。
- `request_max_images: Option<usize>` 是 `AgentConfig` 的既有字段，Task 3 用 `as usize` 转换——与 Task 1 读取处一致。
- `sessions_on_entry(catalog, sessions, probed, default_model)` 在 Task 5 定义并使用，签名一致。
- `effective_entry_with_injection(catalog, session_override, model_injected)` 来自既有代码，参数顺序已核对。

**已知待实现中确认的点：**
- Task 5 Step 5 中 `AppState` 需新增 `live_sessions` 字段，其适配器的具体形状取决于 `threads` 的所有权（`&mut HashMap`），实现时以编译器和既有 `LiveSideParents` 的 RAII 模式为准。
- Task 5 Step 1 的 `catalog_with_entries` / `session_meta` 是测试辅助，实现时照同文件既有风格补齐。
