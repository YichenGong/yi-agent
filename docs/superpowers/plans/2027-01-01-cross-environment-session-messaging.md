# Cross-Environment Session Messaging Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable ordinary sessions across connected environments (local machine and remote servers) to discover each other via `list_sessions` and asynchronously exchange messages via `send_to_session`, using the Desktop frontend as a lightweight JSON-RPC relay hub.

**Architecture:** Extend `yi-agent-app-server` with `initialize` relay capability negotiation (`peerRelay`, `slotId`, `slotLabel`), two client-to-server RPCs (`peer/listSessions`, `peer/deliverMessage`), and an isolated reverse-request pending table (`peer-req-<seq>`) for `peer/listRemoteSessions` and `peer/forwardMessage`. Add a pure, testable `PeerRelayHub` module in `desktop/src/lib/peerRelay.ts` that fans out session discovery across connected slots in `ClientRegistry`, forwards cross-environment messages with authoritative source environment identity, enforces a 6-exchange bidirectional anti-loop guard, and extends `IncomingSessionBubble` to parse `<env>:<thread_id>` prefixes and jump across slots.

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde`, `serde_json`), TypeScript/React (`desktop`, Vitest).

## Global Constraints

- Do NOT modify `desktop/src-tauri/src/bridge.rs` (its `rpc_respond` command already accepts generic `serde_json::Value`).
- Do NOT open new network ports, add new daemons, or modify SSH tunnel setup.
- `initialize` handshake fields (`peerRelay`, `slotId`, `slotLabel`) are strictly optional; omitting them defaults to `peerRelay: false`, `slotId: "local"`, `slotLabel: "local"`, preserving 100% backward compatibility with older/headless clients.
- `send_to_session` with omitted `environment` or `environment == current slotId` MUST stay on the existing in-process `PeerInbox` fast path without invoking any reverse request.
- Reverse request IDs for peer relay MUST use prefix `peer-req-` so they never collide with approval IDs (`perm-`) or trigger `ToolCallApprovalResolved` broadcasts.
- Cross-environment message header format is `[来自会话 <from_environment>:<thread_id> | <title> @ <project>] <message>` (same-environment keeps `[来自会话 <thread_id> | <title> @ <project>] <message>`).
- Cross-environment anti-loop cap is `6` (`PEER_MAX_AUTO_EXCHANGES`) per unordered `<env>:<thread_id>` pair, reset on user turn start or thread deletion.
- Follow repository worktree and CI rules: run `cargo fmt --all`, `just ci-fast` (and `just ci` before merge) in `yi-agent-rs/`, and `npm test` / `npm run build` in `desktop/`.

---

## File Structure

### Rust (`yi-agent-rs/crates/yi-agent-app-server`)
- Modify: `src/peer_messaging.rs` — extract reusable `scan_local_sessions`, add `PeerRelayConfig`, `PeerRelayClient` (reverse-request bridge using `Broadcaster` + `PendingPeerRequests`), `format_peer_message_with_env`, extend `PeerMessageRequest` with optional remote origin metadata (`from_environment`, `from_title`, `from_project`), update `ListSessionsTool` and `SendToSessionTool` schemas and routing.
- Create: `src/rpc/peer.rs` — handle `peer/listSessions` and `peer/deliverMessage` RPCs.
- Modify: `src/rpc/mod.rs` — register `Domain::Peer` (`"peer/"` prefix) and expose `pub mod peer;`.
- Modify: `src/server/driver/peer_actions.rs` — use `format_peer_message_with_env` and respect pre-supplied `from_environment`/`from_title`/`from_project` when delivering remote peer messages (skipping local `ThreadStore` title lookup and local self-send check when `from_environment.is_some()`).
- Modify: `src/server/transport/mod.rs` — initialize `PeerRelayClient` (`peer_relay`), parse `peerRelay`/`slotId`/`slotLabel` in `initialize`, route `peer-req-` `ClientResponse` frames to `peer_relay.resolve(...)` before approval routing, wire `Domain::Peer` dispatch, and pass `peer_relay` into `AppState` / `ServeLauncher` / `assembly`.
- Modify: `src/server/assembly.rs`, `src/server/driver/launcher.rs`, `src/server/driver/lead_actions.rs`, `src/server/driver/single_project.rs`, `src/server/driver/tick.rs`, `src/server/driver_resume.rs`, `src/server/turn/start.rs`, `src/rpc/thread/lifecycle/mod.rs`, `src/rpc/thread/lifecycle/resume.rs` — thread `Option<Arc<PeerRelayClient>>` cleanly to `ListSessionsTool` and `SendToSessionTool`.
- Modify: `src/server/tests/peer_messaging.rs` — add end-to-end tests for `initialize` relay config, `peer/listSessions`, `peer/deliverMessage`, reverse-request response routing, and `peerRelay=false` fallback.

### Desktop (`desktop/src`)
- Modify: `src/lib/rpc.ts`, `src/tauriTransport.ts`, `src/wsTransport.ts` — generalize `Transport.respond(id: string, result: unknown)` and `Transport.onRequest` to support generic JSON-RPC reverse requests (`ReverseRequestFrame`), keeping `RpcClient.onApproval` filtered strictly to `item/toolCall/requestApproval` and adding `RpcClient.onReverseRequest(method, handler)` + `RpcClient.respondRaw(id, result)`.
- Create: `src/lib/peerRelay.ts` — standalone `PeerRelayHub` class (multi-slot `peer/listSessions` fan-out with per-slot timeout & partial failure tolerance, `peer/forwardMessage` routing with authoritative `from_environment`, 6-exchange unordered-pair anti-loop guard, `resetThread(slot, threadId)`).
- Create: `src/lib/peerRelay.test.ts` — unit tests for `PeerRelayHub`.
- Modify: `src/lib/incomingSessionMessage.ts`, `src/lib/incomingSessionMessage.test.ts` — parse optional `<env>:<thread_id>` in `parsePeerHeader`.
- Modify: `src/components/IncomingSessionBubble.tsx` — display `origin.environment` badge and pass `(threadId, environment)` to `onOpenThread`.
- Modify: `src/hooks/connectionLifecycle.ts`, `src/App.tsx`, `src/hooks/useComposerActions.ts`, `src/hooks/useThreadMutations.ts` — send `peerRelay: true`, `slotId`, `slotLabel` in `initialize`; wire `PeerRelayHub` onto every connected slot's `RpcClient`; call `resetThread` on user send and thread delete; support cross-slot jump in `onOpenThread`.
- Modify: `src/lib/rpc.test.ts` — test reverse-request method dispatch separation.

### Docs
- Modify: `docs/project-management/yi-agent-app-server.md`, `docs/project-management/desktop.md`, `docs/project-management/README.md` — record completed feature.

---

### Task 1: Rust `PeerRelayClient`, Local Scan Helper, and Cross-Env Message Formatting

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`

