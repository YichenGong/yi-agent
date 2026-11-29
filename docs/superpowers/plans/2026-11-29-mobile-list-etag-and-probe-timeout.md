# Mobile `thread/listAll` ETag & Foreground Probe Timeout Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate redundant full `thread/listAll` payload transfers on mobile over high-latency relay links using `ifNoneMatch`/ETag 304 semantics, and widen `FOREGROUND_PROBE_TIMEOUT_MS` from `1500` ms to `3500` ms to stop false-positive half-open disconnects.

**Architecture:** The Rust app-server computes a deterministic `"v1:<16-hex>"` SHA-256 ETag over the serialized `{ groups, pinned }` JSON response of `thread/listAll` and returns `{ unchanged: true, etag }` when `params.ifNoneMatch` matches. The desktop/mobile frontend persists the ETag in `ThreadListCache` (omitting it whenever `capListCache` truncates), tracks it in `useSessionState.listEtagRef`, sends `{ ifNoneMatch }` only on remote clients with a non-empty local list, and handles `unchanged: true` in both `refreshThreads` and `useHandshakeRecovery`. Independently, `connectionLifecycle.ts` raises `FOREGROUND_PROBE_TIMEOUT_MS` to `3500`.

**Tech Stack:** Rust (`yi-agent-app-server`, existing `sha2 = "0.10"`, `serde_json`, `tokio`), TypeScript + React (`desktop/src`), Vitest (`npm test` in `desktop/`), Cargo / `just` (`yi-agent-rs/`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-11-29-mobile-list-etag-and-probe-timeout-design.md`
- Do not add any new Cargo or npm dependencies (`sha2 = "0.10"` is already a direct dependency of `yi-agent-app-server`).
- Backward compatibility in both directions: old clients sending `{}` still receive `{ groups, pinned, etag }`; new clients talking to old servers (no `etag`, no `unchanged`) degrade cleanly to full-list updates with `listEtagRef = null`.
- Desktop (non-remote, `!isRemoteClient()`) behavior must remain unchanged: never send `ifNoneMatch` on local desktop clients.
- `ThreadListCache` stays at `THREAD_LIST_CACHE_VERSION = 1`; truncated caches (`truncated === true`) MUST NOT persist `etag`.
- Never put real relay domains, IPs, or session tokens in code, comments, tests, or commit messages (`just secret-check` enforces this).
- Before final completion: run `cargo fmt --all` and `just ci` in `yi-agent-rs/`, and `npm test` + `npm run build` (or typecheck) in `desktop/`.

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` — parse optional `ifNoneMatch`, compute `"v1:<16-hex>"` SHA-256 ETag, return `{ unchanged: true, etag }` on match or `{ groups, pinned, etag }` otherwise, plus unit tests.
- Modify: `desktop/src/lib/protocol.ts` — export `ListAllResponse` discriminated union type for `thread/listAll` responses.
- Modify: `desktop/src/lib/sessionCache.ts` & `desktop/src/lib/sessionCache.test.ts` — add optional `etag?: string` to `ThreadListCache`, parse/persist it, strip `etag` when `capListCache` truncates.
- Modify: `desktop/src/hooks/useSessionState.ts` & `desktop/src/hooks/useSessionState.test.tsx` — add `listEtagRef`, reset on `pairingVersion` change, export `buildListAllParams` / `listEtagRef`, handle `unchanged: true` in `refreshThreads`.
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts` & `desktop/src/hooks/useHandshakeRecovery.test.ts` — send `ifNoneMatch` on remote handshake when local list + ETag exist, handle `unchanged: true` (including empty-list fallback re-fetch and `store.seed`), persist `etag` on full response.
- Modify: `desktop/src/hooks/connectionLifecycle.ts` & `desktop/src/hooks/connectionLifecycle.test.ts` — update `FOREGROUND_PROBE_TIMEOUT_MS` from `1500` to `3500` with rationale comment and assertion test.

---

### Task 1: Server-side `thread/listAll` ETag & `ifNoneMatch` 304 handling

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `build_list_all_response(&dirs, &workspaces, &statuses, seed_lead) -> serde_json::Value` (existing)
- Produces:
  - `fn compute_list_etag(payload: &serde_json::Value) -> String` returning `"v1:<16-lowercase-hex>"`
  - `fn apply_list_etag(payload: serde_json::Value, if_none_match: Option<&str>) -> serde_json::Value` returning either `{ "unchanged": true, "etag": "..." }` or `{ "groups": [...], "pinned": [...], "etag": "..." }`
  - `thread/listAll` RPC accepts optional `params.ifNoneMatch: string`.

- [ ] **Step 1: Write the failing Rust unit tests in `list_all.rs`**

Append a `#[cfg(test)] mod tests` block at the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload(title: &str, status: &str) -> serde_json::Value {
        json!({
            "groups": [{
                "workspace": "/tmp/ws-a",
                "exists": true,
                "threads": [{
                    "thread_id": "t1",
                    "title": title,
                    "status": status,
                }],
                "groups": [],
            }],
            "pinned": [],
        })
    }

    #[test]
    fn etag_format_is_v1_plus_16_lowercase_hex_and_deterministic() {
        let p1 = sample_payload("hello", "idle");
        let p2 = sample_payload("hello", "idle");
        let e1 = compute_list_etag(&p1);
        let e2 = compute_list_etag(&p2);
        assert_eq!(e1, e2);
        let hex = e1.strip_prefix("v1:").expect("etag must start with v1:");
        assert_eq!(hex.len(), 16);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn apply_list_etag_without_if_none_match_returns_full_payload_with_etag() {
        let payload = sample_payload("hello", "idle");
        let expected_etag = compute_list_etag(&payload);
        let res = apply_list_etag(payload, None);
        assert!(res.get("unchanged").is_none());
        assert_eq!(res["etag"].as_str(), Some(expected_etag.as_str()));
        assert!(res["groups"].is_array());
        assert!(res["pinned"].is_array());
    }

    #[test]
    fn apply_list_etag_matching_if_none_match_returns_unchanged_without_lists() {
        let payload = sample_payload("hello", "idle");
        let etag = compute_list_etag(&payload);
        let res = apply_list_etag(payload, Some(&etag));
        assert_eq!(res["unchanged"], json!(true));
        assert_eq!(res["etag"].as_str(), Some(etag.as_str()));
        assert!(res.get("groups").is_none());
        assert!(res.get("pinned").is_none());
    }

    #[test]
    fn apply_list_etag_changes_on_any_field_mutation_and_misses_old_etag() {
        let before = sample_payload("hello", "idle");
        let old_etag = compute_list_etag(&before);

        let after_title = sample_payload("renamed", "idle");
        let res_title = apply_list_etag(after_title, Some(&old_etag));
        assert!(res_title.get("unchanged").is_none());
        assert_ne!(res_title["etag"].as_str(), Some(old_etag.as_str()));
        assert!(res_title["groups"].is_array());

        let after_status = sample_payload("hello", "running");
        let res_status = apply_list_etag(after_status, Some(&old_etag));
        assert!(res_status.get("unchanged").is_none());
        assert_ne!(res_status["etag"].as_str(), Some(old_etag.as_str()));
    }

    #[test]
    fn apply_list_etag_treats_empty_or_malformed_if_none_match_as_miss() {
        let payload = sample_payload("hello", "idle");
        let res_empty = apply_list_etag(payload.clone(), Some(""));
        assert!(res_empty.get("unchanged").is_none());
        assert!(res_empty["groups"].is_array());

        let res_bad = apply_list_etag(payload, Some("not-an-etag"));
        assert!(res_bad.get("unchanged").is_none());
        assert!(res_bad["groups"].is_array());
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::thread::content::list_all::tests`
Expected: FAIL to compile (`compute_list_etag` and `apply_list_etag` not found).

- [ ] **Step 3: Implement `compute_list_etag`, `apply_list_etag`, and wire `ifNoneMatch` in `handle`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`:

1. Add `use sha2::{Digest, Sha256};` to imports.
2. In `handle`, before `tokio::spawn`, parse `if_none_match`:
   ```rust
   let if_none_match = req
       .params
       .get("ifNoneMatch")
       .and_then(|v| v.as_str())
       .filter(|s| !s.is_empty())
       .map(str::to_string);
   ```
3. Inside `tokio::task::spawn_blocking`, wrap the built payload:
   ```rust
   let reply = tokio::task::spawn_blocking(move || {
       let payload = build_list_all_response(&dirs, &workspaces, &statuses, seed_lead);
       apply_list_etag(payload, if_none_match.as_deref())
   })
   .await;
   ```
4. Add the two helper functions:
   ```rust
   /// 对 `build_list_all_response` 产出的 `{ groups, pinned }` 序列化 JSON 计算
   /// 确定性 ETag（`v1:<16-lowercase-hex>`）。
   ///
   /// `serde_json::Value::Object` 底层为 `BTreeMap`，字段顺序稳定；任意对外字段
   /// 变动（标题、标签、运行态、分组、置顶顺序等）都会改变摘要。
   fn compute_list_etag(payload: &serde_json::Value) -> String {
       let bytes = serde_json::to_vec(payload).unwrap_or_default();
       let digest = Sha256::digest(&bytes);
       let mut hex = String::with_capacity(3 + 16);
       hex.push_str("v1:");
       for b in &digest[..8] {
           use std::fmt::Write as _;
           let _ = write!(&mut hex, "{b:02x}");
       }
       hex
   }

   /// 按条件请求语义包装 `thread/listAll` 响应：
   /// - 命中 `if_none_match` → `{ "unchanged": true, "etag": ... }`
   /// - 未命中或未传 → 在原 `{ groups, pinned }` 顶层附加 `"etag"`。
   fn apply_list_etag(
       mut payload: serde_json::Value,
       if_none_match: Option<&str>,
   ) -> serde_json::Value {
       let etag = compute_list_etag(&payload);
       if let Some(expected) = if_none_match.filter(|s| !s.is_empty()) {
           if expected == etag {
               return json!({ "unchanged": true, "etag": etag });
           }
       }
       if let Some(obj) = payload.as_object_mut() {
           obj.insert("etag".to_string(), json!(etag));
       }
       payload
   }
   ```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::thread::content::list_all::tests`
Expected: PASS (5 passed). Also run existing `thread/listAll` integration tests in `yi-agent-app-server` to ensure zero regressions:
Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_index`
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs
git commit -m "feat(app-server): support ifNoneMatch ETag 304 on thread/listAll"
```

---

### Task 2: Protocol type & `ThreadListCache` ETag persistence with truncation guard

**Files:**
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/sessionCache.ts`
- Test: `desktop/src/lib/sessionCache.test.ts`

**Interfaces:**
- Consumes: `WorkspaceGroup`, `ThreadSummary` from `desktop/src/lib/protocol.ts`
- Produces:
  - `export type ListAllResponse = { unchanged: true; etag?: string } | { unchanged?: false; groups: WorkspaceGroup[]; pinned?: ThreadSummary[]; etag?: string };` in `desktop/src/lib/protocol.ts`
  - `ThreadListCache.etag?: string` in `desktop/src/lib/sessionCache.ts`
  - `writeListCache(storage, groups, pinned, selectedId, key = THREAD_LIST_CACHE_KEY, etag?: string | null): void`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/sessionCache.test.ts`**

Add tests at the end of `desktop/src/lib/sessionCache.test.ts`:

```ts
  it("persists and restores etag when the list is not truncated", () => {
    const s = memStorage();
    writeListCache(
      s,
      [{ workspace: "/w", exists: true, threads: [thread("t1")] }],
      [],
      "t1",
      THREAD_LIST_CACHE_KEY,
      "v1:0123456789abcdef",
    );
    const loaded = readListCache(s);
    expect(loaded?.etag).toBe("v1:0123456789abcdef");
  });

  it("omits etag when capListCache truncates the list", () => {
    const s = memStorage();
    const threads = Array.from({ length: LIST_CACHE_MAX_THREADS + 5 }, (_, i) => ({
      ...thread(`t${i}`),
      updated_at: i,
    }));
    writeListCache(
      s,
      [{ workspace: "/w", exists: true, threads }],
      [],
      null,
      THREAD_LIST_CACHE_KEY,
      "v1:0123456789abcdef",
    );
    const raw = JSON.parse(s.map.get(THREAD_LIST_CACHE_KEY)!);
    expect(raw.truncated).toBe(true);
    expect(raw.etag).toBeUndefined();
    const loaded = readListCache(s);
    expect(loaded?.etag).toBeUndefined();
  });

  it("ignores non-string or empty etag in legacy/corrupt v1 snapshots", () => {
    const s = memStorage();
    s.setItem(
      THREAD_LIST_CACHE_KEY,
      JSON.stringify({
        version: THREAD_LIST_CACHE_VERSION,
        savedAt: 1,
        selectedId: null,
        pinned: [],
        groups: [],
        etag: "",
      }),
    );
    expect(readListCache(s)?.etag).toBeUndefined();
  });
```

(Ensure `LIST_CACHE_MAX_THREADS` and `THREAD_LIST_CACHE_VERSION` are imported in `sessionCache.test.ts`.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/sessionCache.test.ts`
Expected: FAIL (`loaded?.etag` is `undefined` when expecting `"v1:0123456789abcdef"`).

- [ ] **Step 3: Implement `ListAllResponse` and `sessionCache.ts` ETag support**

1. In `desktop/src/lib/protocol.ts`, right after `WorkspaceGroup`, add:
   ```ts
   /** `thread/listAll` 的应答体：命中 `ifNoneMatch` 时只回 `unchanged: true`。 */
   export type ListAllResponse =
     | { unchanged: true; etag?: string }
     | {
         unchanged?: false;
         groups: WorkspaceGroup[];
         pinned?: ThreadSummary[];
         etag?: string;
       };
   ```

2. In `desktop/src/lib/sessionCache.ts`:
   - Add `etag?: string;` to `ThreadListCache`.
   - In `parseListCache`, include `...(typeof c.etag === "string" && c.etag.length > 0 ? { etag: c.etag } : {}),` in the returned object.
   - Update `writeListCache` signature and payload:
     ```ts
     export function writeListCache(
       storage: StorageLike | undefined,
       groups: WorkspaceGroup[],
       pinned: ThreadSummary[],
       selectedId: string | null,
       key: string = THREAD_LIST_CACHE_KEY,
       etag?: string | null,
     ): void {
       if (!storage) return;
       const { groups: cappedGroups, truncated } = capListCache(groups, pinned);
       // 截断后的缓存只是服务端全量的真子集，绝不能附带全量 etag 落盘——否则冷启
       // 拿着该 etag 命中 304 后，被截断的会话将一直无法恢复。
       const cleanEtag =
         !truncated && typeof etag === "string" && etag.length > 0 ? etag : undefined;
       const payload: ThreadListCache & { truncated?: boolean } = {
         version: THREAD_LIST_CACHE_VERSION,
         savedAt: Date.now(),
         selectedId,
         pinned,
         groups: cappedGroups,
         ...(cleanEtag ? { etag: cleanEtag } : {}),
         ...(truncated ? { truncated: true } : {}),
       };
       try {
         storage.setItem(key, JSON.stringify(payload));
       } catch {
         // Quota / private mode: losing the cache is not worth breaking the app.
       }
     }
     ```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/sessionCache.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/protocol.ts desktop/src/lib/sessionCache.ts desktop/src/lib/sessionCache.test.ts
git commit -m "feat(desktop): persist thread list ETag in sessionCache with truncation guard"
```

---

### Task 3: `useSessionState` ETag tracking & conditional `refreshThreads`

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts`
- Test: `desktop/src/hooks/useSessionState.test.tsx`

**Interfaces:**
- Consumes: `ListAllResponse` from `desktop/src/lib/protocol.ts`, `writeListCache` (with `etag` param) from `desktop/src/lib/sessionCache.ts`, `isRemoteClient` from `desktop/src/lib/platform.ts`
- Produces:
  - `export function buildListAllParams(remote: boolean, groups: WorkspaceGroup[], pinned: ThreadSummary[], etag: string | null): Record<string, unknown>` (shared helper for both `useSessionState` and `useHandshakeRecovery`)
  - `listEtagRef: React.MutableRefObject<string | null>` returned from `useSessionState`

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useSessionState.test.tsx`**

Add a new `describe("useSessionState listAll ETag", ...)` block in `desktop/src/hooks/useSessionState.test.tsx` (using `REMOTE_STORAGE_KEY` in `localStorage` to toggle `isRemoteClient()`, cleaning it up in `afterEach`):

```tsx
import { afterEach } from "vitest";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import { THREAD_LIST_CACHE_KEY, readListCache } from "../lib/sessionCache";

describe("useSessionState listAll ETag", () => {
  afterEach(() => {
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
  });

  const enableRemote = () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
  };

  it("sends ifNoneMatch on remote after receiving etag and skips re-seed on unchanged", async () => {
    enableRemote();
    const g1 = [{ workspace: "/a", exists: true, threads: [{ thread_id: "t1", cwd: "/a", model: "m", created_at: 1, updated_at: 1 }] }];
    const request = vi
      .fn()
      .mockResolvedValueOnce({ groups: g1, pinned: [], etag: "v1:aaaaaaaaaaaaaaaa" })
      .mockResolvedValueOnce({ unchanged: true, etag: "v1:aaaaaaaaaaaaaaaa" });
    const client = { request } as unknown as RpcClient;
    const store = new ThreadStore();
    const seedSpy = vi.spyOn(store, "seed");

    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store,
        force: vi.fn(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenNthCalledWith(1, "thread/listAll", {});
    expect(result.current.listEtagRef.current).toBe("v1:aaaaaaaaaaaaaaaa");
    expect(readListCache()?.etag).toBe("v1:aaaaaaaaaaaaaaaa");
    expect(seedSpy).toHaveBeenCalledTimes(1);

    let second: unknown;
    await act(async () => {
      second = await result.current.refreshThreads();
    });
    expect(request).toHaveBeenNthCalledWith(2, "thread/listAll", {
      ifNoneMatch: "v1:aaaaaaaaaaaaaaaa",
    });
    expect(second).toEqual(g1);
    // 命中 304 时跳过重复 seed。
    expect(seedSpy).toHaveBeenCalledTimes(1);
  });

  it("clears listEtagRef when pairingVersion increments", async () => {
    enableRemote();
    const request = vi.fn().mockResolvedValue({
      groups: [{ workspace: "/b", exists: true, threads: [] }],
      pinned: [],
      etag: "v1:bbbbbbbbbbbbbbbb",
    });
    const client = { request } as unknown as RpcClient;

    const { result, rerender } = renderHook(
      ({ pairingVersion }) =>
        useSessionState({
          rpc: () => client,
          store: new ThreadStore(),
          force: vi.fn(),
          setCurrentError: vi.fn(),
          railStore: new SubagentRailStore(),
          initialListCache: {
            version: 1,
            savedAt: 1,
            selectedId: null,
            groups: [{ workspace: "/a", exists: true, threads: [] }],
            pinned: [],
            etag: "v1:aaaaaaaaaaaaaaaa",
          },
          pairingVersion,
        }),
      { initialProps: { pairingVersion: 0 } },
    );

    expect(result.current.listEtagRef.current).toBe("v1:aaaaaaaaaaaaaaaa");
    rerender({ pairingVersion: 1 });
    expect(result.current.listEtagRef.current).toBeNull();

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledWith("thread/listAll", {});
  });

  it("never sends ifNoneMatch on non-remote desktop client", async () => {
    const request = vi.fn().mockResolvedValue({
      groups: [{ workspace: "/a", exists: true, threads: [] }],
      pinned: [],
      etag: "v1:aaaaaaaaaaaaaaaa",
    });
    const client = { request } as unknown as RpcClient;

    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store: new ThreadStore(),
        force: vi.fn(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: {
          version: 1,
          savedAt: 1,
          selectedId: null,
          groups: [{ workspace: "/a", exists: true, threads: [] }],
          pinned: [],
          etag: "v1:aaaaaaaaaaaaaaaa",
        },
        pairingVersion: 0,
      }),
    );

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledWith("thread/listAll", {});
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useSessionState.test.tsx`
Expected: FAIL (`listEtagRef` is undefined and `ifNoneMatch` is never sent).

- [ ] **Step 3: Implement `buildListAllParams`, `listEtagRef`, and 304 handling in `useSessionState.ts`**

In `desktop/src/hooks/useSessionState.ts`:

1. Import `ListAllResponse` from `../lib/protocol`.
2. Export `buildListAllParams`:
   ```ts
   /**
    * 构造 `thread/listAll` 请求参数：仅远端客户端在内存已有非空列表且持有有效
    * ETag 时才附带 `ifNoneMatch`，避免空列表命中 304 或影响桌面端本地路径。
    */
   export function buildListAllParams(
     remote: boolean,
     groups: WorkspaceGroup[],
     pinned: ThreadSummary[],
     etag: string | null,
   ): Record<string, unknown> {
     if (!remote || !etag) return {};
     if (groups.length === 0 && pinned.length === 0) return {};
     return { ifNoneMatch: etag };
   }
   ```
3. Inside `useSessionState`:
   - Add `const listEtagRef = useRef<string | null>(initialListCache?.etag ?? null);`
   - In the `pairingVersion` reset `useEffect`, add `listEtagRef.current = null;`
   - In `refreshThreads`:
     ```ts
     const params = buildListAllParams(
       isRemoteClient(),
       groupsRef.current,
       pinnedRef.current,
       listEtagRef.current,
     );
     const r = await c.request<ListAllResponse>("thread/listAll", params);
     // A late list belongs to the connection that requested it, not whichever
     // host is active now. Never render or persist another host's response.
     if (rpc() !== c) return null;
     if (r.unchanged === true) {
       if (typeof r.etag === "string" && r.etag.length > 0) {
         listEtagRef.current = r.etag;
       }
       return groupsRef.current;
     }
     const nextEtag = typeof r.etag === "string" && r.etag.length > 0 ? r.etag : null;
     listEtagRef.current = nextEtag;
     setGroups(r.groups);
     setPinned(r.pinned ?? []);
     store.seed(r.groups.flatMap((g) => g.threads));
     if (isRemoteClient()) {
       writeListCache(
         localStorage,
         r.groups,
         r.pinned ?? [],
         store.currentId,
         undefined,
         nextEtag,
       );
     } else if (cacheLocal?.()) {
       writeListCache(
         localStorage,
         r.groups,
         r.pinned ?? [],
         store.currentId,
         DESKTOP_THREAD_LIST_CACHE_KEY,
       );
     }
     return r.groups;
     ```
   - Include `listEtagRef` in the returned object from `useSessionState`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/useSessionState.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useSessionState.ts desktop/src/hooks/useSessionState.test.tsx
git commit -m "feat(desktop): track listEtagRef and handle 304 in refreshThreads"
```

---

### Task 4: `useHandshakeRecovery` conditional `thread/listAll` & 304 recovery path

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Test: `desktop/src/hooks/useHandshakeRecovery.test.ts`

**Interfaces:**
- Consumes:
  - `buildListAllParams` from `desktop/src/hooks/useSessionState.ts`
  - `sess.groupsRef`, `sess.pinnedRef`, `sess.listEtagRef` on `SessionState`
  - `ListAllResponse` from `desktop/src/lib/protocol.ts`
  - `writeListCache` (with `etag` param) from `desktop/src/lib/sessionCache.ts`
- Produces: Handshake recovery supports `{ unchanged: true, etag }` responses without resetting or re-rendering lists, while still running `store.seed`, `setListSynced(true)`, `resetAttempt()`, `connectRemoteTargets`, `selectThread`, and `ensureLeadBackfill`.

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useHandshakeRecovery.test.ts`**

First, update `harness(...)` in `desktop/src/hooks/useHandshakeRecovery.test.ts` so `options` accepts optional `initialGroups?: WorkspaceGroup[]`, `initialPinned?: ThreadSummary[]`, `initialEtag?: string | null`, and passes `groupsRef`, `pinnedRef`, `listEtagRef` on `sess` (defaulting to `{ current: [] }`, `{ current: [] }`, `{ current: null }`), plus tracks `seedCalls` on `store.seed`.

Then add a `describe("handshake thread/listAll ETag 304", ...)` block:

```ts
describe("handshake thread/listAll ETag 304", () => {
  afterEach(() => {
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(SELECTED_THREAD_KEY);
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
  });

  it("sends ifNoneMatch on remote handshake and completes recovery on unchanged: true", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    const cachedGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          { thread_id: "t1", cwd: "/w", model: "m", created_at: 1, updated_at: 1 },
        ],
      },
    ];
    let seenParams: unknown;
    const selected: string[] = [];
    const h = harness({
      remote: true,
      initialGroups: cachedGroups,
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async (params) => {
          seenParams = params;
          return { unchanged: true, etag: "v1:1111222233334444" };
        },
      },
      selectThread: async (id) => {
        selected.push(id);
        return "cache_none";
      },
    });

    await h.handshake();

    expect(seenParams).toEqual({ ifNoneMatch: "v1:1111222233334444" });
    expect(h.groupSets).toEqual([]);
    expect(h.seedCalls).toBe(1);
    expect(h.events).toContain("listSynced:true");
    expect(h.events).toContain("resetAttempt");
    expect(selected).toEqual(["t1"]);
  });

  it("falls back cleanly when an old server returns groups without etag", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    const serverGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          { thread_id: "t2", cwd: "/w", model: "m", created_at: 1, updated_at: 2 },
        ],
      },
    ];
    const h = harness({
      remote: true,
      initialGroups: serverGroups,
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async () => ({ groups: serverGroups, pinned: [] }),
      },
    });

    await h.handshake();

    expect(h.groupSets).toHaveLength(1);
    expect(h.listEtagRef.current).toBeNull();
    expect(h.events).toContain("listSynced:true");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: FAIL (`seenParams` is `{}` and `list.groups` throws `TypeError` on `unchanged: true`).

