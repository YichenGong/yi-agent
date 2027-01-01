# Remote `app-server attach` Compatibility & Connecting-State Guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent remote connections from getting stuck in "Connecting" by detecting `app-server attach` incompatibility in a single SSH probe, failing fast on clap exit code 2, adding a 30s remote handshake timeout, always emitting machine-readable `errorCode`s on failure, and surfacing remediation in the desktop UI.

**Architecture:** The Rust Tauri backend (`desktop/src-tauri/src/remote/probe.rs` and `desktop/src-tauri/src/bridge.rs`) gains single-round-trip `YI_ATTACH_OK` probing, an `ExitVerdict::ProtocolIncompatible` fast-fail path, a 30s `REMOTE_HANDSHAKE_TIMEOUT` select branch, and non-null terminal `errorCode`s (`remote_protocol_incompatible`, `connect_retries_exhausted`, `connect_failed`). The React frontend (`RemoteSettings.tsx`, `ThreadSidebar.tsx`, and zh/en i18n bundles) displays an actionable banner for `remote_protocol_incompatible` and clears optimistic `connectRequested` state when `onConnectRemoteWorkspace` fails early.

**Tech Stack:** Rust (Tauri 2, Tokio), TypeScript, React, Vitest, Testing Library.

## Global Constraints

- **No direct commits to `main`**: Implement inside the card worktree branch; never commit directly on `main`.
- **Platform compatibility**: No Unix-only APIs added to `probe.rs` or `bridge.rs`; must compile on macOS/Linux/Windows.
- **Backward compatibility**: `parse_probe` must keep accepting legacy probe output that omits `YI_ATTACH_OK=` (returning `supports_attach: None`).
- **Zero extra SSH round-trips**: Capability check MUST ride inside `probe_command`.
- **Machine-readable error codes** (exact lowercase `snake_case` strings):
  - `remote_protocol_incompatible`
  - `connect_retries_exhausted`
  - `connect_failed`
- **Verification commands** (run from `yi-agent-rs/` unless noted):
  - Rust desktop tests: `cargo test --manifest-path desktop/src-tauri/Cargo.toml`
  - Rust desktop gate: `just desktop-rust-check`
  - Frontend tests & typecheck: `just desktop-check`

---

### Task 1: Add `YI_ATTACH_OK` Capability Detection to `remote::probe`

