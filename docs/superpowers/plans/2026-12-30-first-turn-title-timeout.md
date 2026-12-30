# First-Turn Title Timeout Relaxation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Raise `TITLE_TIMEOUT` from 5 seconds to 30 seconds so background first-turn LLM session renaming no longer times out on normal cloud model latency, and cover the timeout boundary with deterministic unit tests.

**Architecture:** `generate_title_for_first_input` already runs in a detached `tokio::spawn` task and never blocks the main turn. Raising `TITLE_TIMEOUT` in `server/driver/mod.rs` from 5s to 30s directly fixes premature cloud-model timeouts, while extracting an internal `generate_title_for_first_input_with_timeout` helper in `server/turn/title.rs` lets unit tests verify both slow-success and timeout-fallback paths in milliseconds without enabling extra `tokio` features.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`, `tokio`, `async-trait`, `futures`), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- Do not add new configuration keys, environment variables, or feature flags.
- Do not modify `yi-agent-core::title::generate_title` prompt, `TITLE_MAX_TOKENS`, or `disable_thinking` behavior.
- Do not change CES Demo deferred-title timing or CAS manual-rename precedence (`set_title_if_unchanged`).
- Do not add `tokio` `test-util` dependency; tests must run fast (< 1s) using real short durations via the internal timeout helper.
- Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before committing.

---

### Task 1: Raise `TITLE_TIMEOUT` to 30s and add deterministic timeout boundary tests

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs:159-163`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:755-762`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs:28-84`

**Interfaces:**
- Consumes: `crate::server::TITLE_TIMEOUT`, `yi_agent_core::title::generate_title`, `crate::thread_store::ThreadStore::set_title_if_unchanged`, `crate::broadcast::Broadcaster`.
- Produces: `pub(crate) const TITLE_TIMEOUT: Duration = Duration::from_secs(30);` and internal `async fn generate_title_for_first_input_with_timeout(..., timeout: Duration)` called by `pub(crate) async fn generate_title_for_first_input(...)`.

- [ ] **Step 1: Add failing unit tests in `server/turn/title.rs`**

Append a `#[cfg(test)] mod tests` block at the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs` that asserts `TITLE_TIMEOUT == Duration::from_secs(30)` and tests `generate_title_for_first_input_with_timeout` for both slow-success and timeout-fallback paths:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream};
    use std::time::Duration;
    use yi_agent_core::{
        AgentConfig, Provider, ProviderError, ProviderEvent, ProviderRequest, StopReason,
    };

    struct DelayedTitleProvider {
        delay: Duration,
        reply: String,
    }

    #[async_trait]
    impl Provider for DelayedTitleProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            tokio::time::sleep(self.delay).await;
            let reply = self.reply.clone();
            Ok(Box::pin(stream::iter(vec![
                ProviderEvent::TextDelta(reply),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ])))
        }
    }

    fn setup_store(thread_id: &str, prompt: &str) -> (tempfile::TempDir, Arc<crate::thread_store::ThreadStore>, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(crate::thread_store::ThreadStore::new(dir.path()));
        let now = crate::thread_store::now_millis();
        let meta = crate::thread_store::ThreadMeta {
            thread_id: thread_id.to_string(),
            cwd: dir.path().to_string_lossy().into_owned(),
            model: "test-model".to_string(),
            created_at: now,
            updated_at: now,
            title: None,
            permission_mode: crate::protocol::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: vec![],
            role: None,
            sandbox_baseline: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
        };
        store.create(&meta).expect("create meta");
        assert!(store.touch(thread_id, Some(prompt)).expect("touch"));
        let fallback = crate::thread_store::title_from(prompt);
        (dir, store, fallback)
    }

    #[test]
    fn title_timeout_allows_normal_cloud_model_latency() {
        assert_eq!(TITLE_TIMEOUT, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn slow_response_within_timeout_updates_title_and_broadcasts() {
        let (_dir, store, fallback) = setup_store("t-slow-ok", "对话时间线的磁力条部分有bug");
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut rx = hub.register_reliable(crate::broadcast::ClientId::local());
        let provider: Arc<dyn Provider> = Arc::new(DelayedTitleProvider {
            delay: Duration::from_millis(40),
            reply: "对话时间线磁力条点击Bug".into(),
        });

        generate_title_for_first_input_with_timeout(
            "t-slow-ok".into(),
            "对话时间线的磁力条部分有bug".into(),
            fallback,
            provider,
            AgentConfig::default(),
            Arc::clone(&store),
            Arc::clone(&hub),
            Duration::from_millis(300),
        )
        .await;

        let meta = store.read_meta("t-slow-ok").expect("read").expect("meta");
        assert_eq!(meta.title.as_deref(), Some("对话时间线磁力条点击Bug"));

        let frame = rx.try_recv().expect("expected TitleChanged notification");
        assert_eq!(frame["method"], "thread/titleChanged");
        assert_eq!(frame["params"]["thread_id"], "t-slow-ok");
        assert_eq!(frame["params"]["title"], "对话时间线磁力条点击Bug");
    }

    #[tokio::test]
    async fn response_exceeding_timeout_keeps_fallback_without_broadcast() {
        let (_dir, store, fallback) = setup_store("t-timeout", "对话时间线的磁力条部分有bug");
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut rx = hub.register_reliable(crate::broadcast::ClientId::local());
        let provider: Arc<dyn Provider> = Arc::new(DelayedTitleProvider {
            delay: Duration::from_millis(200),
            reply: "不会落盘的迟到标题".into(),
        });

        generate_title_for_first_input_with_timeout(
            "t-timeout".into(),
            "对话时间线的磁力条部分有bug".into(),
            fallback.clone(),
            provider,
            AgentConfig::default(),
            Arc::clone(&store),
            Arc::clone(&hub),
            Duration::from_millis(30),
        )
        .await;

        let meta = store.read_meta("t-timeout").expect("read").expect("meta");
        assert_eq!(meta.title.as_deref(), Some(fallback.as_str()));
        assert!(rx.try_recv().is_err(), "timeout must not broadcast TitleChanged");
    }
}
```