- [ ] **Step 3: Implement 304 handling in `desktop/src/hooks/useHandshakeRecovery.ts`**

In `desktop/src/hooks/useHandshakeRecovery.ts`:

1. Import `ListAllResponse` from `../lib/protocol` and `buildListAllParams` from `./useSessionState`.
2. In `listP` (around line 597):
   ```ts
   const listP = (async () => {
     const reqParams = buildListAllParams(
       isRemoteClient(),
       sess.groupsRef.current,
       sess.pinnedRef.current,
       sess.listEtagRef.current,
     );
     let rawList: ListAllResponse;
     try {
       rawList = await timed("thread/listAll", () =>
         client.request<ListAllResponse>("thread/listAll", reqParams),
       );
     } catch (e) {
       if (!isStale()) setListSynced(false);
       throw e;
     }
     if (isStale()) return;

     // 极端竞态兜底：命中 unchanged 但本地内存列表恰好已空，清 etag 并补一次全量请求。
     let resolvedGroups: WorkspaceGroup[];
     let resolvedPinned: ThreadSummary[];
     if (rawList.unchanged === true) {
       const memGroups = sess.groupsRef.current;
       const memPinned = sess.pinnedRef.current;
       if (memGroups.length === 0 && memPinned.length === 0) {
         sess.listEtagRef.current = null;
         const full = await timed("thread/listAll", () =>
           client.request<ListAllResponse>("thread/listAll", {}),
         );
         if (isStale()) return;
         if (full.unchanged === true) {
           resolvedGroups = [];
           resolvedPinned = [];
         } else {
           const nextEtag =
             typeof full.etag === "string" && full.etag.length > 0 ? full.etag : null;
           sess.listEtagRef.current = nextEtag;
           resolvedGroups = full.groups;
           resolvedPinned = full.pinned ?? [];
           sess.setGroups(resolvedGroups);
           sess.setPinned(resolvedPinned);
           if (isRemoteClient()) {
             writeListCache(
               localStorage,
               resolvedGroups,
               resolvedPinned,
               store.currentId,
               undefined,
               nextEtag,
             );
           }
         }
       } else {
         if (typeof rawList.etag === "string" && rawList.etag.length > 0) {
           sess.listEtagRef.current = rawList.etag;
         }
         resolvedGroups = memGroups;
         resolvedPinned = memPinned;
       }
     } else {
       const nextEtag =
         typeof rawList.etag === "string" && rawList.etag.length > 0 ? rawList.etag : null;
       sess.listEtagRef.current = nextEtag;
       resolvedGroups = rawList.groups;
       resolvedPinned = rawList.pinned ?? [];
       sess.setGroups(resolvedGroups);
       sess.setPinned(resolvedPinned);
       if (isRemoteClient()) {
         writeListCache(
           localStorage,
           resolvedGroups,
           resolvedPinned,
           store.currentId,
           undefined,
           nextEtag,
         );
       }
     }

     perf.markList();
     // 冷启 304 路径也做一次轻量纯内存 seed，确保 ThreadStore 元信息与全量路径等价。
     store.seed(resolvedGroups.flatMap((g) => g.threads));
     setListSynced(true);
     resetAttempt();
     if (isRemoteClient()) {
       void connectRemoteTargets(client);
     }
     listSnapshot = { groups: resolvedGroups, pinned: resolvedPinned };
     selectPromise = (async (): Promise<SelectPath> => {
       const keptId = sess.currentIdRef.current ?? readSelectedThread();
       const kept =
         keptId !== null &&
         resolvedGroups.some((g) =>
           g.threads.some((t) => t.thread_id === keptId),
         );
       const prefetchFor = (pickId: string): PrefetchedTail | undefined =>
         prefetchedTail && prefetchedTail.threadId === pickId
           ? prefetchedTail
           : undefined;
       let path: SelectPath;
       if (kept) {
         path =
           (await selectThread(keptId!, { prefetched: prefetchFor(keptId!) })) ??
           "unknown";
       } else {
         const first =
           resolvedPinned[0] ?? resolvedGroups.flatMap((g) => g.threads)[0];
         if (first) {
           path =
             (await selectThread(first.thread_id, {
               prefetched: prefetchFor(first.thread_id),
             })) ?? "unknown";
         } else {
           path = "empty";
         }
       }
       if (!isStale()) perf.markSelect(path);
       return path;
     })();
     selectPromise.catch(() => {});
   })();
   ```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts
