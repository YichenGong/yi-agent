# Mobile LAN Direct Acceleration Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable mobile (iOS) clients on the same Wi-Fi LAN as the desktop sidecar to connect directly over local WebSocket (`ws://<lan-ip>:<port>/ws`) via automatic relay-assisted discovery and Happy Eyeballs racing, falling back seamlessly to the public relay whenever off-LAN or after IP changes.

**Architecture:** The Rust app-server binds its merged WS frontend on `0.0.0.0:19735` (falling back to `0.0.0.0:0` on conflict), keeps the relay bridge pointed at `127.0.0.1:<port>`, and dynamically discovers the active RFC 1918 IPv4 address via a zero-packet UDP route lookup to advertise `lanUrls` in `initialize` responses to non-local clients. The iOS/desktop frontend persists `lanUrls` in `RemoteConfig`, races LAN sockets with a 250ms head start against the relay in `racedWsTransport` (used by `transportFactory` for the primary remote slot), refreshes `lanUrls` on every `initialize`, and enables iOS Local Network permission + `NSAllowsLocalNetworking`.

**Tech Stack:** Rust (`yi-agent-app-server`, stdlib `std::net::UdpSocket`, `tokio::net::TcpListener`), TypeScript (`desktop/src`), Vitest, iOS `Info.plist`.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-11-29-mobile-lan-direct-acceleration-design.md`
- Zero new Cargo or npm dependencies.
- All LAN WS connections MUST continue using the existing `?token=` authentication through `PairingState::authenticate` (`DeviceStore`); never weaken auth.
- Never put real relay domains, real LAN IPs from user machines, or session tokens in code, tests, comments, or commit messages (`just secret-check`).
- Backward compatibility: old servers omit `lanUrls` (client ignores gracefully); old clients ignore `lanUrls` in `initialize`; desktop local stdio clients never see `lanUrls` and never use `racedWsTransport`.
- Before final completion: run `cargo fmt --all` and `just ci` in `yi-agent-rs/`, and `npm test` + `npm run build` in `desktop/`.

---

## File Structure

- Create: `yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs` — `DEFAULT_LAN_WS_PORT`, `bind_lan_ws_listener`, `is_lan_ipv4`, `detect_primary_lan_ipv4`, `format_lan_ws_urls`, `discover_lan_ws_urls` + unit tests.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` — register `pub(crate) mod lan_direct;`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` — bind `0.0.0.0:19735` (fallback `0.0.0.0:0`), connect relay bridge to `ws://127.0.0.1:<port>/ws`, pass `lan_ws_port: Option<u16>` to `serve()`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` & `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs` — accept `lan_ws_port: Option<u16>` in `serve()`, include `"lanUrls"` in `"initialize"` response for non-local clients when available.
- Modify: `desktop/src-tauri/gen/apple/desktop_iOS/Info.plist` — add `NSLocalNetworkUsageDescription` and `NSAppTransportSecurity.NSAllowsLocalNetworking = true`.
- Modify: `desktop/src/lib/remoteConfig.ts` & `desktop/src/lib/remoteConfig.test.ts` — add `lanUrls?: string[]` to `RemoteConfig`, `parseLanUrls`, and `updateRemoteLanUrls`.
- Modify: `desktop/src/wsTransport.ts` & `desktop/src/wsTransport.test.ts` — add `LAN_HEAD_START_MS = 250` and `racedWsTransport(lanUrls, relayUrl, token, opts)`.
- Modify: `desktop/src/transportFactory.ts` & `desktop/src/transportFactory.test.ts` — use `racedWsTransport` for `slot === LOCAL_SLOT` when `config.lanUrls?.length > 0`.
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts` & `desktop/src/hooks/useHandshakeRecovery.test.ts` — persist `initialized.lanUrls` via `updateRemoteLanUrls` after remote `initialize`.

---

### Task 1: Rust `lan_direct` module (port binding + private IPv4 discovery)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Produces:
  - `pub(crate) const DEFAULT_LAN_WS_PORT: u16 = 19735;`
  - `pub(crate) async fn bind_lan_ws_listener(preferred_port: u16) -> std::io::Result<tokio::net::TcpListener>`
  - `pub(crate) fn is_lan_ipv4(ip: std::net::Ipv4Addr) -> bool`
  - `pub(crate) fn format_lan_ws_urls(ips: &[std::net::Ipv4Addr], port: u16) -> Vec<String>`
  - `pub(crate) fn discover_lan_ws_urls(port: u16) -> Vec<String>`

- [ ] **Step 1: Register `mod lan_direct;` in `lib.rs` and create `lan_direct.rs` with failing tests**

In `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`, add `pub(crate) mod lan_direct;`.

Create `yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs` with stubs (`todo!()`) and full unit tests:

```rust
//! 局域网直连（LAN direct）辅助：默认端口绑定与本机私网 IPv4 发现。

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

