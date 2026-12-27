# CES Demo Server-Side Stop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When CES Demo mode (`ces_demo_enabled`) is active and the user clicks Stop during an LLM call, automatically probe and send `POST <origin>/abort_requests` to terminate server-side inference while keeping the original HTTP connection alive briefly so single-concurrency servers (xLMServer) release their slot cleanly without triggering `429 rate limited` on the next prompt.

**Architecture:** Extend `yi-agent-core`'s `ProviderRequest` with an optional `request_id` and `Provider` trait with a default no-op `abort_request(&self, request_id: &str) -> bool`. Implement request-ID header injection, inflight `wire_id` tracking (`chatcmpl-` / `resp_` / `msg_`), and process-wide `base_url` capability auto-probing (`Unknown` / `Supported` / `Unsupported`) in a focused `yi-agent-llm/src/server_abort.rs` module shared by `OpenaiProvider` and `AnthropicProvider`. Wire `ces_demo_gate::is_process_ces_demo_enabled` into `yi-agent-runtime::bootstrap::build_provider`, and orchestrate keep-alive + short-timeout (3s) silent drain on Stop inside `yi-agent-core`'s `consume_think_stream`.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-llm`, `yi-agent-runtime`), `reqwest`, `tokio`, `futures`, `uuid`, `wiremock` (for local HTTP integration tests).

## Global Constraints

- Only active when `ces_demo_gate::is_process_ces_demo_enabled()` is `true`; when `false`, send zero extra headers, zero extra HTTP requests, and add 0ms Stop latency.
- Keep existing one-way crate dependencies: `yi-agent-runtime` -> `yi-agent-llm` -> `yi-agent-core`. Do not introduce reverse dependencies.
- Never hold any `Mutex` across `.await`; recover poisoned locks with `unwrap_or_else(|e| e.into_inner())`.
- Never propagate errors from `abort_request` to the agent loop or UI; log warnings and return `false`.
- All automated tests must run locally with `wiremock` / mock `Provider` — never call `10.79.11.79:12345` in tests.
- All commands below run inside `yi-agent-rs/`. Before committing final changes, run `cargo fmt --all` and `just ci`.

---

### Task 1: Add `request_id` to `ProviderRequest` and `abort_request` to `Provider` trait (`yi-agent-core`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`
- Modify: All workspace struct literals constructing `ProviderRequest { ... }` without `..Default::default()` (compiler-guided list below)

**Interfaces:**
- Produces in `yi_agent_core::provider`:
  - `ProviderRequest { ..., pub request_id: Option<String> }`
  - `Provider::abort_request(&self, _request_id: &str) -> bool` (default implementation returns `false`)

- [ ] **Step 1: Add unit test for default `Provider::abort_request` and `ProviderRequest::request_id`**

In `yi-agent-rs/crates/yi-agent-core/src/provider.rs`, inside `mod tests`, add:

```rust
    #[tokio::test]
    async fn default_abort_request_returns_false() {
        let provider = MockProvider { events: vec![] };
        assert!(!provider.abort_request("yi-test-1").await);
    }

    #[test]
    fn provider_request_accepts_optional_request_id() {
        let req = ProviderRequest {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            params: GenParams::default(),
            request_id: Some("yi-req-123".into()),
        };
        assert_eq!(req.request_id.as_deref(), Some("yi-req-123"));
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(default_abort_request_returns_false) | test(provider_request_accepts_optional_request_id)'
```
Expected: FAIL to compile (`no field request_id`, `no method named abort_request`).

- [ ] **Step 3: Implement `request_id` on `ProviderRequest` and `abort_request` on `Provider`**

