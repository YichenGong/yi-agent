# Remote `app-server attach` Compatibility Detection & Connecting-State Guard Design

**Date:** 2027-01-01
**Status:** Proposed
**Scope:** `desktop/src-tauri/src/remote/probe.rs`, `desktop/src-tauri/src/bridge.rs`, `desktop/src/RemoteSettings.tsx`, `desktop/src/components/ThreadSidebar.tsx`, `desktop/src/lib/i18n/messages/{zh,en}/settings.ts`

---

## 1. Background & Root Cause

On 2027-01-01, connecting the desktop app to remote server `AgenticDev` remained stuck in "Connecting" indefinitely and could not be used. Investigation identified four compounding defects:

1. **Version-only probe missed CLI capability incompatibility (`probe.rs` + `bridge.rs::ensure_installed`)**:
   - The desktop app bundled after commit `53cfc1a50` (`feat(desktop): attach to persistent remote app-server`) invokes `exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server attach`, while `DEFAULT_BINARY_VERSION` remained `0.1.31`.
   - `probe_command` only checked `"$BIN" --version`. The remote host already had the released `v0.1.31` binary (without `app-server attach`), which matched `version_matches("yi-agent 0.1.31", "0.1.31") == true`. `ensure_installed` therefore short-circuited and launched the incompatible binary.
   - The same failure also occurs whenever a user configures an older `binary_version` that predates `app-server attach`.

2. **Deterministic CLI incompatibility fell into the 5-attempt retry loop (`bridge.rs::classify_exit_with_code`)**:
   - `yi-agent app-server attach` exited immediately with clap usage error `EXIT=2` (`error: unexpected argument 'attach' found`).
   - `classify_exit_with_code` only classified `HostKeyUntrusted` and `BinaryMissing` (exit `127`). Exit `2` fell into `ExitVerdict::Retry`.
   - During the 5 exponential backoff rounds, the supervisor only called `note_error` without `set_state`, leaving the UI in `Connecting` for >30 seconds on a deterministic failure.

3. **No handshake timeout on `Connecting` & missing `errorCode` on terminal failure (`bridge.rs`)**:
   - After `spawn_once` sets `SlotState::Connecting`, the supervisor waits for the first valid JSON-RPC frame before transitioning to `Connected`. If `ssh` or the remote daemon hangs without exiting (e.g., dead ProxyJump tunnel, remote process hang), the slot stays in `Connecting` forever.
   - When all `REMOTE_MAX_RETRIES` (5) attempts are exhausted, or when `connect_remote` fails with a non-host-key error, `set_state(..., SlotState::Disconnected, Some(reason), None)` omits `error_code`. On the frontend, `toneOfStatusRow` (`desktop/src/hooks/useRemoteEnvironments.ts`) renders `"error"` only when `errorCode` is non-empty, so failures appear as plain offline gray dots instead of actionable error states.

4. **Frontend error handling & optimistic connecting state (`RemoteSettings.tsx`, `ThreadSidebar.tsx`)**:
   - `RemoteSettings.tsx` only provides dedicated remediation banners for `host_key_untrusted` and `remote_binary_missing`, with no guidance for `remote_protocol_incompatible`.
   - In `ThreadSidebar.tsx`, clicking connect adds `ws.key` to optimistic `connectRequested`, which is only cleared when `ws.connectionState` leaves `"disconnected"` or when the server is explicitly disconnected. If `onConnectRemoteWorkspace` fails before any status transition leaves `"disconnected"`, the row can stay optimistically stuck in `"connecting"`.

---

## 2. Goals & Non-Goals

### Goals
- Detect remote `app-server attach` capability inside the existing single SSH probe round-trip (`YI_ATTACH_OK=0|1`), with zero extra SSH round-trips.
- Fail fast with machine-readable `errorCode = "remote_protocol_incompatible"` (both during probe and during supervisor exit classification) instead of burning 5 retry rounds on deterministic CLI incompatibility.
- Bound the remote `Connecting` handshake wait in the supervisor with a deterministic timeout (`REMOTE_HANDSHAKE_TIMEOUT = 30s`) so a hung SSH/remote daemon cannot leave a slot stuck in `Connecting` forever.
- Always emit a non-empty `errorCode` when remote connection gives up (`connect_retries_exhausted`) or fails during install/probe (`host_key_untrusted` / `remote_protocol_incompatible` / `connect_failed`), so the UI consistently shows an error state rather than plain offline.
- Surface an actionable remediation hint for `remote_protocol_incompatible` in `RemoteSettings.tsx` (both zh and en) and ensure `ThreadSidebar.tsx` clears optimistic `connectRequested` if `onConnectRemoteWorkspace` rejects or resolves to `null`.