**Interfaces:**
- Produces (`yi_agent_app_server::peer_messaging`):
  - `pub const PEER_LIST_REMOTE_TIMEOUT: Duration = Duration::from_secs(5);`
  - `pub const PEER_REQ_PREFIX: &str = "peer-req-";`
  - `pub struct PeerRelayConfig { pub enabled: bool, pub slot_id: String, pub slot_label: String }`
  - `pub struct PeerRelayClient` with:
    - `pub fn new(hub: Arc<Broadcaster>) -> Self`
    - `pub fn configure(&self, enabled: bool, slot_id: String, slot_label: String)`
    - `pub fn config(&self) -> PeerRelayConfig`
    - `pub async fn request(&self, method: &'static str, params: Value, timeout: Duration) -> Result<Value, String>`
    - `pub async fn try_resolve(&self, id: &str, result: Result<Value, String>) -> bool`
  - `pub struct LocalSessionRow { pub thread_id: String, pub title: Option<String>, pub cwd: String, pub project: String, pub status: &'static str, pub updated_at: i64 }`
  - `pub fn scan_local_sessions(workspaces: &WorkspaceIndex, live_sessions: Option<&LiveSessions>, exclude_thread_id: Option<&str>, project_filter: Option<&str>, limit: usize) -> Vec<LocalSessionRow>`
  - `pub fn format_peer_message_with_env(from_environment: Option<&str>, from_thread_id: &str, from_title: Option<&str>, from_project: Option<&str>, message: &str) -> String`
  - Extend `PeerMessageRequest` with `pub from_environment: Option<String>`, `pub from_title: Option<String>`, `pub from_project: Option<String>`.