In `yi-agent-rs/crates/yi-agent-core/src/provider.rs`:
1. Add `pub request_id: Option<String>,` to `ProviderRequest`:
```rust
#[derive(Debug, Clone)]
pub struct ProviderRequest {
    /// Model identifier (e.g. "claude-sonnet-4-5"). Interpreted by the provider.
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
    pub params: GenParams,
    /// Optional per-attempt correlation ID used by providers that support
    /// server-side request cancellation (e.g. `X-Request-Id` + `/abort_requests`).
    pub request_id: Option<String>,
}
```
2. Update `Provider::complete` in `provider.rs` to set `request_id: None`.
3. Add default method to `pub trait Provider`:
```rust
    /// Request server-side cancellation for an in-flight call identified by `request_id`.
    ///
    /// Returns `true` only when a cancellation request was actually dispatched and
    /// acknowledged (2xx) by the server, signaling the caller to briefly keep the
    /// original stream open and drain it to EOF so single-concurrency servers can
    /// release their slot cleanly. Default implementation is a no-op returning `false`.
    async fn abort_request(&self, _request_id: &str) -> bool {
        false
    }
```
4. Update all workspace `ProviderRequest { ... }` struct literals to include `request_id: None`. Use `just check-fast` to find every site cleanly across:
   - `crates/yi-agent-core/src/{provider.rs,agent.rs,compact.rs,title.rs,token_estimate.rs}`
   - `crates/yi-agent-llm/{src,tests}/**/*.rs`
   - `crates/yi-agent-runtime/src/onboarding.rs`
   - `crates/yi-agent-tools/tests/process_selector_request_contract.rs`

- [ ] **Step 4: Run tests and workspace check**

Run (from `yi-agent-rs/`):
```bash
just check-fast && cargo nextest run --all-features -p yi-agent-core -E 'test(default_abort_request_returns_false) | test(provider_request_accepts_optional_request_id)'
```
Expected: PASS and workspace compiles cleanly.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/
git commit -m "feat(core): add request_id and Provider::abort_request contract"
```

---

### Task 2: Implement `server_abort.rs` in `yi-agent-llm` (URL derivation, capability auto-probe cache, inflight tracker, HTTP abort sender)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-llm/src/server_abort.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/lib.rs`

**Interfaces:**
- Consumes: `crate::auth::{openai_bearer, anthropic_headers}`
- Produces in `yi_agent_llm::server_abort`:
  - `pub type ServerAbortGate = Arc<dyn Fn() -> bool + Send + Sync>;`
  - `pub enum AbortCapability { Unknown, Supported, Unsupported }`
  - `pub enum AbortAuth<'a> { OpenaiBearer { api_key: &'a str }, Anthropic { api_key: &'a str, api_version: &'a str } }`
  - `pub struct InflightTracker` with:
    - `pub fn new() -> Self`
    - `pub fn record(&self, request_id: &str, wire_id: String)`
    - `pub fn get(&self, request_id: &str) -> Option<String>`
    - `pub fn remove(&self, request_id: &str)`
    - `pub fn wrap_stream(&self, request_id: String, stream: BoxStream<'static, ProviderEvent>) -> BoxStream<'static, ProviderEvent>`
  - `pub fn abort_requests_url(base_url: &str) -> String`
  - `pub fn should_attach_request_id(gate: Option<&ServerAbortGate>, base_url: &str) -> bool`
  - `pub async fn dispatch_abort(client: &reqwest::Client, base_url: &str, auth: AbortAuth<'_>, gate: Option<&ServerAbortGate>, inflight: &InflightTracker, request_id: &str) -> bool`
  - `#[cfg(test)] pub fn reset_capability_for_test(base_url: &str)` (or test-only cache injection helper so unit tests never collide on shared `base_url`)

- [ ] **Step 1: Create `yi-agent-rs/crates/yi-agent-llm/src/server_abort.rs` and export module in `lib.rs`**

Add `pub mod server_abort;` in `yi-agent-rs/crates/yi-agent-llm/src/lib.rs`.

Create `yi-agent-rs/crates/yi-agent-llm/src/server_abort.rs` with:
- `abort_requests_url(base_url: &str) -> String`:
  ```rust
  pub fn abort_requests_url(base_url: &str) -> String {
      let trimmed = base_url.trim_end_matches('/');
      let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
      format!("{root}/abort_requests")
  }
  ```
- Process-wide capability cache using `OnceLock<Mutex<HashMap<String, AbortCapability>>>`, keyed by `base_url.trim_end_matches('/')`:
  - `capability_for(base_url)` reads cache (default `AbortCapability::Unknown`).
  - `set_capability(base_url, cap)` writes cache.
- `should_attach_request_id(gate: Option<&ServerAbortGate>, base_url: &str) -> bool`:
  - Returns `true` iff `gate.is_some_and(|g| g())` AND `capability_for(base_url) != AbortCapability::Unsupported`.