### Non-Goals
- Do not change the persistent remote `app-server attach` protocol itself or fall back to legacy non-persistent `app-server --listen stdio://`.
- Do not alter the release tagging or `Cargo.toml` versioning workflow.
- Do not change `LOCAL_SLOT` retry behavior (`ProfileKey::Local` remains infinite-retry with no remote handshake timeout).

---

## 3. Detailed Design

### 3.1 Single-Round-Trip Capability Probe (`desktop/src-tauri/src/remote/probe.rs`)

Extend `probe_command(version: &str)` so that when `bin` exists and is executable, it also probes `attach` subcommand support in the same SSH command:

```sh
if [ -x "{bin}" ]; then
  V=$("{bin}" --version 2>/dev/null | head -n 1);
  if "{bin}" app-server attach --help >/dev/null 2>&1; then A=1; else A=0; fi;
else
  V=''; A='';
fi;
echo "YI_BIN_VERSION=$V";
echo "YI_ATTACH_OK=$A";
```

Extend `RemoteProbe`:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbe {
    pub target: &'static str,
    pub version_installed: bool,
    pub reported_version: Option<String>,
    /// Whether the probed remote binary supports `app-server attach`.
    /// `None` when the binary is absent or when parsing legacy probe output
    /// that omits `YI_ATTACH_OK=`.
    pub supports_attach: Option<bool>,
    pub tools: RemoteTools,
    pub prev_version: Option<String>,
}
```

Parsing rules in `parse_probe`:
- `YI_ATTACH_OK=1` -> `Some(true)`
- `YI_ATTACH_OK=0` -> `Some(false)`
- Missing or empty `YI_ATTACH_OK=` -> `None` (preserves backward compatibility with existing fixture tests).

### 3.2 Probe-Time & Runtime Protocol Incompatibility Detection (`desktop/src-tauri/src/bridge.rs`)

#### A. Probe-time check in `ensure_installed` & `connect_remote`
- When `probe.version_installed && probe.supports_attach == Some(false) && from.is_none()`:
  - Do **not** short-circuit as "installed and ready", and do **not** blindly re-upload the same cached release tarball (which would have the same incompatible binary).
  - Return a structured error string containing a stable prefix/marker checked by a pure helper `is_protocol_incompatible_error(&str) -> bool`:
    - e.g., `format!("remote yi-agent ({reported}) does not support `app-server attach`; upgrade the remote binary or install a compatible build")`
  - When `from.is_some()` (the user explicitly selected a local binary file to upload), proceed with installation so the user can manually recover with a compatible build.
- In `connect_remote` error handling:
  - Classify `errorCode` via a pure helper `classify_connect_error(error: &str) -> &'static str`:
    1. `is_host_key_error(error)` -> `"host_key_untrusted"`
    2. `is_protocol_incompatible_error(error)` -> `"remote_protocol_incompatible"`
    3. Otherwise -> `"connect_failed"`
  - Always pass `Some(code.to_string())` to `state.set_state(..., SlotState::Disconnected, Some(error.clone()), Some(code.to_string()))`.

#### B. Runtime exit classification in `classify_exit_with_code`
- Add `ExitVerdict::ProtocolIncompatible` to `enum ExitVerdict`.
- Define pure predicate `is_protocol_incompatible_exit(exit_code: Option<i32>, stderr_tail: &str) -> bool`:
  - Matches when stderr indicates clap rejected `attach` (case-insensitive check for `unexpected argument` or `unrecognized subcommand` together with `attach`, OR `is_protocol_incompatible_error(stderr_tail)`).
  - When `exit_code == Some(2)` AND stderr matches the clap `attach` rejection (or even if `exit_code` is `None` in synthetic tests while stderr contains both phrases), classify as `ExitVerdict::ProtocolIncompatible`.
- Priority order in `classify_exit_with_code`:
  1. `HostKeyUntrusted`
  2. `ProtocolIncompatible`
  3. `BinaryMissing`
  4. `Retry`
- Supervisor handling for `ExitVerdict::ProtocolIncompatible`:
  - Immediately call `state.set_state(&app, &key, SlotState::Disconnected, Some(reason), Some("remote_protocol_incompatible".to_string()))`.
  - Call `state.unmark_desired(&key)` and `return` (zero backoff retries).

### 3.3 Remote Handshake Timeout & Terminal `errorCode` (`desktop/src-tauri/src/bridge.rs`)

- Define `const REMOTE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);`.
- Extract a pure helper `remote_handshake_deadline(slot: &ProfileKey, reached_connected: bool, started_at: tokio::time::Instant, timeout: Duration) -> Option<tokio::time::Instant>`:
  - Returns `Some(started_at + timeout)` only when `matches!(slot, ProfileKey::Remote(_)) && !reached_connected`.
  - Returns `None` for `ProfileKey::Local` or once `reached_connected == true`.