- [ ] **Step 1: Write failing unit tests in `peer_messaging.rs`**

Add tests in `#[cfg(test)] mod tests` of `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`:

```rust
    #[test]
    fn format_peer_message_with_env_prefixes_remote_environment() {
        let msg = format_peer_message_with_env(
            Some("prod-gpu"),
            "thread-123",
            Some("训练任务"),
            Some("trainer"),
            "loss 已收敛",
        );
        assert_eq!(msg, "[来自会话 prod-gpu:thread-123 | 训练任务 @ trainer] loss 已收敛");
    }

    #[test]
    fn format_peer_message_with_env_matches_legacy_when_local() {
        let msg = format_peer_message_with_env(
            None,
            "thread-123",
            Some("后端"),
            Some("api"),
            "改好了",
        );
        assert_eq!(msg, "[来自会话 thread-123 | 后端 @ api] 改好了");
    }

    #[tokio::test]
    async fn peer_relay_client_resolves_matching_request_id() {
        let (hub, mut rx) = crate::broadcast::Broadcaster::new();
        let relay = PeerRelayClient::new(hub);
        relay.configure(true, "local".into(), "本机".into());

        let relay_bg = relay.clone();
        let handle = tokio::spawn(async move {
            relay_bg
                .request("peer/listRemoteSessions", serde_json::json!({"limit": 10}), Duration::from_secs(2))
                .await
        });

        let line = rx.recv().await.expect("reverse request frame");
        let frame: Value = serde_json::from_str(&line).expect("valid json");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(id.starts_with(PEER_REQ_PREFIX));
        assert_eq!(frame["method"], "peer/listRemoteSessions");

        assert!(relay.try_resolve(&id, Ok(serde_json::json!({"sessions": []}))).await);
        assert!(!relay.try_resolve("perm-1", Ok(serde_json::json!({}))).await);

        let res = handle.await.unwrap().expect("resolved ok");
        assert_eq!(res, serde_json::json!({"sessions": []}));
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(format_peer_message_with_env) | test(peer_relay_client_resolves)'`
Expected: FAIL (compile error: missing symbols `format_peer_message_with_env`, `PeerRelayClient`, `PEER_REQ_PREFIX`).

- [ ] **Step 3: Implement `PeerRelayClient`, `scan_local_sessions`, `format_peer_message_with_env`, and `PeerMessageRequest` fields**

In `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`:
1. Add constants `PEER_LIST_REMOTE_TIMEOUT = Duration::from_secs(5)` and `PEER_REQ_PREFIX = "peer-req-"`.
2. Implement `PeerRelayConfig` and `PeerRelayClient` wrapping `hub: Arc<Broadcaster>`, `seq: Arc<AtomicU64>`, `pending: Arc<tokio::sync::Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>`, and `config: Arc<std::sync::RwLock<PeerRelayConfig>>`:
   - `request()` allocates `format!("{PEER_REQ_PREFIX}{}", seq.fetch_add(1, Ordering::Relaxed))`, inserts into `pending`, broadcasts `ReverseRequest { jsonrpc: JSONRPC_VERSION, id, method, params }` via `hub`, awaits `tokio::time::timeout(timeout, rx)`, and removes stale entry on timeout.
   - `try_resolve(id, result)` checks `id.starts_with(PEER_REQ_PREFIX)` first, removes from `pending`, sends `result`, returns `true` if matched.
3. Extract `scan_local_sessions(...) -> Vec<LocalSessionRow>` from `ListSessionsTool::call`.
4. Implement `format_peer_message_with_env(...) -> String` and make existing `format_peer_message(...)` delegate to it with `from_environment = None`.
5. Add `from_environment: Option<String>`, `from_title: Option<String>`, `from_project: Option<String>` to `PeerMessageRequest` (default `None` in existing `send_and_wait` helpers, plus a new `send_remote_and_wait` helper).

- [ ] **Step 4: Run tests to verify they pass**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs
git commit -m "feat(app-server): add PeerRelayClient and cross-env message formatting"
```

---

### Task 2: Update `ListSessionsTool`, `SendToSessionTool`, and `PeerActionCtx`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs`