/// 桌面侧车 WS 前端默认局域网监听端口；被占用时自动回退系统分配端口。
pub(crate) const DEFAULT_LAN_WS_PORT: u16 = 19735;

/// 仅接受 RFC 1918 私有网段（10/8、172.16/12、192.168/16）。
pub(crate) fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    todo!()
}

/// 过滤非私网 IP、去重保序并拼成 `ws://<ip>:<port>/ws`。
pub(crate) fn format_lan_ws_urls(ips: &[Ipv4Addr], port: u16) -> Vec<String> {
    todo!()
}

/// 通过内核路由表探测当前活跃出口私网 IPv4（不发任何网络包）。
pub(crate) fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    todo!()
}

/// 发现当前可供同局域网客户端直连的 WS URL 列表。
pub(crate) fn discover_lan_ws_urls(port: u16) -> Vec<String> {
    todo!()
}

/// 优先绑定 `0.0.0.0:<preferred_port>`，端口被占用或绑定失败时回退 `0.0.0.0:0`。
pub(crate) async fn bind_lan_ws_listener(
    preferred_port: u16,
) -> std::io::Result<tokio::net::TcpListener> {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_lan_ipv4_accepts_only_rfc1918_private_addresses() {
        assert!(is_lan_ipv4(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 16, 0, 1)));
        assert!(is_lan_ipv4(Ipv4Addr::new(172, 31, 255, 254)));
        assert!(is_lan_ipv4(Ipv4Addr::new(192, 168, 1, 5)));

        assert!(!is_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(172, 32, 0, 1)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(!is_lan_ipv4(Ipv4Addr::new(0, 0, 0, 0)));
    }

    #[test]
    fn format_lan_ws_urls_filters_deduplicates_and_formats() {
        let ips = [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(10, 0, 0, 5),
        ];
        assert_eq!(
            format_lan_ws_urls(&ips, 19735),
            vec![
                "ws://192.168.1.10:19735/ws".to_string(),
                "ws://10.0.0.5:19735/ws".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn bind_lan_ws_listener_uses_preferred_port_and_falls_back_when_occupied() {
        // 先占一个系统分配的临时端口作为“被占用端口”夹具。
        let occupied = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let fallback = bind_lan_ws_listener(occupied_port).await.unwrap();
        let fallback_addr = fallback.local_addr().unwrap();
        assert_ne!(fallback_addr.port(), 0);
        assert_ne!(fallback_addr.port(), occupied_port);
        assert_eq!(fallback_addr.ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        // 释放后再按该端口绑定，应当能直接拿到该端口（小概率被外部抢占则不硬失败）。
        drop(occupied);
        let rebound = bind_lan_ws_listener(occupied_port).await.unwrap();
        assert_ne!(rebound.local_addr().unwrap().port(), 0);
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lan_direct::tests`
Expected: FAIL with `not yet implemented`.

- [ ] **Step 3: Implement the functions in `lan_direct.rs`**

Replace the `todo!()` bodies:

```rust
pub(crate) fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

pub(crate) fn format_lan_ws_urls(ips: &[Ipv4Addr], port: u16) -> Vec<String> {
    if port == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &ip in ips {
        if !is_lan_ipv4(ip) {
            continue;
        }
        let url = format!("ws://{ip}:{port}/ws");
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

pub(crate) fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    // UDP connect 仅触发内核路由表查询，不发送任何数据包。
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if is_lan_ipv4(v4) => Some(v4),
        _ => None,
    }
}

pub(crate) fn discover_lan_ws_urls(port: u16) -> Vec<String> {
    match detect_primary_lan_ipv4() {
        Some(ip) => format_lan_ws_urls(&[ip], port),
        None => Vec::new(),
    }
}

pub(crate) async fn bind_lan_ws_listener(
    preferred_port: u16,
) -> std::io::Result<tokio::net::TcpListener> {
    if preferred_port != 0 {
        if let Ok(listener) = tokio::net::TcpListener::bind(("0.0.0.0", preferred_port)).await {
            return Ok(listener);
        }
    }
    tokio::net::TcpListener::bind("0.0.0.0:0").await
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lan_direct::tests`
Expected: PASS (3 passed).

- [ ] **Step 5: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add lan_direct port binding and private IPv4 discovery"
```

---

### Task 2: Wire LAN listener & `initialize` `lanUrls` advertisement in `app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`

**Interfaces:**
- Consumes: `crate::lan_direct::{DEFAULT_LAN_WS_PORT, bind_lan_ws_listener, discover_lan_ws_urls}`
- Produces:
  - `serve(...)` accepts `lan_ws_port: Option<u16>` as its last parameter (all call sites in `scoped.rs` and `ws.rs` updated).
  - Non-local clients calling `initialize` receive `"lanUrls": ["ws://<ip>:<port>/ws"]` when `lan_ws_port` is `Some(port)` and a private IPv4 is present; local stdio clients never receive `lanUrls`.
  - Relay bridge in `scoped.rs` dials `ws://127.0.0.1:<port>/ws` even when listener binds `0.0.0.0:<port>`.

- [ ] **Step 1: Add a test in `server/tests/transport.rs` verifying `initialize` behavior with LAN port**

Add a test in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs` that checks:
1. A local stdio `initialize` response does NOT include `"lanUrls"`.
2. A helper function `attach_lan_urls(&mut response, is_local, lan_ws_port, &discover_fn)` (placed in `server/transport/mod.rs`) writes `"lanUrls"` for non-local clients when `lan_ws_port` is `Some(port)` and `discover_fn(port)` returns non-empty URLs, omits it for local clients, and omits it when empty or `lan_ws_port` is `None`.

```rust
#[test]
fn attach_lan_urls_only_for_non_local_clients_with_non_empty_urls() {
    let mut local_resp = json!({ "protocolVersion": 1 });
    crate::server::transport::attach_lan_urls(&mut local_resp, true, Some(19735), |_| {
        vec!["ws://192.168.1.5:19735/ws".to_string()]
    });
    assert!(local_resp.get("lanUrls").is_none());

    let mut ws_resp = json!({ "protocolVersion": 1 });
    crate::server::transport::attach_lan_urls(&mut ws_resp, false, Some(19735), |p| {
        vec![format!("ws://192.168.1.5:{p}/ws")]
    });
    assert_eq!(ws_resp["lanUrls"], json!(["ws://192.168.1.5:19735/ws"]));

    let mut empty_resp = json!({ "protocolVersion": 1 });
    crate::server::transport::attach_lan_urls(&mut empty_resp, false, Some(19735), |_| vec![]);
    assert!(empty_resp.get("lanUrls").is_none());

    let mut none_port_resp = json!({ "protocolVersion": 1 });
    crate::server::transport::attach_lan_urls(&mut none_port_resp, false, None, |_| {
        vec!["ws://192.168.1.5:19735/ws".to_string()]
    });
    assert!(none_port_resp.get("lanUrls").is_none());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib attach_lan_urls_only_for_non_local_clients_with_non_empty_urls`
Expected: FAIL to compile (`attach_lan_urls` not found).

- [ ] **Step 3: Implement `attach_lan_urls`, update `serve()`, `scoped.rs`, and `ws.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`:
   - Add parameter `lan_ws_port: Option<u16>` to `pub(crate) async fn serve<F>(...)`.
   - Add helper:
     ```rust
     pub(crate) fn attach_lan_urls(
         response: &mut serde_json::Value,
         is_local: bool,
         lan_ws_port: Option<u16>,
         discover: impl FnOnce(u16) -> Vec<String>,
     ) {
         if is_local {
             return;
         }
         if let Some(port) = lan_ws_port {
             let urls = discover(port);
             if !urls.is_empty() {
                 response["lanUrls"] = json!(urls);
             }
         }
     }
     ```
   - In `"initialize"` right before `write_response(...)`:
     ```rust
     attach_lan_urls(
         &mut response,
         client == crate::broadcast::ClientId::local(),
         lan_ws_port,
         crate::lan_direct::discover_lan_ws_urls,
     );
     ```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`:
   - In `serve_stdio_with_relay_and_binding`: replace `let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;` with:
     ```rust
     let listener = crate::lan_direct::bind_lan_ws_listener(
         crate::lan_direct::DEFAULT_LAN_WS_PORT,
     )
     .await?;
     ```
   - In `serve_scoped_core`:
     - Track `let mut lan_ws_port: Option<u16> = None;` before `if let Some(listener) = listener`.
     - Inside `if let Some(listener) = listener`:
       - `let addr = listener.local_addr()?;`
       - If `!addr.ip().is_loopback()`, set `lan_ws_port = Some(addr.port());`.
       - Fix relay bridge URL from `format!("ws://{addr}/ws")` to `format!("ws://127.0.0.1:{}/ws", addr.port())` (so `0.0.0.0:<port>` always dials loopback `127.0.0.1:<port>`).
     - Pass `lan_ws_port` as the new last argument to `serve(...)`.

3. In `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`:
   - Before `listener` is moved into `attach_ws_frontend` (around line 170), capture `let lan_ws_port = listener.local_addr().ok().filter(|a| !a.ip().is_loopback()).map(|a| a.port());` and pass `lan_ws_port` to `serve(...)`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib transport`
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/ws.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs
git commit -m "feat(app-server): bind LAN WS listener and advertise lanUrls in initialize"
```

---

### Task 3: iOS `Info.plist` Local Network permission & ATS exception

**Files:**
- Modify: `desktop/src-tauri/gen/apple/desktop_iOS/Info.plist`

**Interfaces:**
- Produces: iOS bundle declares `NSLocalNetworkUsageDescription` and `NSAppTransportSecurity.NSAllowsLocalNetworking = true`.

- [ ] **Step 1: Add `NSLocalNetworkUsageDescription` and `NSAppTransportSecurity` to `Info.plist`**

Before `</dict>` in `desktop/src-tauri/gen/apple/desktop_iOS/Info.plist`, add:

```xml
	<key>NSLocalNetworkUsageDescription</key>
	<string>用于在同一局域网下直连电脑以加速同步</string>
	<key>NSAppTransportSecurity</key>
	<dict>
		<key>NSAllowsLocalNetworking</key>
		<true/>
	</dict>
```

- [ ] **Step 2: Validate plist syntax**

Run: `plutil -lint desktop/src-tauri/gen/apple/desktop_iOS/Info.plist`
Expected: `desktop/src-tauri/gen/apple/desktop_iOS/Info.plist: OK`.

- [ ] **Step 3: Commit**

```bash
git add desktop/src-tauri/gen/apple/desktop_iOS/Info.plist
git commit -m "chore(ios): declare local network usage description and ATS local networking"
```

---

### Task 4: Persist `lanUrls` in `desktop/src/lib/remoteConfig.ts`

**Files:**
- Modify: `desktop/src/lib/remoteConfig.ts`
- Test: `desktop/src/lib/remoteConfig.test.ts`

**Interfaces:**
- Produces:
  - `RemoteConfig.lanUrls?: string[]`
  - `export function parseLanUrls(raw: unknown): string[]`
  - `export function updateRemoteLanUrls(storage: StorageLike, lanUrls: string[]): void`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/remoteConfig.test.ts`**

Add tests covering `lanUrls` parsing and `updateRemoteLanUrls`:

```ts
describe("remoteConfig lanUrls", () => {
  it("parses valid ws/wss lanUrls, filters invalid entries, and deduplicates", () => {
    const cfg = parseRemoteConfig(
      JSON.stringify({
        url: "wss://relay.example.com/ws?session=abc",
        token: "yia_tok",
        lanUrls: [
          "ws://192.168.1.5:19735/ws",
          "http://bad.example.com",
          "",
          42,
          "ws://192.168.1.5:19735/ws",
          "wss://10.0.0.2:19735/ws",
        ],
      }),
    );
    expect(cfg?.lanUrls).toEqual([
      "ws://192.168.1.5:19735/ws",
      "wss://10.0.0.2:19735/ws",
    ]);
  });

  it("omits lanUrls key when absent or empty to preserve legacy shape", () => {
    const cfg = parseRemoteConfig(
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "yia_tok" }),
    );
    expect(cfg).not.toBeNull();
    expect("lanUrls" in cfg!).toBe(false);
  });

  it("updateRemoteLanUrls updates lanUrls while preserving url, token, projects, scope and skips no-op writes", () => {
    let writes = 0;
    const map = new Map<string, string>();
    const storage: StorageLike = {
      getItem: (k) => map.get(k) ?? null,
      setItem: (k, v) => {
        writes += 1;
        map.set(k, v);
      },
      removeItem: (k) => void map.delete(k),
    };
    // 无远端配置时 no-op。
    updateRemoteLanUrls(storage, ["ws://192.168.1.5:19735/ws"]);
    expect(writes).toBe(0);

    saveRemoteConfig(storage, {
      url: "wss://relay.example.com/ws?session=abc",
      token: "yia_tok",
      projects: [{ profileId: "p1", session: "s1" }],
      scope: "observe",
    });
    writes = 0;

    updateRemoteLanUrls(storage, ["ws://192.168.1.5:19735/ws"]);
    expect(writes).toBe(1);
    const loaded = storedRemoteConfig(storage);
    expect(loaded).toEqual({
      url: "wss://relay.example.com/ws?session=abc",
      token: "yia_tok",
      projects: [{ profileId: "p1", session: "s1" }],
      scope: "observe",
      lanUrls: ["ws://192.168.1.5:19735/ws"],
    });

    // 相同内容不重复写盘。
    updateRemoteLanUrls(storage, ["ws://192.168.1.5:19735/ws"]);
    expect(writes).toBe(1);

    // 清空时移除 lanUrls 键。
    updateRemoteLanUrls(storage, []);
    expect(writes).toBe(2);
    expect(storedRemoteConfig(storage)?.lanUrls).toBeUndefined();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/remoteConfig.test.ts`
Expected: FAIL (`updateRemoteLanUrls` not exported).

- [ ] **Step 3: Implement `lanUrls` support in `desktop/src/lib/remoteConfig.ts`**

In `desktop/src/lib/remoteConfig.ts`:

1. Add `lanUrls?: string[];` to `RemoteConfig`.
2. Export `parseLanUrls`:
   ```ts
   export function parseLanUrls(raw: unknown): string[] {
     if (!Array.isArray(raw)) return [];
     const out: string[] = [];
     for (const entry of raw) {
       if (typeof entry !== "string") continue;
       const trimmed = entry.trim();
       if (!trimmed.startsWith("ws://") && !trimmed.startsWith("wss://")) continue;
       if (!out.includes(trimmed)) out.push(trimmed);
     }
     return out;
   }
   ```
3. In `parseRemoteConfig`, extract `lanUrls` via `parseLanUrls((parsed as { lanUrls?: unknown }).lanUrls)` and include `...(parsedLanUrls.length > 0 ? { lanUrls: parsedLanUrls } : {})` in the returned object.
4. Export `updateRemoteLanUrls`:
   ```ts
   export function updateRemoteLanUrls(
     storage: StorageLike,
     lanUrls: string[],
   ): void {
     const current = storedRemoteConfig(storage);
     if (!current) return;
     const next = parseLanUrls(lanUrls);
     const prev = current.lanUrls ?? [];
     if (
       next.length === prev.length &&
       next.every((u, i) => u === prev[i])
     ) {
       return;
     }
     const updated: RemoteConfig = {
       url: current.url,
       token: current.token,
       ...(current.projects && current.projects.length > 0
         ? { projects: current.projects }
         : {}),
       ...(current.scope !== undefined ? { scope: current.scope } : {}),
       ...(next.length > 0 ? { lanUrls: next } : {}),
     };
     try {
       saveRemoteConfig(storage, updated);
     } catch {
       // Quota / private mode: losing cached LAN hints is non-fatal.
     }
   }
   ```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/remoteConfig.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/remoteConfig.ts desktop/src/lib/remoteConfig.test.ts
git commit -m "feat(desktop): persist and update lanUrls in remoteConfig"
```

---

### Task 5: Happy Eyeballs `racedWsTransport` & `transportFactory` wiring

**Files:**
- Modify: `desktop/src/wsTransport.ts`
- Modify: `desktop/src/transportFactory.ts`
- Test: `desktop/src/wsTransport.test.ts`
- Test: `desktop/src/transportFactory.test.ts`

**Interfaces:**
- Consumes: `withToken`, `decodeBinaryFrame` in `desktop/src/wsTransport.ts`; `RemoteConfig.lanUrls` from `desktop/src/lib/remoteConfig.ts`
- Produces:
  - `export const LAN_HEAD_START_MS = 250;`
  - `export interface RacedWsTransportOptions { factory?: WebSocketFactory; headStartMs?: number; }`
  - `export function racedWsTransport(lanUrls: string[], relayUrl: string, token: string, opts?: RacedWsTransportOptions): Transport`
  - `transportFactory` invokes `racedWsTransport(config.lanUrls, config.url, config.token)` when `slot === LOCAL_SLOT && (config.lanUrls?.length ?? 0) > 0`.

- [ ] **Step 1: Write failing tests in `wsTransport.test.ts` and `transportFactory.test.ts`**

In `desktop/src/wsTransport.test.ts`, add `describe("racedWsTransport", ...)` using `vi.useFakeTimers()` / `vi.useRealTimers()`:

```ts
describe("racedWsTransport", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("picks LAN when it opens within headStartMs without dialing relay", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    expect(opened).toHaveLength(1);
    expect(opened[0].url).toContain("ws://192.168.1.5:19735/ws");
    const sendP = t.send({ id: 1, method: "initialize", params: {} });

    vi.advanceTimersByTime(50);
    opened[0].open();
    await sendP;

    vi.advanceTimersByTime(LAN_HEAD_START_MS + 100);
    expect(opened).toHaveLength(1); // 从未拨中继
    expect(opened[0].sent).toHaveLength(1);
  });

  it("dials relay immediately without waiting headStartMs when LAN fails early", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const statuses: Array<{ state: string; code?: number | null }> = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t.onStatus((s) => statuses.push(s));

    // LAN 立即失败关闭：不得触发 exited，且应立刻拨中继。
    opened[0].close(1006);
    expect(statuses).toEqual([]);
    expect(opened).toHaveLength(2);
    expect(opened[1].url).toContain("wss://relay.test/ws");

    const sendP = t.send({ id: 1, method: "ping", params: {} });
    opened[1].open();
    await sendP;
    expect(opened[1].sent).toHaveLength(1);
  });

  it("dials relay after headStartMs when LAN hangs, and closes losing LAN socket when relay wins", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    expect(opened).toHaveLength(1);
    vi.advanceTimersByTime(LAN_HEAD_START_MS);
    expect(opened).toHaveLength(2);
    expect(opened[1].url).toContain("wss://relay.test/ws");

    // 中继先 open：中继胜出，LAN socket 被关闭且不触发 exited。
    const statuses: unknown[] = [];
    t.onStatus((s) => statuses.push(s));
    opened[1].open();
    expect(opened[0].readyState).toBe(3);
    expect(statuses).toEqual([]);
  });

  it("closes losing relay socket if LAN wins after headStartMs", () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    vi.advanceTimersByTime(LAN_HEAD_START_MS);
    expect(opened).toHaveLength(2);
    opened[0].open();
    expect(opened[1].readyState).toBe(3);
  });

  it("emits exited exactly once when both LAN and relay fail, and dispose silences all sockets", () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const statuses: Array<{ state: string; code?: number | null }> = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t.onStatus((s) => statuses.push(s));

    opened[0].close(1006);
    opened[1].close(1006);
    expect(statuses).toEqual([{ state: "exited", code: 1006 }]);

    // dispose 场景：提前 dispose 后推进定时器不再拨中继、不触发 exited。
    const opened2: FakeWebSocket[] = [];
    const statuses2: unknown[] = [];
    const t2 = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened2.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t2.onStatus((s) => statuses2.push(s));
    t2.dispose();
    vi.advanceTimersByTime(LAN_HEAD_START_MS + 100);
    expect(opened2).toHaveLength(1);
    expect(opened2[0].readyState).toBe(3);
    expect(statuses2).toEqual([]);
  });
});
```

In `desktop/src/transportFactory.test.ts`:
- Extend the `vi.mock("./wsTransport", ...)` to also mock `racedWsTransport`.
- Add tests asserting:
  1. Primary slot (`LOCAL_SLOT`) with `lanUrls: ["ws://192.168.1.5:19735/ws"]` calls `racedWsTransport(["ws://192.168.1.5:19735/ws"], "wss://relay.test/ws", "yia_tok")`.
  2. Remote project slot (`slot: "proj-a"`) still calls `wsTransport`, NOT `racedWsTransport`, even when `lanUrls` is present.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/wsTransport.test.ts src/transportFactory.test.ts`
Expected: FAIL (`racedWsTransport` not exported).

- [ ] **Step 3: Implement `racedWsTransport` in `wsTransport.ts` and wire in `transportFactory.ts`**

1. In `desktop/src/wsTransport.ts`:
   - Export `export const LAN_HEAD_START_MS = 250;` and `export interface RacedWsTransportOptions { factory?: WebSocketFactory; headStartMs?: number; }`.
   - Implement `racedWsTransport`:
     - Filter/deduplicate `lanUrls` excluding `relayUrl`; if empty, return `wsTransport(relayUrl, token, factory)`.
     - Maintain `activeSocket: WebSocket | null = null`, `candidates: WebSocket[] = []`, `openCandidates = 0`, `relayStarted = false`, `headStartTimer: ReturnType<typeof setTimeout> | null = null`, `closed = false`, `disposed = false`, `closeCode: number | null = null`.
     - Reuse the exact same `dispatchJsonText` + `inboundChain` (gzip binary frame decoding) as `wsTransport` so both transports have identical frame ordering and compression behavior.
     - `dialCandidate(url: string)` creates `socket = factory(withToken(url, token))`, sets `socket.binaryType = "arraybuffer"`, increments `openCandidates`, pushes to `candidates`:
       - `onopen`: if `disposed || activeSocket !== null`, quietly close `socket`; otherwise set `activeSocket = socket`, clear `headStartTimer`, detach & close all other candidates, and resolve `waiters`.
       - `onmessage`: only dispatch when `socket === activeSocket`.
       - `onclose(e)`:
         - If `disposed`, return.
         - If `socket === activeSocket`: set `closed = true`, `closeCode = e.code ?? null`, reject `waiters`, emit `{ state: "exited", code: closeCode }`.
         - Else if `activeSocket === null`: decrement `openCandidates`, record `closeCode = e.code ?? null`. If `!relayStarted && openCandidates === 0`, clear `headStartTimer` and immediately call `startRelay()`. Else if `relayStarted && openCandidates === 0`, set `closed = true`, reject `waiters`, emit `{ state: "exited", code: closeCode }`.
     - `startRelay()` sets `relayStarted = true` and calls `dialCandidate(relayUrl)`.
     - At `t = 0`: call `dialCandidate(u)` for each LAN URL, and schedule `headStartTimer = setTimeout(() => { headStartTimer = null; if (!disposed && !activeSocket && !relayStarted) startRelay(); }, headStartMs)`.
     - `dispose()` sets `disposed = true`, clears `headStartTimer`, clears handler sets, and closes `activeSocket` plus all `candidates` (detaching their handlers first).

2. In `desktop/src/transportFactory.ts`:
   - Import `racedWsTransport` from `./wsTransport`.
   - At the bottom of `transportFactory` (when `slot === LOCAL_SLOT`):
     ```ts
     if (config.lanUrls && config.lanUrls.length > 0) {
       return racedWsTransport(config.lanUrls, config.url, config.token);
     }
     return wsTransport(config.url, config.token);
     ```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/wsTransport.test.ts src/transportFactory.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/wsTransport.ts desktop/src/wsTransport.test.ts \
        desktop/src/transportFactory.ts desktop/src/transportFactory.test.ts
git commit -m "feat(desktop): add Happy Eyeballs racedWsTransport for LAN direct acceleration"
```

---

### Task 6: Refresh persisted `lanUrls` during remote `initialize` handshake

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Test: `desktop/src/hooks/useHandshakeRecovery.test.ts`

**Interfaces:**
- Consumes: `updateRemoteLanUrls` from `desktop/src/lib/remoteConfig.ts`
- Produces: Every successful remote `initialize` carrying `lanUrls: string[]` updates `REMOTE_STORAGE_KEY` in `localStorage` without interrupting the active handshake.

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useHandshakeRecovery.test.ts`**

Add a `describe("handshake lanUrls persistence", ...)` block:

```ts
describe("handshake lanUrls persistence", () => {
  afterEach(() => {
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(SELECTED_THREAD_KEY);
  });

  it("persists lanUrls returned by initialize on remote clients", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "yia_tok" }),
    );
    const h = harness({
      remote: true,
      methods: {
        initialize: async () => ({
          lanUrls: ["ws://192.168.1.5:19735/ws"],
        }),
      },
    });

    await h.handshake();

    const stored = JSON.parse(localStorage.getItem(REMOTE_STORAGE_KEY)!);
    expect(stored.lanUrls).toEqual(["ws://192.168.1.5:19735/ws"]);
    expect(stored.url).toBe("wss://relay.example.com/ws");
    expect(stored.token).toBe("yia_tok");
  });

  it("leaves existing config intact when an old server omits lanUrls", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({
        url: "wss://relay.example.com/ws",
        token: "yia_tok",
        lanUrls: ["ws://192.168.1.5:19735/ws"],
      }),
    );
    const h = harness({
      remote: true,
      methods: {
        initialize: async () => ({}),
      },
    });

    await h.handshake();

    const stored = JSON.parse(localStorage.getItem(REMOTE_STORAGE_KEY)!);
    expect(stored.lanUrls).toEqual(["ws://192.168.1.5:19735/ws"]);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: FAIL (`stored.lanUrls` is `undefined`).

- [ ] **Step 3: Persist `lanUrls` in `useHandshakeRecovery.ts`**

In `desktop/src/hooks/useHandshakeRecovery.ts`:
1. Import `updateRemoteLanUrls` alongside `storedRemoteConfig` from `../lib/remoteConfig`.
2. Right after `syncPlanRef.current = parseSyncPlan(initialized);` (around line 327):
   ```ts
   if (remote && Array.isArray(initialized.lanUrls)) {
     updateRemoteLanUrls(localStorage, initialized.lanUrls as string[]);
   }
   ```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts
git commit -m "feat(desktop): refresh persisted lanUrls from initialize handshake"
```

---

### Task 7: Final Verification Gate

**Files:**
- None (verification only)

- [ ] **Step 1: Run full frontend test suite & production build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest suites pass and production bundle builds cleanly.

- [ ] **Step 2: Run Rust formatting & full CI gate**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: All 23 CI gates pass (`fmt-check`, `lint`, `test`, `build`, `secret-check`, etc.).