- `InflightTracker`:
  - Holds `Arc<Mutex<HashMap<String, String>>>`.
  - `wrap_stream` returns a `BoxStream<'static, ProviderEvent>` wrapped in a small `InflightGuardStream` whose `Drop` removes `request_id` from the map.
- `dispatch_abort(...) -> bool`:
  - Timeout constant: `const ABORT_HTTP_TIMEOUT: Duration = Duration::from_secs(2);`
  - If `!should_attach_request_id(gate, base_url)` → return `false`.
  - Look up `wire_id` via `inflight.get(request_id)`; if `None` → return `false`.
  - Build `POST abort_requests_url(base_url)` with `.timeout(ABORT_HTTP_TIMEOUT)`, `content-type: application/json`, auth headers from `AbortAuth`, body `serde_json::json!({ "request_ids": [wire_id] })`.
  - Send and classify response:
    - `Ok(resp)` with `resp.status().is_success()` (e.g. `204`) → `set_capability(base_url, AbortCapability::Supported)`; log `tracing::info!`; return `true`.
    - `Ok(resp)` with `matches!(resp.status().as_u16(), 404 | 405 | 501)` → `set_capability(base_url, AbortCapability::Unsupported)`; log `tracing::info!`; return `false`.
    - `Ok(resp)` with any other status → log `tracing::warn!` (do NOT mark `Unsupported`); return `false`.
    - `Err(e)` → log `tracing::warn!` (do NOT mark `Unsupported`); return `false`.

- [ ] **Step 2: Write unit tests in `server_abort.rs`**

Add unit tests covering:
1. `abort_requests_url_normalizes_v1_and_trailing_slashes`:
   - `http://10.79.11.79:12345/v1` -> `http://10.79.11.79:12345/abort_requests`
   - `http://10.79.11.79:12345/v1/` -> `http://10.79.11.79:12345/abort_requests`
   - `http://10.79.11.79:12345` -> `http://10.79.11.79:12345/abort_requests`
   - `http://10.79.11.79:12345/proxy/v1` -> `http://10.79.11.79:12345/proxy/abort_requests`
2. `inflight_guard_stream_clears_entry_on_drop`:
   - Record `("req-1", "chatcmpl-req-1")`, wrap a pending stream, verify `get("req-1") == Some(...)`, drop stream, verify `get("req-1") == None`.
3. `wiremock` tests for `dispatch_abort`:
   - `204` sets capability to `Supported` and returns `true`.
   - `404` / `405` / `501` sets capability to `Unsupported`, returns `false`, and subsequent `should_attach_request_id` returns `false` (and second `dispatch_abort` sends 0 HTTP requests).
   - `502` returns `false` and keeps capability as `Unknown` (does not poison cache).
   - Gate returning `false` sends 0 HTTP requests and returns `false`.

- [ ] **Step 3: Run tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-llm -E 'test(server_abort)'
```
Expected: All `server_abort` tests PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/server_abort.rs yi-agent-rs/crates/yi-agent-llm/src/lib.rs
git commit -m "feat(llm): add server_abort capability probe cache and inflight tracker"
```

---

### Task 3: Integrate `server_abort` into `OpenaiProvider` and `AnthropicProvider` (`yi-agent-llm`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/client.rs`
- Create: `yi-agent-rs/crates/yi-agent-llm/tests/server_abort.rs`

**Interfaces:**
- Consumes from Task 2: `crate::server_abort::{AbortAuth, InflightTracker, ServerAbortGate, dispatch_abort, should_attach_request_id}`
- Produces:
  - `OpenaiProviderOpts.server_abort_enabled: Option<ServerAbortGate>`
  - `AnthropicProviderOpts.server_abort_enabled: Option<ServerAbortGate>`
  - `Provider::abort_request` implemented on both `OpenaiProvider` and `AnthropicProvider`

- [ ] **Step 1: Write failing integration tests in `yi-agent-rs/crates/yi-agent-llm/tests/server_abort.rs`**