**Interfaces:**
- Consumes: `PeerRelayClient`, `scan_local_sessions`, `format_peer_message_with_env` from Task 1.
- Produces:
  - `ListSessionsTool::with_relay(..., peer_relay: Option<Arc<PeerRelayClient>>)`
  - `SendToSessionTool::with_relay(..., peer_relay: Option<Arc<PeerRelayClient>>)`
  - `PeerActionCtx::handle_peer_message` supports both local (`from_environment == None`) and remote (`from_environment == Some(...)`) requests.

- [ ] **Step 1: Write failing unit tests for cross-env tool routing and remote `handle_peer_message`**

Add tests in `peer_messaging.rs`:
- `list_sessions_merges_remote_sessions_and_sorts_by_updated_at`: configures `PeerRelayClient` with `enabled = true, slot_id = "local", slot_label = "本机"`, intercepts `peer/listRemoteSessions` on `Broadcaster` receiver, replies with a remote session (`environment: "prod-gpu"`, newer `updated_at`), verifies merged JSON includes `environment`, `environment_label`, `is_current_environment`, sorted descending.
- `list_sessions_degrades_gracefully_when_relay_disabled`: with `enabled = false`, verifies no frame is broadcast and local rows still include `environment: "local"`, `is_current_environment: true`.
- `send_to_session_forwards_via_relay_for_remote_environment`: calls `send_to_session` with `environment: "prod-gpu"`, intercepts `peer/forwardMessage`, responds `{ "ok": true, "receipt": "已投递" }`, verifies tool succeeds with `"已投递"`.
- `send_to_session_rejects_remote_when_relay_disabled`: calls `send_to_session` with `environment: "prod-gpu"` while `enabled = false`, verifies tool returns error mentioning unsupported cross-environment relay.
- `send_to_session_uses_local_inbox_when_environment_matches_current_slot`: calls `send_to_session` with `environment: "local"` while `slot_id == "local"`, verifies it hits `PeerInbox` directly without broadcasting a reverse request.

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(list_sessions_merges_remote) | test(send_to_session_forwards_via_relay) | test(send_to_session_rejects_remote)'`
Expected: FAIL.

- [ ] **Step 3: Implement tool updates and `PeerActionCtx` remote handling**

1. In `ListSessionsTool`:
   - Add optional `peer_relay: Option<Arc<PeerRelayClient>>` field.
   - Add optional `environment: Option<String>` to `ListSessionsArgs` and JSON schema.
   - Call `scan_local_sessions`, attach `environment = cfg.slot_id`, `environment_label = cfg.slot_label`, `is_current_environment = true`, and apply `environment` substring filter to local rows.
   - If `cfg.enabled`, call `relay.request("peer/listRemoteSessions", json!({ "project": ..., "environment": ..., "limit": limit }), PEER_LIST_REMOTE_TIMEOUT).await`. On `Ok(val)`, append rows from `val["sessions"]` with `is_current_environment: false`. On `Err(e)`, log to stderr and continue with local rows.
   - Sort combined rows by `updated_at` descending and truncate to `limit`.
2. In `SendToSessionTool`:
   - Add optional `peer_relay: Option<Arc<PeerRelayClient>>` field.
   - Add optional `environment: Option<String>` to `SendToSessionArgs` and schema (update description to document `<env>:<thread_id>` reply convention).
   - Normalize `target_env = parsed.environment.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())`.
   - If `target_env.is_none()` or `target_env.as_deref() == Some(cfg.slot_id.as_str())`, use existing `self.inbox.send_and_wait(...)`.
   - Otherwise: if `!cfg.enabled`, return `ToolResult::error("当前客户端不支持跨环境会话互聊，仅支持向当前环境内的会话发送消息。")`. Read `from_title` from `ThreadStore::new(&self.self_cwd).read_meta(&self.self_thread_id)` and `from_project` from `self.self_cwd.file_name()`, call `relay.request("peer/forwardMessage", ..., PEER_ACTION_TIMEOUT).await`, interpret `{ ok: true, receipt }` -> `ToolResult::ok(receipt)` and `{ ok: false, error }` -> `ToolResult::error(error)`.