**Files:**
- Modify: `desktop/src-tauri/src/remote/probe.rs:28-135`
- Test: `desktop/src-tauri/src/remote/probe.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: existing `probe_command(version: &str) -> String`, `parse_probe(output: &str, expected_version: &str) -> Result<RemoteProbe, String>`.
- Produces:
  - `RemoteProbe.supports_attach: Option<bool>`
  - `probe_command` emits `YI_ATTACH_OK=1` / `YI_ATTACH_OK=0` / `YI_ATTACH_OK=` in the same SSH round-trip.

- [ ] **Step 1: Write the failing unit tests in `desktop/src-tauri/src/remote/probe.rs`**

Append these tests inside `mod tests` at the bottom of `desktop/src-tauri/src/remote/probe.rs`:

```rust
    #[test]
    fn probe_command_checks_app_server_attach_support() {
        let cmd = probe_command("0.1.31");
        assert!(cmd.contains("app-server attach --help"));
        assert!(cmd.contains("YI_ATTACH_OK="));
    }

    #[test]
    fn parse_probe_reads_attach_capability_and_keeps_legacy_default() {
        let ok = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_ATTACH_OK=1\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(ok.supports_attach, Some(true));

        let unsupported = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_ATTACH_OK=0\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(unsupported.supports_attach, Some(false));

        let absent = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=\nYI_ATTACH_OK=\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(absent.supports_attach, None);

        let legacy = parse_probe(
            "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=\nYI_PREV_VER=\n",
            "0.1.31",
        )
        .unwrap();
        assert_eq!(legacy.supports_attach, None);
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::probe::tests::parse_probe_reads_attach_capability_and_keeps_legacy_default`
Expected: FAIL to compile because `RemoteProbe` has no field `supports_attach`.

- [ ] **Step 3: Implement `supports_attach` in `desktop/src-tauri/src/remote/probe.rs`**

1. Add `pub supports_attach: Option<bool>,` to `struct RemoteProbe`.
2. Update `probe_command` to emit `YI_ATTACH_OK=$A` right after `YI_BIN_VERSION=$V`:

```rust
        "echo YI_UNAME=$(uname -sm); \
         if [ -x \"{bin}\" ]; then \
           V=$(\"{bin}\" --version 2>/dev/null | head -n 1); \
           if \"{bin}\" app-server attach --help >/dev/null 2>&1; then A=1; else A=0; fi; \
         else \
           V=''; A=''; \
         fi; \
         echo \"YI_BIN_VERSION=$V\"; \
         echo \"YI_ATTACH_OK=$A\"; \
```

3. In `parse_probe`, parse `YI_ATTACH_OK=`:

```rust
    let supports_attach = match tagged(output, "YI_ATTACH_OK=") {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
```

4. Include `supports_attach` in the returned `Ok(RemoteProbe { ... })` and fix any struct-literal constructions in `probe.rs` tests if present.

- [ ] **Step 4: Run all `remote::probe` tests to verify they pass**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::probe::tests`
Expected: PASS (all existing and new tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/probe.rs
git commit -m "feat(desktop): probe remote app-server attach capability"
```

---

### Task 2: Fail Fast on Remote CLI Protocol Incompatibility in `bridge.rs`

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:740-788` (`ExitVerdict`, `classify_exit_with_code`, helper predicates)
- Modify: `desktop/src-tauri/src/bridge.rs:930-1085` (supervisor match on `ExitVerdict`)
- Modify: `desktop/src-tauri/src/bridge.rs:1900-1920` (`connect_remote` error code mapping)
- Modify: `desktop/src-tauri/src/bridge.rs:2110-2135` (`ensure_installed` capability gate)
- Test: `desktop/src-tauri/src/bridge.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `RemoteProbe.supports_attach: Option<bool>` from Task 1.
- Produces:
  - `ExitVerdict::ProtocolIncompatible`
  - `fn is_protocol_incompatible_error(text: &str) -> bool`
  - `fn classify_connect_error(error: &str) -> &'static str` (returns `"host_key_untrusted"`, `"remote_protocol_incompatible"`, or `"connect_failed"`)
  - Emits `errorCode = "remote_protocol_incompatible"` and stops retries (`unmark_desired`).

- [ ] **Step 1: Write the failing unit tests in `desktop/src-tauri/src/bridge.rs`**

Add these tests next to `classify_exit_with_code_prioritizes_host_key_then_binary_missing` in `desktop/src-tauri/src/bridge.rs`:

```rust
    #[test]
    fn classify_exit_with_code_detects_attach_protocol_incompatibility() {
        assert_eq!(
            classify_exit_with_code(
                Some(2),
                "error: unexpected argument 'attach' found\n\nUsage: yi-agent app-server [OPTIONS]"
            ),
            ExitVerdict::ProtocolIncompatible
        );
        assert_eq!(
            classify_exit_with_code(
                Some(2),
                "error: unrecognized subcommand 'attach'\n"
            ),
            ExitVerdict::ProtocolIncompatible
        );
        // Host key untrusted still takes highest priority.
        assert_eq!(
            classify_exit_with_code(
                Some(2),
                "Host key verification failed.\nerror: unexpected argument 'attach' found"
            ),
            ExitVerdict::HostKeyUntrusted
        );
        // Unrelated exit code 2 without attach mismatch still retries.
        assert_eq!(
            classify_exit_with_code(Some(2), "ssh: connection closed by remote host"),
            ExitVerdict::Retry
        );
    }

    #[test]
    fn classify_connect_error_maps_machine_readable_codes() {
        assert_eq!(
            classify_connect_error("Host key verification failed."),
            "host_key_untrusted"
        );
        assert_eq!(
            classify_connect_error(
                "remote yi-agent (0.1.31) does not support `app-server attach`"
            ),
            "remote_protocol_incompatible"
        );
        assert_eq!(
            classify_connect_error("ssh: connect to host example.com port 22: Operation timed out"),
            "connect_failed"
        );
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml classify_exit_with_code_detects_attach_protocol_incompatibility`
Expected: FAIL to compile (`ExitVerdict::ProtocolIncompatible` and `classify_connect_error` not found).

- [ ] **Step 3: Implement protocol-incompatibility detection and fast-fail in `desktop/src-tauri/src/bridge.rs`**

1. Update `ExitVerdict` and add pure helpers right next to `classify_exit_with_code`:

```rust
#[derive(Debug, PartialEq, Eq)]
enum ExitVerdict {
    /// 主机指纹未信任：立即停手，等用户点「信任此主机」。
    HostKeyUntrusted,
    /// 远端 `yi-agent` 不支持 `app-server attach`（旧版本或同号旧包）：确定性不兼容，立即停手。
    ProtocolIncompatible,
    /// 远端 `yi-agent` 二进制不见了（退出码 127 / 找不到文件）：可以自愈一次。
    BinaryMissing,
    /// 其它失败：照常退避重试，直到 5 次用尽。
    Retry,
}

fn is_protocol_incompatible_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("does not support `app-server attach`")
        || lower.contains("does not support app-server attach")
    {
        return true;
    }
    lower.contains("attach")
        && (lower.contains("unexpected argument") || lower.contains("unrecognized subcommand"))
}

fn classify_connect_error(error: &str) -> &'static str {
    if is_host_key_error(error) {
        "host_key_untrusted"
    } else if is_protocol_incompatible_error(error) {
        "remote_protocol_incompatible"
    } else {
        "connect_failed"
    }
}

fn classify_exit_with_code(exit_code: Option<i32>, stderr_tail: &str) -> ExitVerdict {
    if is_host_key_error(stderr_tail) {
        ExitVerdict::HostKeyUntrusted
    } else if is_protocol_incompatible_error(stderr_tail) {
        ExitVerdict::ProtocolIncompatible
    } else if exit_code == Some(127) || is_binary_missing_error(stderr_tail) {
        ExitVerdict::BinaryMissing
    } else {
        ExitVerdict::Retry
    }
}
```

2. In the supervisor `match classify_exit_with_code(last_exit_code, &tail)`, add the `ExitVerdict::ProtocolIncompatible` arm right after `HostKeyUntrusted`:

```rust
                            ExitVerdict::ProtocolIncompatible => {
                                let reason = if tail.is_empty() {
                                    "remote yi-agent binary does not support `app-server attach`"
                                        .to_string()
                                } else {
                                    tail
                                };
                                let state = app.state::<Sidecar>();
                                state.set_state(
                                    &app,
                                    &key,
                                    SlotState::Disconnected,
                                    Some(reason),
                                    Some("remote_protocol_incompatible".to_string()),
                                );
                                state.unmark_desired(&key);
                                eprintln!(
                                    "[{}] remote binary does not support app-server attach; stopping retries",
                                    key.as_str()
                                );
                                return;
                            }
```

3. In `ensure_installed`, right after `let probe = parse_probe(&output, version)?;`, reject incompatible already-installed binaries when `from.is_none()`:

```rust
    if probe.version_installed && probe.supports_attach == Some(false) && from.is_none() {
        let reported = probe.reported_version.as_deref().unwrap_or(version);
        return Err(format!(
            "remote yi-agent ({reported}) does not support `app-server attach`; upgrade the remote binary or reinstall from a compatible local build"
        ));
    }
```

4. In `connect_remote` (`Err(error)` branch), replace the `if is_host_key_error` block with:

```rust
            let code = Some(classify_connect_error(&error).to_string());
```

- [ ] **Step 4: Run targeted `bridge` tests to verify they pass**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml classify_`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "fix(desktop): fail fast on incompatible remote app-server attach"
```

---

### Task 3: Add Remote Handshake Timeout and Terminal `errorCode` in `bridge.rs`

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:825-915` (supervisor `tokio::select!` handshake deadline)
- Modify: `desktop/src-tauri/src/bridge.rs:1100-1135` (`REMOTE_MAX_RETRIES` exhaustion `errorCode` + `REMOTE_HANDSHAKE_TIMEOUT`)
- Test: `desktop/src-tauri/src/bridge.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `ProfileKey`, `SlotState::Disconnected`, `kill_sidecar` / `clear_child` in `bridge.rs`.
- Produces:
  - `const REMOTE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);`
  - `fn remote_handshake_deadline(slot: &ProfileKey, reached_connected: bool, started_at: tokio::time::Instant, timeout: Duration) -> Option<tokio::time::Instant>`
  - Emits `errorCode = "connect_retries_exhausted"` when all `REMOTE_MAX_RETRIES` attempts fail.

- [ ] **Step 1: Write the failing unit test in `desktop/src-tauri/src/bridge.rs`**

Add inside `mod tests` in `desktop/src-tauri/src/bridge.rs`:

```rust
    #[test]
    fn remote_handshake_deadline_only_applies_to_unconnected_remote_slots() {
        let now = tokio::time::Instant::now();
        let timeout = Duration::from_secs(30);
        let remote = ProfileKey::Remote("gpu".to_string());

        assert_eq!(
            remote_handshake_deadline(&remote, false, now, timeout),
            Some(now + timeout)
        );
        assert_eq!(remote_handshake_deadline(&remote, true, now, timeout), None);
        assert_eq!(
            remote_handshake_deadline(&ProfileKey::Local, false, now, timeout),
            None
        );
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote_handshake_deadline_only_applies_to_unconnected_remote_slots`
Expected: FAIL to compile (`remote_handshake_deadline` not found).

- [ ] **Step 3: Implement `REMOTE_HANDSHAKE_TIMEOUT` and `connect_retries_exhausted` in `desktop/src-tauri/src/bridge.rs`**

1. Near `REMOTE_MAX_RETRIES`, define:

```rust
/// 远端槽位拉起 ssh 后等待首帧合法 JSON-RPC 的上限。
///
/// 防止跳板机黑洞或远端 daemon 挂死时子进程既不退出也不吐帧，导致槽位永久卡在
/// `Connecting`。覆盖 ProxyJump + 远端冷启动常驻进程所需时间。
const REMOTE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

fn remote_handshake_deadline(
    slot: &ProfileKey,
    reached_connected: bool,
    started_at: tokio::time::Instant,
    timeout: Duration,
) -> Option<tokio::time::Instant> {
    if matches!(slot, ProfileKey::Remote(_)) && !reached_connected {
        Some(started_at + timeout)
    } else {
        None
    }
}
```

2. In the supervisor `Ok(mut rx)` block:
   - Record `let attempt_started_at = tokio::time::Instant::now();`.
   - Extend the local `enum Next` with `HandshakeTimeout`.
   - Compute `let handshake_deadline = remote_handshake_deadline(&key, reached_connected, attempt_started_at, REMOTE_HANDSHAKE_TIMEOUT);`.
   - Add `_ = await_batch_deadline(handshake_deadline) => Next::HandshakeTimeout,` to `tokio::select!`.
   - Handle `Next::HandshakeTimeout`:

```rust
                            Next::HandshakeTimeout => {
                                flush_buffered(&app, &key, &mut batcher);
                                append_tail(
                                    &mut stderr_buf,
                                    "remote handshake timed out waiting for app-server response",
                                );
                                eprintln!(
                                    "[{}] remote handshake timed out after {}s; killing ssh",
                                    key.as_str(),
                                    REMOTE_HANDSHAKE_TIMEOUT.as_secs()
                                );
                                kill_sidecar(&app, &key);
                                break;
                            }
```

3. In the `!should_retry(&key, consecutive_restarts)` block, pass `Some("connect_retries_exhausted".to_string())`:

```rust
                app.state::<Sidecar>().set_state(
                    &app,
                    &key,
                    SlotState::Disconnected,
                    Some(reason.clone()),
                    Some("connect_retries_exhausted".to_string()),
                );
```

- [ ] **Step 4: Run Rust desktop tests and `just desktop-rust-check`**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml`
Then from `yi-agent-rs/`: `just desktop-rust-check`
Expected: All Rust tests and clippy/check gates PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "fix(desktop): guard remote connecting state with handshake timeout and error codes"
```

---

### Task 4: Surface `remote_protocol_incompatible` Banner & Guard Sidebar Optimistic Connecting State

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts:220-230`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts:220-230`
- Modify: `desktop/src/RemoteSettings.tsx:590-665`
- Modify: `desktop/src/components/ThreadSidebar.tsx:600-605, 2566-2597`
- Test: `desktop/src/components/ThreadSidebar.remote.test.tsx`
- Test: `desktop/src/RemoteSettings.test.tsx` (or add test in existing `RemoteSettings` test file; check exact filename first)

**Interfaces:**
- Consumes:
  - `slot.errorCode === "remote_protocol_incompatible"` from Task 2.
  - `onConnectRemoteWorkspace?: (serverId: Slot) => void | Promise<unknown>` in `ThreadSidebar.tsx`.
- Produces:
  - i18n keys `settings.remoteServer.protocolIncompatibleHint` in zh and en.
  - Warning banner in `RemoteSettings.tsx` when `slot?.errorCode === "remote_protocol_incompatible"`.
  - Automatic cleanup of `connectRequested` in `ThreadSidebar.tsx` when `onConnectRemoteWorkspace` rejects or resolves to `null`.

- [ ] **Step 1: Write the failing frontend tests**

1. In `desktop/src/components/ThreadSidebar.remote.test.tsx`, add a test verifying optimistic `"connecting"` clears when `onConnectRemoteWorkspace` resolves to `null` (early failure before status leaves `disconnected`):

```tsx
  it("clears optimistic connecting state when onConnectRemoteWorkspace resolves to null", async () => {
    let resolveConnect!: (value: unknown) => void;
    const onConnectRemoteWorkspace = vi.fn(
      () => new Promise((resolve) => { resolveConnect = resolve; }),
    );
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [
        remoteWorkspace({ connectionState: "disconnected" }),
      ],
      environmentServers: [SERVER],
      onConnectRemoteWorkspace,
    });

    const connectBtn = container.querySelector("[data-remote-connect]");
    expect(connectBtn).not.toBeNull();
    fireEvent.click(connectBtn!);
    expect(container.querySelector('[data-remote-status-row="connecting"]')).not.toBeNull();

    resolveConnect(null);
    await waitFor(() => {
      expect(container.querySelector('[data-remote-status-row="connecting"]')).toBeNull();
    });
  });
```

2. In the existing `RemoteSettings` test file (find with `rg --files desktop/src | grep -i RemoteSettings`), add a test rendering a server slot with `errorCode: "remote_protocol_incompatible"` and asserting the incompatibility hint banner is rendered.

- [ ] **Step 2: Run the frontend tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.remote.test.tsx`
Expected: FAIL because `connectRequested` remains set after `resolveConnect(null)`.

- [ ] **Step 3: Implement i18n keys, `RemoteSettings.tsx` banner, and `ThreadSidebar.tsx` cleanup**

1. In `desktop/src/lib/i18n/messages/zh/settings.ts` right after `settings.remoteServer.binaryMissingHint`:

```ts
  "settings.remoteServer.protocolIncompatibleHint":
    "远端 yi-agent 版本不支持常驻 app-server attach 协议，请重新安装或从本地选择匹配版本。",
```

2. In `desktop/src/lib/i18n/messages/en/settings.ts` right after `settings.remoteServer.binaryMissingHint`:

```ts
  "settings.remoteServer.protocolIncompatibleHint":
    "The remote yi-agent binary does not support the persistent app-server attach protocol. Reinstall or upload a compatible build.",
```

3. In `desktop/src/RemoteSettings.tsx`:
   - Add `const protocolIncompatible = slot?.errorCode === "remote_protocol_incompatible";`.
   - Render a `RowWarningBanner` right after the `binaryMissing` banner:

```tsx
      {protocolIncompatible ? (
        <RowWarningBanner
          message={t("settings.remoteServer.protocolIncompatibleHint")}
          actionLabel={t("settings.remoteServer.reinstallAndConnect")}
          onAction={() => onReinstall(server.id)}
          disabled={busy}
        />
      ) : null}
```

   *(Note: verify the exact prop name for reinstall/upload on `ServerCard` in `RemoteSettings.tsx`—use the exact same handler and `disabled` prop as the `binaryMissing` banner right above it.)*

4. In `desktop/src/components/ThreadSidebar.tsx`:
   - Update prop type: `onConnectRemoteWorkspace?: (serverId: Slot) => void | Promise<unknown>;`
   - Add helper `clearConnectRequestedKey(key: string)` and update `requestRemoteConnect`:

```ts
  const clearConnectRequestedKey = (key: string) => {
    setConnectRequested((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Set(prev);
      next.delete(key);
      return next;
    });
  };

  const requestRemoteConnect = (ws: Extract<UnifiedWorkspace, { kind: "remote" }>) => {
    setConnectRequested((prev) => {
      if (prev.has(ws.key)) return prev;
      const next = new Set(prev);
      next.add(ws.key);
      return next;
    });
    const result = onConnectRemoteWorkspace?.(ws.serverId);
    if (result && typeof (result as Promise<unknown>).then === "function") {
      void (result as Promise<unknown>).then(
        (client) => {
          if (client == null) clearConnectRequestedKey(ws.key);
        },
        () => clearConnectRequestedKey(ws.key),
      );
    }
  };
```

- [ ] **Step 4: Run `just desktop-check` and targeted Vitest suites**

Run from `yi-agent-rs/`: `just desktop-check`
Expected: TypeScript typecheck and all Vitest tests PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts desktop/src/RemoteSettings.tsx desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.remote.test.tsx
git commit -m "fix(desktop): surface remote protocol mismatch and clear failed optimistic connect"
```