Write `wiremock` integration tests covering:
1. `openai_chat_attaches_request_id_and_aborts_with_chatcmpl_prefix`:
   - `ApiStyle::Chat`, gate = `true`, `req.request_id = Some("test-1")`.
   - Mock `/v1/chat/completions` verifies header `X-Request-Id: test-1` and returns an SSE stream.
   - Mock `/abort_requests` verifies `Authorization: Bearer ...` and JSON body `{"request_ids":["chatcmpl-test-1"]}`, returns `204`.
   - While stream is alive, call `provider.abort_request("test-1").await` -> asserts `true`.
2. `openai_responses_attaches_request_id_and_aborts_with_resp_prefix`:
   - `ApiStyle::Responses`, gate = `true`, `req.request_id = Some("test-2")`.
   - Mock `/abort_requests` verifies JSON body `{"request_ids":["resp_test-2"]}`, returns `204`.
   - Assert `abort_request("test-2").await == true`.
3. `openai_auto_fallback_updates_wire_id_to_chatcmpl`:
   - `ApiStyle::Auto`, `/v1/responses` returns `404` empty body, `/v1/chat/completions` returns `200` SSE.
   - Mock `/abort_requests` verifies JSON body `{"request_ids":["chatcmpl-test-fb"]}`, returns `204`.
   - Assert `abort_request("test-fb").await == true`.
4. `anthropic_attaches_request_id_and_aborts_with_msg_prefix`:
   - `AnthropicProvider` with gate = `true`, `req.request_id = Some("test-ant")`.
   - Mock `/v1/messages` verifies `X-Request-Id: test-ant`; mock `/abort_requests` verifies `x-api-key` + `anthropic-version` headers and body `{"request_ids":["msg_test-ant"]}`, returns `204`.
   - Assert `abort_request("test-ant").await == true`.
5. `gate_disabled_skips_header_and_abort_request`:
   - Gate = `false`: mock `/v1/chat/completions` verifies `X-Request-Id` header is absent; `/abort_requests` receives 0 calls; `abort_request` returns `false`.
6. `unsupported_404_caches_and_stops_sending_header_on_next_request`:
   - First request attaches `X-Request-Id`, `abort_request` gets `404` and returns `false`.
   - Second request to the same mock server does NOT include `X-Request-Id` and `abort_request` sends 0 HTTP requests.

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-llm --test server_abort
```
Expected: FAIL to compile (`no field server_abort_enabled`).

- [ ] **Step 3: Wire `OpenaiProvider` and `AnthropicProvider`**

1. In `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs`:
   - Add `pub server_abort_enabled: Option<crate::server_abort::ServerAbortGate>,` to `OpenaiProviderOpts`.
   - Add `server_abort_enabled: Option<crate::server_abort::ServerAbortGate>` and `inflight: crate::server_abort::InflightTracker` to `OpenaiProvider`.
   - Pass `request_id: Option<&str>` into `post_channel`:
     - When `request_id` is `Some(id)` (non-empty) and `should_attach_request_id(self.server_abort_enabled.as_ref(), &self.base_url)`:
       - Compute `wire_id = match channel { Channel::Chat => format!("chatcmpl-{id}"), Channel::Responses => format!("resp_{id}") }`.
       - Call `self.inflight.record(id, wire_id)` **before** `.send().await` (so even a prefill-stage Stop can find the in-flight `wire_id`).
       - Add `.header("X-Request-Id", id)` to the request builder.
       - On `Ok(stream)`, wrap `guard_terminal(event_stream)` with `self.inflight.wrap_stream(id.to_string(), ...)`.
   - In `call_stream`, if the final `match` returns `Err(_)`, remove `req.request_id` from `self.inflight` so no stale entry remains.
   - Implement `Provider::abort_request`:
     ```rust
     async fn abort_request(&self, request_id: &str) -> bool {
         crate::server_abort::dispatch_abort(
             &self.client,
             &self.base_url,
             crate::server_abort::AbortAuth::OpenaiBearer {
                 api_key: &self.api_key,
             },
             self.server_abort_enabled.as_ref(),
             &self.inflight,
             request_id,
         )
         .await
     }
     ```
2. In `yi-agent-rs/crates/yi-agent-llm/src/anthropic/client.rs`:
   - Mirror the exact same integration with `wire_id = format!("msg_{id}")` and `AbortAuth::Anthropic { api_key: &self.api_key, api_version: &self.api_version }`.

- [ ] **Step 4: Run `yi-agent-llm` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-llm
```
Expected: All existing and new `yi-agent-llm` tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-llm/
git commit -m "feat(llm): wire server-side abort into OpenaiProvider and AnthropicProvider"
```

---

### Task 4: Orchestrate Keep-Alive Server Abort + Short-Timeout Drain on Stop (`yi-agent-core`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`