3. In `PeerActionCtx::handle_peer_message` (`src/server/driver/peer_actions.rs`):
   - Only run the `from_thread_id == to_thread_id` self-send check and local `peer_exchange_guard` check/increment when `req.from_environment.is_none()` (cross-env guard lives in Desktop `PeerRelayHub`, and two different environments could theoretically share a thread ID format).
   - When `req.from_environment.is_some()`, use `req.from_title.as_deref()` and `req.from_project.as_deref()` directly with `format_peer_message_with_env(...)` instead of reading `req.from_cwd`.

- [ ] **Step 4: Run tests to verify they pass**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs
git commit -m "feat(app-server): add cross-env routing to list_sessions and send_to_session"
```

---

### Task 3: Add `Domain::Peer` RPCs (`peer/listSessions`, `peer/deliverMessage`) and Wire `transport/mod.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/peer.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs`

**Interfaces:**
- Consumes: `PeerRelayClient`, `scan_local_sessions`, `PeerInbox::send_remote_and_wait` from Tasks 1-2.
- Produces:
  - JSON-RPC `peer/listSessions` -> `{ "sessions": [...] }`
  - JSON-RPC `peer/deliverMessage` -> `{ "receipt": "..." }`
  - `initialize` params optional fields: `peerRelay: bool`, `slotId: string`, `slotLabel: string`
  - `ClientResponse` with `peer-req-*` ID routed to `peer_relay.try_resolve(...)`.

- [ ] **Step 1: Write failing integration tests in `src/server/tests/peer_messaging.rs`**

Add end-to-end tests:
1. `initialize_configures_peer_relay_and_peer_list_sessions_returns_ordinary_threads`: sends `initialize` with `{ "peerRelay": true, "slotId": "srv-a", "slotLabel": "Server A" }`, creates an ordinary thread, calls `peer/listSessions`, asserts thread is returned and lead/worktree threads are excluded.
2. `peer_deliver_message_delivers_remote_message_with_env_prefix`: calls `peer/deliverMessage` with `from_environment: "local"`, `from_thread_id: "thread-origin"`, `from_title: "Web"`, `from_project: "frontend"`, `to_thread_id`, `message: "hello from local"`, verifies target thread receives `[来自会话 local:thread-origin | Web @ frontend] hello from local` and returns `{ "receipt": ... }`.
3. `peer_deliver_message_rejects_lead_and_missing_target`: asserts JSON-RPC error for unknown `to_thread_id` and lead target.
4. `peer_req_client_response_does_not_broadcast_approval_resolved`: verifies a `ClientResponse` with id `"peer-req-1"` resolves `peer_relay` without emitting `item/toolCall/approvalResolved`.

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_list_sessions) | test(peer_deliver_message) | test(peer_req_client_response)'`
Expected: FAIL.

- [ ] **Step 3: Implement `src/rpc/peer.rs` and wire `Domain::Peer` + `PeerRelayClient` through `transport/mod.rs` and assembly**

1. Create `src/rpc/peer.rs`:
   - `handle(method, params, state)` handles:
     - `"peer/listSessions"`: checks `is_enabled(Some(state.peer_gate))`, parses `{ project?, limit? }`, calls `scan_local_sessions(state.workspaces, state.live_sessions.as_deref(), None, project_filter, limit)`, returns `{ "sessions": rows }`.
     - `"peer/deliverMessage"`: parses `{ from_environment, from_environment_label?, from_thread_id, from_title?, from_project?, to_thread_id, message }`, validates non-empty `from_environment` / `from_thread_id` / `to_thread_id` / `message`, spawns or awaits `state.peer_inbox.send_remote_and_wait(...)` — **important**: because `peer/deliverMessage` runs inside the main loop RPC dispatch, do NOT block the main loop waiting on `peer_rx` (that would deadlock!). Instead, handle `"peer/deliverMessage"` directly in `transport/mod.rs` (or pass `PeerActionCtx` directly) calling `ctx.handle_peer_message(&req).await`, so it executes synchronously on `&mut threads` with zero deadlock risk.