git commit -m "feat(desktop): support thread/listAll ETag 304 in handshake recovery"
```

---

### Task 5: Widen `FOREGROUND_PROBE_TIMEOUT_MS` to 3500ms

**Files:**
- Modify: `desktop/src/hooks/connectionLifecycle.ts:127-128`
- Test: `desktop/src/hooks/connectionLifecycle.test.ts`

**Interfaces:**
- Produces: `export const FOREGROUND_PROBE_TIMEOUT_MS = 3500;`

- [ ] **Step 1: Write failing test in `desktop/src/hooks/connectionLifecycle.test.ts`**

Add an explicit constant test in `desktop/src/hooks/connectionLifecycle.test.ts`:

```ts
  it("uses a 3500ms foreground probe timeout to tolerate high-RTT relay jitter", () => {
    expect(FOREGROUND_PROBE_TIMEOUT_MS).toBe(3500);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/connectionLifecycle.test.ts`
Expected: FAIL (`expected 1500 to be 3500`).

- [ ] **Step 3: Update `FOREGROUND_PROBE_TIMEOUT_MS` in `desktop/src/hooks/connectionLifecycle.ts`**

Replace lines 127–128:

```ts
/**
 * 前台探活的超时（毫秒）：超过它没有回包就判半开连接（stage 3 spec §3.1）。
 *
 * 实测经公网中继单次 `initialize` 往返约 600ms，叠加网络抖动或单次 TCP 重传常达
 * 1.5–2.5s；原先 1500ms 容易误判健康连接为假死并触发全量重连，3500ms 可覆盖正常
 * 抖动同时仍能对真实半开连接快速收敛。
 */
export const FOREGROUND_PROBE_TIMEOUT_MS = 3500;
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/connectionLifecycle.test.ts src/App.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/connectionLifecycle.ts desktop/src/hooks/connectionLifecycle.test.ts
git commit -m "fix(desktop): raise foreground probe timeout to 3500ms for high-RTT relays"
```

---

### Task 6: Final Verification Gate

**Files:**
- None (verification only)

- [ ] **Step 1: Run full frontend test suite & production build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest suites pass and Vite build succeeds with zero TypeScript errors.

- [ ] **Step 2: Run Rust formatting & full CI gate**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: All 23 CI gates pass (`fmt-check`, `lint`, `test`, `build`, `secret-check`, etc.).