**Interfaces:**
- Consumes from Task 1: `ProviderRequest.request_id`, `Provider::abort_request(&self, request_id: &str) -> bool`
- Produces:
  - Constant `SERVER_ABORT_DRAIN_TIMEOUT: Duration = Duration::from_secs(3)`
  - Updated `consume_think_stream` and `accumulate_provider_stream(&mut BoxStream<'static, ProviderEvent>, ...)`

- [ ] **Step 1: Write failing unit tests in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`**

Add tests in `agent.rs`'s `mod tests` (near the existing cancel tests around line 7448):
1. `cancel_during_stream_calls_server_abort_and_drains_without_emitting_more_deltas`:
   - Custom mock `Provider` that:
     - Captures `req.request_id` (asserts `Some` and non-empty).
     - Streams one `TextDelta("first")`, then awaits a `tokio::sync::Notify` triggered by `abort_request`.
     - Inside `abort_request(id)`: asserts `id == captured_id`, records `stream_still_alive` via an `Arc<AtomicBool>` tied to stream drop guard (verifying original stream was NOT dropped before `abort_request`!), triggers notify so stream emits one trailing `TextDelta("after-stop")` and closes (EOF), returns `true`.
   - Cancel after receiving `"first"`.
   - Assert:
     - `abort_request` was called once while the stream was still alive.
     - No `AgentEvent::TextDelta("after-stop")` was emitted to the UI channel.
     - Turn ends cleanly with `Stopped` / aborted state well under 3 seconds.
2. `cancel_during_call_stream_prefill_calls_server_abort_and_awaits_response`:
   - Custom mock `Provider` whose `call_stream` awaits a `Notify` released by `abort_request`, then returns `Err(ProviderError::InvalidRequest("request_cancelled".into()))`.
   - Cancel while `call_stream` is pending.
   - Assert `abort_request` was called while `call_stream` future was still alive, and `Agent` stops cleanly without emitting `AgentEvent::Error`.
3. `cancel_with_default_abort_returning_false_exits_immediately`:
   - Mock `Provider` whose `abort_request` returns `false` and stream never closes.
   - Cancel and assert completion takes `< 200ms` (does not wait for the 3-second timeout).
4. `cancel_when_server_stream_hangs_after_abort_respects_timeout`:
   - Use `tokio::time::pause()` (or short test timeout helper) with mock `Provider` whose `abort_request` returns `true` while stream stays `futures::stream::pending()`.
   - Assert cancel finishes once `SERVER_ABORT_DRAIN_TIMEOUT` elapses and does not hang forever.

- [ ] **Step 2: Run new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(cancel_during_stream_calls_server_abort) | test(cancel_during_call_stream_prefill_calls_server_abort) | test(cancel_with_default_abort_returning_false) | test(cancel_when_server_stream_hangs_after_abort)'
```
Expected: FAIL.