- [ ] **Step 2: Run test to verify it fails (red)**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(title_timeout_allows_normal_cloud_model_latency) | test(slow_response_within_timeout) | test(response_exceeding_timeout)'
```
Expected: FAIL to compile (`generate_title_for_first_input_with_timeout` not found) and `TITLE_TIMEOUT` is still `5s`.

- [ ] **Step 3: Implement the minimal changes across the 3 files**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs:163`, change:
```rust
pub(crate) const TITLE_TIMEOUT: Duration = Duration::from_secs(30);
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:758`, update the stale comment:
```rust
        // 标题模型最慢会把用户首字延迟 TITLE_TIMEOUT（30 秒）。
```

3. In `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs`, delegate `generate_title_for_first_input` to `generate_title_for_first_input_with_timeout`:
```rust
pub(crate) async fn generate_title_for_first_input(
    thread_id: String,
    prompt: String,
    fallback: String,
    provider: Arc<dyn yi_agent_core::Provider>,
    config: yi_agent_core::AgentConfig,
    store: Arc<crate::thread_store::ThreadStore>,
    hub: Arc<crate::broadcast::Broadcaster>,
) {
    generate_title_for_first_input_with_timeout(
        thread_id,
        prompt,
        fallback,
        provider,
        config,
        store,
        hub,
        TITLE_TIMEOUT,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn generate_title_for_first_input_with_timeout(
    thread_id: String,
    prompt: String,
    fallback: String,
    provider: Arc<dyn yi_agent_core::Provider>,
    config: yi_agent_core::AgentConfig,
    store: Arc<crate::thread_store::ThreadStore>,
    hub: Arc<crate::broadcast::Broadcaster>,
    timeout: std::time::Duration,
) {
    // 材料只有用户输入：`None` 让 `build_title_material` 省略「助手回复：」段。
    let generated = tokio::time::timeout(
        timeout,
        yi_agent_core::title::generate_title(&provider, &config, &prompt, None),
    )
    .await;
    // (keep existing match generated { ... } unchanged)
}
```

- [ ] **Step 4: Run targeted tests and verify all pass (green)**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(title)'
```
Expected: All `title` tests pass, including the 3 new unit tests in `server::turn::title::tests`.

- [ ] **Step 5: Run format and CI gate, then commit**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: Green with zero warnings/failures.

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs
git commit -m "fix(app-server): raise first-turn title timeout from 5s to 30s"
```