- In the supervisor event loop's `tokio::select!`:
  - Add a third arm `_ = await_optional_deadline(handshake_deadline) => Next::HandshakeTimeout`.
  - On `Next::HandshakeTimeout`:
    - Flush any buffered stdout, append `"remote handshake timed out after 30s waiting for app-server response"` to `stderr_buf`, kill the hung child process (`kill_child_only` / `clear_child`), and break out of the inner loop so the normal retry/give-up machinery runs.
- In the `REMOTE_MAX_RETRIES` exhaustion branch (`!should_retry(&key, consecutive_restarts)`):
  - Pass `Some("connect_retries_exhausted".to_string())` instead of `None` to `set_state(..., SlotState::Disconnected, Some(reason.clone()), Some("connect_retries_exhausted".to_string()))`.

### 3.4 Frontend Remediation & Optimistic State Guard

1. **`desktop/src/RemoteSettings.tsx` & `desktop/src/lib/i18n/messages/{zh,en}/settings.ts`**:
   - Recognize `const protocolIncompatible = slot?.errorCode === "remote_protocol_incompatible";`.
   - Render a `RowWarningBanner` explaining that the remote `yi-agent` binary does not support `app-server attach` (version mismatch or outdated binary), with an action button to open/trigger local binary upload or reinstall (`reinstall` / `installFromFile` if available on the card; reuse the existing reinstall/upload flow without inventing new backend commands).
   - Add matching zh/en i18n keys:
     - `settings.remoteServer.protocolIncompatibleHint`
     - `settings.remoteServer.reinstallFromFile` (or reuse `settings.remoteServer.reinstallAndConnect` / existing upload trigger—verify exact props on `ServerCard` during implementation).

2. **`desktop/src/components/ThreadSidebar.tsx`**:
   - Update `onConnectRemoteWorkspace?: (serverId: Slot) => void | Promise<unknown>` so `requestRemoteConnect` can observe completion.
   - If `onConnectRemoteWorkspace` returns a Promise, attach a `.then((res) => { if (res == null) clearConnectRequestedKey(ws.key); }, () => clearConnectRequestedKey(ws.key))` handler so an early failure that never leaves `disconnected` never leaves `ws.key` stuck in optimistic `"connecting"`.
   - Also keep the existing `useEffect` that clears `connectRequested` whenever `ws.connectionState !== "disconnected"`.

---

## 4. Global Constraints

- **No direct commits to `main`**: All work happens in a git worktree branch and merges via `git merge --no-ff` + `just ci-merge`.
- **Platform compatibility**: Rust code in `desktop/src-tauri/` must compile cleanly on macOS/Linux/Windows (no Unix-only syscalls added to `probe.rs` or `bridge.rs`).
- **Backward compatibility**: `parse_probe` must continue accepting legacy probe output without `YI_ATTACH_OK=` (yielding `supports_attach: None`).
- **Zero extra SSH round-trips**: Capability probing MUST ride inside the existing `probe_command`.
- **Machine-readable error codes**: Use lowercase `snake_case` matching existing codes (`host_key_untrusted`, `remote_binary_missing`):
  - `remote_protocol_incompatible`
  - `connect_retries_exhausted`
  - `connect_failed`
- **Verification gates**:
  - Rust desktop crate: `just desktop-rust-check` (and targeted `cargo test` in `desktop/src-tauri`)
  - Desktop frontend: `just desktop-check` (TypeScript + Vitest)

---

## 5. Verification Plan

1. **Unit tests (Rust, `desktop/src-tauri`)**:
   - `probe.rs`: `probe_command` emits `YI_ATTACH_OK=`; `parse_probe` parses `YI_ATTACH_OK=1`, `YI_ATTACH_OK=0`, empty `YI_ATTACH_OK=`, and legacy output omitting `YI_ATTACH_OK=`.
   - `bridge.rs`: `classify_exit_with_code` returns `ProtocolIncompatible` for exit 2 + `unexpected argument 'attach'` and `unrecognized subcommand 'attach'`, preserves `HostKeyUntrusted` priority over `ProtocolIncompatible`, and keeps normal errors on `Retry`.
   - `bridge.rs`: `classify_connect_error` maps host key, protocol incompatible, and generic errors to `host_key_untrusted`, `remote_protocol_incompatible`, and `connect_failed`.
   - `bridge.rs`: `remote_handshake_deadline` returns `Some` for remote `!reached_connected`, `None` for remote `reached_connected`, and `None` for `ProfileKey::Local`.
2. **Unit tests (Frontend, `desktop/src`)**:
   - `RemoteSettings` test: renders `protocolIncompatibleHint` banner when `errorCode === "remote_protocol_incompatible"`.
   - `ThreadSidebar.remote.test.tsx`: clears optimistic `connecting` state when `onConnectRemoteWorkspace` resolves to `null` or rejects while `connectionState` stays `"disconnected"`.
3. **CI gates**:
   - `just desktop-rust-check` and `just desktop-check` pass cleanly.