- [ ] **Step 3: Implement request ID generation and keep-alive cancel orchestration in `agent.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. Add constant:
   ```rust
   /// 触发服务端取消（`Provider::abort_request`）后，保活原连接并静默 drain 的最长时间。
   /// 实测 xLMServer 取消后原流约 1.0-1.3s EOF；3s 兼顾释放槽位与防卡死。
   const SERVER_ABORT_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
   ```
2. In `consume_think_stream`:
   - Clone `req` and populate `req.request_id = Some(format!("yi-{}", uuid::Uuid::new_v4()))` for each call attempt (so retries get a fresh unique ID).
   - Pin `call_fut`:
     ```rust
     let mut req = req.clone();
     let request_id = format!("yi-{}", uuid::Uuid::new_v4());
     req.request_id = Some(request_id.clone());

     let call_fut = ctx.provider.call_stream(req);
     tokio::pin!(call_fut);
     ```
   - In the first `tokio::select!` (`call_stream` waiting for headers):
     - On `_ = ctx.cancel_token.cancelled()` arm:
       - Call helper `finish_server_abort_during_call(ctx.provider.as_ref(), &request_id, call_fut, SERVER_ABORT_DRAIN_TIMEOUT).await`:
         - Run under `tokio::time::timeout(timeout, async { ... })`:
           - If `!provider.abort_request(request_id).await` → return `"skipped"`.
           - Await `call_fut`:
             - `Ok(mut stream)` → `while stream.next().await.is_some() {}`; return `"drained"`.
             - `Err(_)` → return `"rejected"`.
         - Log `info!(turn, outcome, "server-side abort during provider call completed")`.
       - Continue with `clock.complete(tx, model, None, true).await; abort_run(...).await; return ConsumeOutcome::Stopped;`.
   - Change `accumulate_provider_stream` signature to accept `stream: &mut BoxStream<'static, ProviderEvent>` and pass `stream.by_ref()` into `.map(...)` inside `accumulate_provider_stream`.
   - In the second `tokio::select!` (`accumulate_provider_stream`):
     - On `_ = ctx.cancel_token.cancelled()` arm:
       - Call helper `finish_server_abort_during_stream(ctx.provider.as_ref(), &request_id, &mut stream, SERVER_ABORT_DRAIN_TIMEOUT).await`:
         - Run under `tokio::time::timeout(timeout, async { ... })`:
           - If `!provider.abort_request(request_id).await` → return `"skipped"`.
           - `while stream.next().await.is_some() {}`
           - return `"drained"`.
         - Log `info!(turn, outcome, "server-side abort during stream completed")`.
       - Drop `stream`, run `clock.complete` + `abort_run`, return `ConsumeOutcome::Stopped`.

- [ ] **Step 4: Run `yi-agent-core` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-core
```
Expected: All existing and new `yi-agent-core` tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): orchestrate server-side abort with keep-alive drain on Stop"
```

---

### Task 5: Wire `ces_demo_gate` into `bootstrap::build_provider` (`yi-agent-runtime`) & Full CI Verification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

**Interfaces:**
- Consumes from Task 3: `OpenaiProviderOpts.server_abort_enabled`, `AnthropicProviderOpts.server_abort_enabled`
- Consumes from `yi-agent-runtime`: `crate::ces_demo_gate::is_process_ces_demo_enabled`

- [ ] **Step 1: Write failing test in `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`**

Add a test (acquiring `crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK` and using `CesDemoGateGuard`) with `wiremock`:
- `build_provider_enables_server_abort_only_when_ces_demo_gate_is_on`:
  1. Start a `wiremock::MockServer`, configure `RuntimeConfig` with `provider = "openai"`, `api_style = ApiStyle::Chat`, `api_url = format!("{}/v1", server.uri())`, `model = "test-model"`, `api_key = "k"`.
  2. Build provider via `build_provider(&cfg)`.
  3. With CES Demo gate `false`: call `call_stream` with `request_id = Some("rt-1")`, verify `X-Request-Id` header is NOT sent and `abort_request("rt-1").await == false`.
  4. Flip CES Demo gate to `true` **without rebuilding provider** (testing live hot-toggle): call `call_stream` with `request_id = Some("rt-2")`, verify `X-Request-Id: rt-2` IS sent, mock `POST /abort_requests` returning `204`, call `abort_request("rt-2").await` and assert `true`.

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(build_provider_enables_server_abort_only_when_ces_demo_gate_is_on)'
```
Expected: FAIL (`X-Request-Id` missing / `abort_request` returns `false`).

- [ ] **Step 3: Wire `ces_demo_gate` in `bootstrap::build_provider`**

In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`:
```rust
    let server_abort_enabled: Option<yi_agent_llm::server_abort::ServerAbortGate> =
        Some(Arc::new(crate::ces_demo_gate::is_process_ces_demo_enabled));
```
Pass `server_abort_enabled` into both `AnthropicProviderOpts` and `OpenaiProviderOpts`.

- [ ] **Step 4: Run runtime tests, format, and full CI**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just test-crate yi-agent-runtime && just ci
```
Expected: All checks and tests green.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
git commit -m "feat(runtime): bind CES Demo gate to provider server-side abort"
```