2. In `src/rpc/mod.rs`: add `Domain::Peer` matching `m.starts_with("peer/")`, add `pub mod peer;`.
3. In `src/server/transport/mod.rs`:
   - Create `let peer_relay = Arc::new(crate::peer_messaging::PeerRelayClient::new(hub.clone()));`.
   - In `ClientResponse` handling (around line 719): before `route_client_response(resp, &pending)`, check `if resp.id.starts_with(PEER_REQ_PREFIX)` and call `peer_relay.try_resolve(&resp.id, ...).await`; if handled, `continue;` without broadcasting approval notification.
   - In `"initialize"` handler: parse optional `peerRelay` (`bool`), `slotId` (`String`), `slotLabel` (`String`) from `req.params` and call `peer_relay.configure(enabled, slot_id, slot_label)`.
   - In `Domain::Peer` dispatch:
     - `"peer/listSessions"` -> `crate::rpc::peer::handle_list_sessions(...)`
     - `"peer/deliverMessage"` -> parse params into `PeerMessageRequest`, construct `PeerActionCtx`, call `ctx.handle_peer_message(&req).await`, return `{ "receipt": msg }` or `RpcError::invalid_params(err)`.
   - Thread `Some(peer_relay.clone())` through `AppState`, `ServeLauncher`, `assembly::build_runtime_tooling` into `ListSessionsTool::with_relay` and `SendToSessionTool::with_relay`.

- [ ] **Step 4: Run tests to verify they pass**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): wire peer/listSessions, peer/deliverMessage, and relay handshake"
```

---

### Task 4: Generalize Desktop `Transport` / `RpcClient` Reverse Request Handling

**Files:**
- Modify: `desktop/src/lib/rpc.ts`
- Modify: `desktop/src/tauriTransport.ts`
- Modify: `desktop/src/wsTransport.ts`
- Modify: `desktop/src/lib/rpc.test.ts`

**Interfaces:**
- Produces (`desktop/src/lib/rpc.ts`):
  - `export interface ReverseRequestFrame { id: string; method: string; params?: unknown; }`
  - `Transport.respond(id: string, result: unknown): Promise<void>`
  - `Transport.onRequest(cb: (request: ReverseRequestFrame) => void): () => void`
  - `RpcClient.onApproval(handler: (request: ApprovalRequest) => void): () => void` (filters strictly to `method === "item/toolCall/requestApproval"`)
  - `RpcClient.onReverseRequest(method: string, handler: (request: ReverseRequestFrame) => void): () => void`
  - `RpcClient.respondRaw(id: string, result: unknown): Promise<void>`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/rpc.test.ts`**

Add tests verifying:
1. `RpcClient.onApproval` receives `item/toolCall/requestApproval` requests and ignores `peer/listRemoteSessions` / `peer/forwardMessage`.
2. `RpcClient.onReverseRequest("peer/listRemoteSessions", cb)` receives only matching method frames and `respondRaw(id, payload)` forwards arbitrary JSON object to `transport.respond`.

- [ ] **Step 2: Run tests to verify they fail**

Run (in `desktop/`): `npx vitest run src/lib/rpc.test.ts`
Expected: FAIL (`onReverseRequest` / `respondRaw` not defined).

- [ ] **Step 3: Implement generalized reverse-request dispatch in `rpc.ts`, `tauriTransport.ts`, and `wsTransport.ts`**

1. In `desktop/src/lib/rpc.ts`:
   - Define `ReverseRequestFrame` (`{ id: string; method: string; params?: unknown }`).
   - Update `Transport.respond(id: string, result: unknown)` and `Transport.onRequest(cb: (request: ReverseRequestFrame) => void)`.
   - In `RpcClient`, keep `onApproval` filtering `req.method === "item/toolCall/requestApproval"` before calling `handler(req as ApprovalRequest)`.
   - Add `onReverseRequest(method: string, handler: (request: ReverseRequestFrame) => void): () => void` and `respondRaw(id: string, result: unknown): Promise<void>`.
2. Update type annotations in `desktop/src/tauriTransport.ts` and `desktop/src/wsTransport.ts` to match `ReverseRequestFrame` and `result: unknown`.

- [ ] **Step 4: Run tests to verify they pass**

Run (in `desktop/`): `npx vitest run src/lib/rpc.test.ts src/tauriTransport.test.ts src/wsTransport.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/rpc.ts desktop/src/tauriTransport.ts desktop/src/wsTransport.ts desktop/src/lib/rpc.test.ts
git commit -m "feat(desktop): generalize RpcClient reverse request dispatch"
```

---

### Task 5: Implement Desktop `PeerRelayHub` with Anti-Loop Guard

**Files:**
- Create: `desktop/src/lib/peerRelay.ts`
- Create: `desktop/src/lib/peerRelay.test.ts`

**Interfaces:**
- Consumes: `ClientRegistry`, `RpcClient` (`request`, `onReverseRequest`, `respondRaw`), `Slot` from `desktop/src/lib/slots.ts`.
- Produces (`desktop/src/lib/peerRelay.ts`):
  - `export const PEER_MAX_AUTO_EXCHANGES = 6;`
  - `export const PEER_SLOT_LIST_TIMEOUT_MS = 3000;`
  - `export interface PeerRelayHostDeps { getClient(slot: Slot): PeerRelayRpc | undefined; listConnectedSlots(): Slot[]; labelOf(slot: Slot): string; }`
  - `export class PeerRelayHub`:
    - `attachSlot(slot: Slot, client: PeerRelayRpc): () => void`
    - `handleListRemoteSessions(sourceSlot: Slot, params: ListRemoteSessionsParams): Promise<{ sessions: RemoteSessionRow[] }>`
    - `handleForwardMessage(sourceSlot: Slot, params: ForwardMessageParams): Promise<{ ok: true; receipt: string } | { ok: false; error: string }>`
    - `resetThread(slot: Slot, threadId: string): void`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/peerRelay.test.ts`**

Write tests covering:
1. `handleListRemoteSessions` fans out to all connected slots except `sourceSlot`, attaches `environment` and `environment_label`, sorts descending by `updated_at`, and skips slots that reject or exceed timeout.
2. `handleListRemoteSessions` respects `environment` substring filter (matching slot id or label case-insensitively).
3. `handleForwardMessage` returns `{ ok: false, error: ... }` immediately when target slot is not connected.
4. `handleForwardMessage` injects authoritative `from_environment` and `from_environment_label`, forwards to target's `peer/deliverMessage`, and returns `{ ok: true, receipt }`.
5. `handleForwardMessage` enforces 6-exchange bidirectional cap across `A -> B` and `B -> A`, rejects the 7th attempt, and allows again after `resetThread(slotA, threadA)`.
6. Failed deliveries do NOT increment the anti-loop counter.

- [ ] **Step 2: Run tests to verify they fail**

Run (in `desktop/`): `npx vitest run src/lib/peerRelay.test.ts`
Expected: FAIL (module not found).

- [ ] **Step 3: Implement `desktop/src/lib/peerRelay.ts`**

Implement `PeerRelayHub` with:
- Unordered pair key helper `pairKey(a: string, b: string)` where each endpoint is `${slot}:${threadId}`.
- `handleListRemoteSessions`: filter `listConnectedSlots()` excluding `sourceSlot` and non-matching `environment` filter, race each slot's `client.request("peer/listSessions", { project, limit })` against a `PEER_SLOT_LIST_TIMEOUT_MS` timer via `Promise.allSettled`, flatten and sort by `updated_at` desc, slice to `limit`.
- `handleForwardMessage`: validate target connected -> check guard count `< PEER_MAX_AUTO_EXCHANGES` -> invoke target `client.request("peer/deliverMessage", { from_environment: sourceSlot, from_environment_label: labelOf(sourceSlot), from_thread_id, from_title, from_project, to_thread_id, message })` -> increment count only on success -> return `{ ok: true, receipt }` or `{ ok: false, error }`.
- `attachSlot(slot, client)`: registers `onReverseRequest("peer/listRemoteSessions", ...)` and `onReverseRequest("peer/forwardMessage", ...)`, responds via `client.respondRaw(req.id, result)`, returns combined unsubscribe function.
- `resetThread(slot, threadId)`: deletes all entries in `exchangeCounts` whose pair contains `${slot}:${threadId}`.

- [ ] **Step 4: Run tests to verify they pass**

Run (in `desktop/`): `npx vitest run src/lib/peerRelay.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/peerRelay.ts desktop/src/lib/peerRelay.test.ts
git commit -m "feat(desktop): add PeerRelayHub with cross-slot fan-out and anti-loop guard"
```

---

### Task 6: Parse `<env>:<thread_id>` in `IncomingSessionBubble` and Wire Desktop Lifecycle

**Files:**
- Modify: `desktop/src/lib/incomingSessionMessage.ts`
- Modify: `desktop/src/lib/incomingSessionMessage.test.ts`
- Modify: `desktop/src/components/IncomingSessionBubble.tsx`
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/hooks/useThreadMutations.ts`

**Interfaces:**
- Consumes: `PeerRelayHub` from Task 5.
- Produces:
  - `IncomingSessionOrigin` peer variant gains `environment?: string`.
  - `IncomingSessionBubble` displays environment label when `origin.environment` is present and invokes `onOpenThread?.(origin.threadId, origin.environment)`.
  - `initialize` sends `{ peerRelay: true, slotId: slot, slotLabel: labelOf(slot) }`.

- [ ] **Step 1: Write failing tests in `desktop/src/lib/incomingSessionMessage.test.ts`**

Add unit tests:
1. Parses `[来自会话 prod-gpu:thread-42 | 训练任务 @ trainer] loss 降了` into `{ kind: "peer", environment: "prod-gpu", threadId: "thread-42", title: "训练任务", project: "trainer" }` and body `"loss 降了"`.
2. Parses `[来自会话 local:thread-1] hi` with `environment: "local"`, `threadId: "thread-1"`.
3. Keeps legacy `[来自会话 thread-1 | 标题 @ proj] hi` with `environment: undefined`, `threadId: "thread-1"`.
4. Rejects malformed `:thread-1` or `local:` (empty side of colon).

- [ ] **Step 2: Run tests to verify they fail**

Run (in `desktop/`): `npx vitest run src/lib/incomingSessionMessage.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement parser update, bubble badge, and Desktop wiring**

1. In `desktop/src/lib/incomingSessionMessage.ts`:
   - Add `environment?: string` to the `peer` branch of `IncomingSessionOrigin`.
   - In `parsePeerHeader`, if the first segment (`rawId`) contains `:`, split at the first `:` into `[env, tid]`; if either side is empty return `null`; otherwise set `environment: env, threadId: tid`.
2. In `desktop/src/components/IncomingSessionBubble.tsx`:
   - Extend `onOpenThread?: (threadId: string, environment?: string) => void` and optional `environmentLabelOf?: (env: string) => string`.
   - When `origin.kind === "peer" && origin.environment`, render a compact pill/suffix with `environmentLabelOf?.(origin.environment) ?? origin.environment` alongside the source label, and pass `(origin.threadId, origin.environment)` to `onOpenThread`.
3. In `desktop/src/hooks/connectionLifecycle.ts` & `desktop/src/App.tsx`:
   - Instantiate a single `PeerRelayHub` backed by `clientRegistry`, slot connection statuses, and remote profile labels (`local` -> `"本机"`, remote -> profile name or host).
   - Send `peerRelay: true, slotId: slot, slotLabel` in the `initialize` params when handshaking each slot.
   - Call `peerRelayHub.attachSlot(slot, client)` on client creation and dispose it when the slot client is torn down.
   - Call `peerRelayHub.resetThread(slot, threadId)` when the user sends a prompt (`useComposerActions.ts`) or deletes a thread (`useThreadMutations.ts`).
   - In `onOpenThread(threadId, environment)`: if `environment && environment !== activeSlot`, switch active slot to `environment` first, then select `threadId`.

- [ ] **Step 4: Run frontend test suite and typecheck/build**

Run (in `desktop/`): `npm test && npm run build`
Expected: PASS with zero TypeScript or test errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop): wire PeerRelayHub into connection lifecycle and cross-slot bubble jump"
```

---

### Task 7: Final Verification & Project Progress Docs

**Files:**
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update project management checklists and counts**

Add completed (`[x]`) items with verifiable criteria (code paths & test commands) to `docs/project-management/yi-agent-app-server.md` and `docs/project-management/desktop.md`, and sync the summary counts in `docs/project-management/README.md`.

- [ ] **Step 2: Run full verification gates**

1. Run (in `yi-agent-rs/`): `cargo fmt --all && just ci`
2. Run (in `desktop/`): `npm test && npm run build`
Expected: ALL GREEN.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/
git commit -m "docs(pm): record cross-environment session messaging completion"
```
