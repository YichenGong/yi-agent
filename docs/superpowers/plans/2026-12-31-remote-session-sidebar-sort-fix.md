# 远端服务器会话发言后左侧栏未置顶排序修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复远端 SSH 服务器上的会话在用户发言（含新建首条消息、普通发送、中途插话、切槽位及后台通知）后左侧会话栏未排序到所属工作区最前的问题。

**Architecture:** 分四处精准修复整条「落盘 → 缓存 → 通知 → 前端多槽位刷新」链路：(1) 服务端 `ThreadMetaCache` 在 Unix 平台加入 `(dev, ino)` 文件指纹防止同 `mtime`/同 `len` 误命中旧缓存，且 `turn/interject` 在 `mark_input` 后广播 `thread/listChanged`；(2) 前端 `useSessionState.refreshThreads` 从「丢弃并发请求」升级为「single-flight + trailing rerun」并暴露按槽位只读 ref；(3) `notificationRouter` 在 `ownsThreadView` 拦截前按来源 `slot` 触发起轮/新建/收尾的列表刷新；(4) `useComposerActions` 与 `useThreadMutations` 在发包前捕获 `targetSlot` 并显式传给 `refreshThreads(targetSlot)`。

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde_json`), TypeScript / React (`desktop`, Vitest, `tsc`).

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交；所有实现必须在独立 worktree 中完成并通过验证。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By: Claude ...`。
- 不改左侧栏本机与远端工作区的分区位置，不改 `ThreadMeta::sort_key()` 口径，不改 ETag 协议格式（`v1:<16hex>`），不把 `focusSlot` 改为阻塞刷新。
- 所有 Rust 改动提交前在 `yi-agent-rs/` 运行 `cargo fmt --all` 和 `just ci-fast`；合入 `main` 前运行 `just ci`。
- 所有前端改动在 `desktop/` 运行 `npm test -- <test-files>` 与 `npx tsc --noEmit`。
- 每完成一组需求，按 `CLAUDE.md` 规范检查是否需要更新 `docs/project-management/`（本修复属既有模块 bugfix，按需记录即可）。

---

### Task 1: 服务端 `meta_cache` 增加 Unix `(dev, ino)` 指纹与 `turn/interject` 广播 `thread/listChanged`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs:33-177`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs:230-251`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` (inline `#[cfg(test)] mod tests`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/` (existing turn/interject test module)

**Interfaces:**
- Consumes: `std::os::unix::fs::MetadataExt` (`dev()`, `ino()`), `crate::protocol::Notification::ListChanged`, `state.hub.broadcast(...)`
- Produces:
  - `ThreadMetaCache::list_dir(&self, threads_dir: &Path) -> io::Result<Vec<ThreadMeta>>`（签名不变，Unix 下指纹含 `(modified, len, dev, ino)`）
  - `turn/interject` RPC 在 `mark_input` 返回 `Ok(Some(_))` 后广播 `Notification::ListChanged {}`

- [ ] **Step 1: 为 `meta_cache.rs` 编写失败单测（同 `mtime` + 同 `len` + 新 inode 必须失效缓存）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` 的 `#[cfg(test)] mod tests` 末尾追加以下测试：

```rust
    #[cfg(unix)]
    #[test]
    fn atomic_replace_with_same_mtime_and_len_invalidates_cache_via_inode() {
        use std::fs::FileTimes;

        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::thread_store::ThreadStore::new(dir.path());
        let mut m1 = sample_meta("t1", 1_700_000_000_001);
        m1.last_input_at = 1_700_000_000_001;
        store.create(&m1).unwrap();

        let mut m2 = sample_meta("t2", 1_700_000_000_500);
        m2.last_input_at = 1_700_000_000_500;
        store.create(&m2).unwrap();

        let cache = ThreadMetaCache::new();
        let first = cache.list_dir(store.root()).unwrap();
        assert_eq!(first[0].thread_id, "t2");
        assert_eq!(cache.disk_reads(), 2);

        // 记录 t1 旧文件的 mtime 与字节长度。
        let t1_path = store.root().join("t1.meta.json");
        let old_stat = std::fs::metadata(&t1_path).unwrap();
        let old_mtime = old_stat.modified().unwrap();
        let old_len = old_stat.len();

        // 构造同长度的新 13 位毫秒戳，经原子替换写入新 inode，再强制把 mtime
        // 设回与旧文件完全一致，模拟 Linux 粗粒度时钟同槽写入。
        let mut updated = m1.clone();
        updated.last_input_at = 1_700_000_000_999;
        let bytes = serde_json::to_vec_pretty(&updated).unwrap();
        assert_eq!(bytes.len() as u64, old_len, "payload length must stay identical");
        let tmp_path = store.root().join("t1.meta.json.tmp.test");
        std::fs::write(&tmp_path, &bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tmp_path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_mtime))
            .unwrap();
        std::fs::rename(&tmp_path, &t1_path).unwrap();

        let second = cache.list_dir(store.root()).unwrap();
        assert_eq!(
            second[0].thread_id, "t1",
            "new inode must invalidate cache even when mtime and len match"
        );
        assert_eq!(second[0].last_input_at, 1_700_000_000_999);
        assert_eq!(cache.disk_reads(), 3, "only t1 should be re-read from disk");
    }
```

（若测试模块中 `sample_meta` 名称不同，复用该模块已有的 meta 构造 helper。）

- [ ] **Step 2: 运行测试验证其失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(atomic_replace_with_same_mtime_and_len_invalidates_cache_via_inode)'`
Expected: FAIL — `second[0].thread_id` 仍为 `"t2"` 且 `disk_reads()` 为 `2`。

- [ ] **Step 3: 在 `meta_cache.rs` 实现 `FileFingerprint`（Unix 含 `dev` 与 `ino`）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` 中：

1. 定义 `FileFingerprint` 与从 `std::fs::Metadata` 构造的 helper：

```rust
/// 文件指纹：命中缓存的唯一凭据。
///
/// 在 Unix 上同时比对 `(mtime, len, dev, ino)`：`write_atomic` 每次 `tempfile +
/// rename` 必然产生新 inode，即使在粗粒度时钟（如 Linux 4ms/秒级 mtime）下更新
/// 等长字段（例如 13 位 `last_input_at`），也能零额外 syscall 立即失效缓存。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileFingerprint {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let len = meta.len();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Some(Self {
                modified,
                len,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self { modified, len })
        }
    }
}
```

2. 更新 `CachedEntry`：

```rust
#[derive(Clone)]
struct CachedEntry {
    fingerprint: FileFingerprint,
    meta: Arc<ThreadMeta>,
}

impl CachedEntry {
    /// 指纹相同 ⇒ 磁盘上还是这份内容，缓存条目可直接复用。
    fn same_fingerprint(&self, other: &CachedEntry) -> bool {
        self.fingerprint == other.fingerprint
    }
}
```

3. 在 `list_dir` 循环中替换原 `stats` 提取与匹配逻辑：

```rust
            let fingerprint = entry
                .metadata()
                .ok()
                .and_then(|m| FileFingerprint::from_metadata(&m));
            if let Some(fp) = fingerprint
                && let Some(cached) = snapshot.get(&name)
                && cached.fingerprint == fp
            {
                out.push((*cached.meta).clone());
                continue;
            }
```

以及写入 `updates` 分支：

```rust
                    match fingerprint {
                        Some(fp) => {
                            updates.insert(
                                name,
                                Some(CachedEntry {
                                    fingerprint: fp,
                                    meta: Arc::new(meta.clone()),
                                }),
                            );
                        }
                        None => {
                            updates.insert(name, None);
                        }
                    }
```

- [ ] **Step 4: 在 `rpc/turn.rs` 的 `turn/interject` 成功 `mark_input` 后广播 `Notification::ListChanged {}`**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs:236-241`：

```rust
            let mut input_marked = false;
            if let Some(session) = state.threads.get(&thread_id) {
                match session.store.mark_input(&thread_id) {
                    Ok(Some(_)) => input_marked = true,
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
                    }
                }
            }
            if input_marked {
                state
                    .hub
                    .broadcast(&crate::protocol::Notification::ListChanged {})
                    .await;
            }
```

同时检查现有 `turn/interject` 测试（在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/` 下 grep `turn/interject`），新增或补充断言验证 `turn/interject` 成功后广播了 `thread/listChanged` 通知（注意现有测试若按顺序读下一帧而非 `read_response(id)`，需同步确认不被额外的 `thread/listChanged` 帧卡住）。

- [ ] **Step 5: 运行 Rust 单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(meta_cache) | test(interject)'`
Expected: PASS（全部通过）。

- [ ] **Step 6: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/
git commit -m "fix(app-server): include unix inode in meta cache fingerprint and broadcast listChanged on interject"
```

---

### Task 2: 前端 `useSessionState` 升级 `refreshThreads` 为 single-flight + trailing rerun 并暴露按槽位 ref

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts:465-549, 704-725`
- Test: `desktop/src/hooks/useSessionState.test.tsx`

**Interfaces:**
- Consumes: `inFlightRefreshRef`, `getClientForSlot`, `resolveActiveSlot`, `groupsBySlotRef`, `pinnedBySlotRef`
- Produces:
  - `refreshThreads(slot?: Slot): Promise<WorkspaceGroup[] | null>`（同槽位在飞期间再被调用时标记 `rerunNeeded = true`，并返回尾随重拉后的结果 Promise）
  - `useSessionState` 返回值新增 `groupsBySlotRef` 与 `pinnedBySlotRef`（供 Task 3 的 `notificationRouter` 读取）

- [ ] **Step 1: 在 `desktop/src/hooks/useSessionState.test.tsx` 编写失败单测**

在 `desktop/src/hooks/useSessionState.test.tsx` 中新增测试用例，验证：
1. 当某槽位（例如远端槽位 `"srv-1"`）已有一次挂起的 `thread/listAll` 时，再次调用 `refreshThreads("srv-1")` 不会立即发第二条并发请求，而是在第一条返回后**自动发起一次尾随 `thread/listAll`**，并且第二次调用的 Promise 解析为尾随请求返回的最新顺序；
2. 连续触发 3 次（1 次在飞 + 2 次重叠调用）只合并为 1 次在飞 + 1 次尾随重拉（总共 2 次 RPC，不风暴）；
3. 若在第一次请求在飞期间客户端已切换或断开（`getClient("srv-1")` 返回 `null` 或新 client），尾随重拉不再发旧 client 的请求，且第二次调用的 Promise 解析为 `null`（不挂起）。

```tsx
it("schedules a trailing thread/listAll when refreshThreads is called while one is in flight", async () => {
  type Deferred<T> = { promise: Promise<T>; resolve: (v: T) => void };
  const defer = <T,>(): Deferred<T> => {
    let resolve!: (v: T) => void;
    const promise = new Promise<T>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  };

  const calls: Array<Deferred<ListAllResponse>> = [];
  const remoteClient = {
    request: vi.fn((method: string) => {
      if (method === "thread/listAll") {
        const d = defer<ListAllResponse>();
        calls.push(d);
        return d.promise;
      }
      return Promise.resolve({});
    }),
  } as unknown as RpcClient;

  // 渲染 useSessionState，getClient("srv-1") 返回 remoteClient
  // ...（沿用该测试文件已有的 harness / renderHook 辅助函数）
  const p1 = result.current.refreshThreads("srv-1");
  expect(calls).toHaveLength(1);

  // 在飞期间连续触发两次刷新（模拟 newThread 的 listAll 未回时 turn/start 又触发刷新）
  const p2 = result.current.refreshThreads("srv-1");
  const p3 = result.current.refreshThreads("srv-1");
  expect(calls).toHaveLength(1);

  // 第一次返回旧顺序 [t-old, t-spoken]
  calls[0].resolve({
    groups: [
      {
        workspace: "/srv/proj",
        exists: true,
        threads: [makeThread("t-old"), makeThread("t-spoken")],
      },
    ],
    pinned: [],
    etag: "v1:aaaaaaaaaaaaaaaa",
  });
  await p1;

  // 应立即触发唯一一次尾随请求
  await vi.waitFor(() => expect(calls).toHaveLength(2));

  // 尾随请求返回 mark_input 后的新顺序 [t-spoken, t-old]
  calls[1].resolve({
    groups: [
      {
        workspace: "/srv/proj",
        exists: true,
        threads: [makeThread("t-spoken"), makeThread("t-old")],
      },
    ],
    pinned: [],
    etag: "v1:bbbbbbbbbbbbbbbb",
  });

  const [r2, r3] = await Promise.all([p2, p3]);
  expect(r2?.[0].threads.map((t) => t.thread_id)).toEqual(["t-spoken", "t-old"]);
  expect(r3?.[0].threads.map((t) => t.thread_id)).toEqual(["t-spoken", "t-old"]);
  expect(calls).toHaveLength(2);
});
```

- [ ] **Step 2: 运行测试验证其失败**

Run: `cd desktop && npm test -- src/hooks/useSessionState.test.tsx`
Expected: FAIL — `calls` 长度停留在 `1`，`r2` 返回旧顺序 `["t-old", "t-spoken"]`。

- [ ] **Step 3: 修改 `desktop/src/hooks/useSessionState.ts` 实现 single-flight + trailing rerun 并暴露按槽位 ref**

替换 `desktop/src/hooks/useSessionState.ts:465-548`：

```ts
  // 每个槽位上正在飞的 `thread/listAll` 请求：single-flight + trailing rerun。
  // 同一槽位并发到来时不并发打出多条 RPC，但记录 `rerunNeeded = true` 并在当前
  // 请求落定后立即补发唯一一次尾随重拉，确保高 RTT（远端 SSH）下旧请求绝不会
  // 吞掉 `mark_input` 或新通知之后的排序更新。
  type InFlightRefreshEntry = {
    client: RpcClient;
    promise: Promise<WorkspaceGroup[] | null>;
    rerunNeeded: boolean;
    followUpPromise: Promise<WorkspaceGroup[] | null> | null;
    resolveFollowUp: ((value: WorkspaceGroup[] | null) => void) | null;
  };
  const inFlightRefreshRef = useRef<
    Record<Slot, InFlightRefreshEntry | undefined>
  >({});

  const refreshThreads = (slot?: Slot): Promise<WorkspaceGroup[] | null> => {
    const targetSlot = slot ?? resolveActiveSlot();
    const c = getClientForSlot(targetSlot);
    if (!c) return Promise.resolve(null);
    const inFlight = inFlightRefreshRef.current[targetSlot];
    if (inFlight?.client === c) {
      inFlight.rerunNeeded = true;
      if (inFlight.followUpPromise === null) {
        inFlight.followUpPromise = new Promise<WorkspaceGroup[] | null>(
          (resolve) => {
            inFlight.resolveFollowUp = resolve;
          },
        );
      }
      return inFlight.followUpPromise;
    }
    const promise = (async (): Promise<WorkspaceGroup[] | null> => {
      try {
        const slotGroups = groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
        const slotPinned = pinnedBySlotRef.current[targetSlot] ?? EMPTY_PINNED;
        const remoteMode = targetSlot !== LOCAL_SLOT || isRemoteClient();
        const params = buildListAllParams(
          remoteMode,
          slotGroups,
          slotPinned,
          etagBySlotRef.current[targetSlot] ?? null,
        );
        const r = await c.request<ListAllResponse>("thread/listAll", params);
        // A late list belongs to the connection that requested it, not whichever
        // host is active now. Never render or persist another host's response.
        if (getClientForSlot(targetSlot) !== c) return null;
        if (r.unchanged === true) {
          if (typeof r.etag === "string" && r.etag.length > 0) {
            etagBySlotRef.current[targetSlot] = r.etag;
          }
          return groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
        }
        const nextEtag = typeof r.etag === "string" && r.etag.length > 0 ? r.etag : null;
        etagBySlotRef.current[targetSlot] = nextEtag;
        const nextGroups = r.groups;
        const nextPinned = r.pinned ?? [];
        setGroupsForSlot(targetSlot, nextGroups);
        setPinnedForSlot(targetSlot, nextPinned);
        if (targetSlot === resolveActiveSlot()) {
          if (typeof r.running_subagents === "number") {
            setRunningSubagents(r.running_subagents);
          }
          store.seed(nextGroups.flatMap((g) => g.threads));
        }
        if (targetSlot === LOCAL_SLOT) {
          if (isRemoteClient()) {
            scheduleListCache(nextGroups, nextPinned, nextEtag);
          } else if (cacheLocal?.()) {
            scheduleListCache(nextGroups, nextPinned, null);
          }
        }
        return nextGroups;
      } catch {
        return null;
      }
    })();
    const entry: InFlightRefreshEntry = {
      client: c,
      promise,
      rerunNeeded: false,
      followUpPromise: null,
      resolveFollowUp: null,
    };
    inFlightRefreshRef.current[targetSlot] = entry;
    void promise.finally(() => {
      if (inFlightRefreshRef.current[targetSlot] === entry) {
        delete inFlightRefreshRef.current[targetSlot];
      }
      if (entry.rerunNeeded) {
        const resolveFollowUp = entry.resolveFollowUp;
        if (getClientForSlot(targetSlot) === c) {
          void refreshThreads(targetSlot).then(
            (next) => resolveFollowUp?.(next),
            () => resolveFollowUp?.(null),
          );
        } else {
          resolveFollowUp?.(null);
        }
      }
    });
    return promise;
  };
```

同时在 `clearSlot` / `clearRemoteSlots` / `pairingVersion` 清理 `inFlightRefreshRef.current[...]` 时，如果被删除的 entry 带有 `resolveFollowUp`，调用 `entry.resolveFollowUp?.(null)` 并置 `entry.rerunNeeded = false`，防止清理槽位时挂起 Promise。

在 `useSessionState` 返回对象（约 L707-710）中暴露：
```ts
    groupsBySlotRef,
    pinnedBySlotRef,
```

- [ ] **Step 4: 运行测试与类型检查**

Run: `cd desktop && npm test -- src/hooks/useSessionState.test.tsx && npx tsc --noEmit`
Expected: PASS，零类型错误。

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/hooks/useSessionState.ts desktop/src/hooks/useSessionState.test.tsx
git commit -m "fix(desktop): add trailing rerun to refreshThreads single-flight per slot"
```

---

### Task 3: 前端 `notificationRouter` 在 `ownsThreadView` 之前按来源 `slot` 刷新非活动槽位列表

**Files:**
- Modify: `desktop/src/hooks/notificationRouter.ts:435-465, 630-662, 815-817`
- Test: `desktop/src/hooks/notificationRouter.test.ts`

**Interfaces:**
- Consumes: `sess.refreshThreads(slot?: Slot)`, `sess.groupsBySlotRef?.current[slot]`, `sess.pinnedBySlotRef?.current[slot]` (fallback `sess.groupsRef` / `sess.pinnedRef` when optional in older test mocks)
- Produces: 非活动远端槽位收到 `thread/status/updated(running)`、`thread/started`（未知 id）、`turn/completed` 时自动调用 `sess.refreshThreads(slot)`，且不穿透 `ownsThreadView` 污染活动槽位视图；活动槽位保持只调用一次 `sess.refreshThreads(slot)`。

- [ ] **Step 1: 在 `desktop/src/hooks/notificationRouter.test.ts` 编写失败单测**

新增测试用例，覆盖 `activeSlotRef.current === "local"` 而通知来自远端槽位 `"srv-1"` 的场景：
1. `"srv-1"` 发来 `thread/status/updated`（`status: "running"`）→ 调用 `sess.refreshThreads("srv-1")` 一次，且 `store.applyNotification` 未被调用；
2. `"srv-1"` 发来 `thread/started`（`thread_id: "remote-new"` 不在 `groupsBySlotRef.current["srv-1"]` 与 `pinnedBySlotRef.current["srv-1"]`）→ 调用 `sess.refreshThreads("srv-1")` 一次；若已存在则不调用；
3. `"srv-1"` 发来 `turn/completed` → 调用 `sess.refreshThreads("srv-1")` 一次，且 `store.applyNotification` 未被调用；
4. 活动槽位 `"srv-1"` 收到 `thread/status/updated(running)` 与 `turn/completed` 时，各只调用 `sess.refreshThreads("srv-1")` **一次**（不重复触发）。

- [ ] **Step 2: 运行测试验证其失败**

Run: `cd desktop && npm test -- src/hooks/notificationRouter.test.ts`
Expected: FAIL — 非活动槽位 `"srv-1"` 的三条通知均被 `ownsThreadView` 拦截，`sess.refreshThreads` 未被调用。

- [ ] **Step 3: 修改 `desktop/src/hooks/notificationRouter.ts`**

1. 在 `thread/listChanged` / `thread/groupsChanged` 分支之后、`if (!ownsThreadView(slot, activeSlotRef.current, n.method))` 之前（约 L450），插入来源槽位列表刷新逻辑（**不提前 return**）：

```ts
        // 统一多槽位侧栏：远端工作区与本机工作区同时可见。起轮（更新 last_input_at）、
        // 远端新建会话、回合收尾都属于「该槽位列表顺序/摘要变化」，必须在
        // `ownsThreadView` 之前按来源 `slot` 刷新，但**不**提前 return——非活动槽位
        // 随后仍会被 `ownsThreadView` 拦下，绝不把内容/状态写入当前活动视图。
        if (n.method === "thread/status/updated" && n.params.status === "running") {
          void sess.refreshThreads(slot);
        } else if (n.method === "thread/started") {
          const slotGroups =
            sess.groupsBySlotRef?.current[slot] ??
            (slot === activeSlotRef.current ? sess.groupsRef.current : []);
          const slotPinned =
            sess.pinnedBySlotRef?.current[slot] ??
            (slot === activeSlotRef.current ? sess.pinnedRef.current : []);
          const known =
            slotGroups.some((g) =>
              g.threads.some((t) => t.thread_id === n.params.thread_id),
            ) ||
            slotPinned.some((t) => t.thread_id === n.params.thread_id);
          if (!known) {
            void sess.refreshThreads(slot);
          }
        } else if (n.method === "turn/completed") {
          void sess.refreshThreads(slot);
        }
```

2. 删除 `ownsThreadView` 之后原有的三处重复无参调用：
   - 原 L630-640 的 `if (n.method === "thread/status/updated" && n.params.status === "running") { void sess.refreshThreads(); }`
   - 原 L651-661 的 `if (n.method === "thread/started" && ...) { void sess.refreshThreads(); }`
   - 原 L816 的 `if (n.method === "turn/completed") void sess.refreshThreads();`

- [ ] **Step 4: 运行测试与类型检查**

Run: `cd desktop && npm test -- src/hooks/notificationRouter.test.ts && npx tsc --noEmit`
Expected: PASS，零类型错误。

- [ ] **Step 5: Commit Task 3**

```bash
git add desktop/src/hooks/notificationRouter.ts desktop/src/hooks/notificationRouter.test.ts
git commit -m "fix(desktop): refresh source slot list on background turn and thread notifications"
```

---

### Task 4: 前端 `useComposerActions`、`useThreadMutations` 与 `App.tsx` 显式绑定 `targetSlot`

**Files:**
- Modify: `desktop/src/hooks/useComposerActions.ts:150-215, 570-590, 950-975, 1050-1200`
- Modify: `desktop/src/hooks/useThreadMutations.ts:293-376`
- Modify: `desktop/src/App.tsx:2123-2165`
- Test: `desktop/src/hooks/useComposerActions.test.tsx`
- Test: `desktop/src/hooks/useThreadMutations.test.tsx`

**Interfaces:**
- Consumes: `activeSlotRef: { current: Slot }`, `sess.refreshThreads(slot?: Slot)`
- Produces:
  - `useComposerActions` 的 `Deps` 接受可选 `activeSlotRef?: { current: Slot }`，且 `sess.refreshThreads` 接受 `(slot?: Slot) => Promise<unknown>`；发送消息与 `/fork` 均在发包前捕获 `targetSlot` 并传入 `sess.refreshThreads(targetSlot)`。
  - `useThreadMutations.newThread` 在 `thread/start` 前捕获 `targetSlot = activeSlotRef.current` 并传入 `sess.refreshThreads(targetSlot)`。

- [ ] **Step 1: 在 `useComposerActions.test.tsx` 和 `useThreadMutations.test.tsx` 编写失败单测**

1. 在 `desktop/src/hooks/useComposerActions.test.tsx` 新增测试：
   - 初始 `activeSlotRef.current = "srv-1"`；
   - 触发 `send("hello")`，在 `turn/start` RPC 挂起期间将 `activeSlotRef.current` 切为 `"local"`；
   - `turn/start` resolve 后，断言 `sess.refreshThreads` 以 `"srv-1"` 被调用（而不是无参或 `"local"`）。
2. 在 `desktop/src/hooks/useThreadMutations.test.tsx` 新增测试：
   - 初始 `activeSlotRef.current = "srv-1"`；
   - 调用 `newThread("/srv/proj")`，在 `thread/start` 挂起期间将 `activeSlotRef.current` 切为 `"local"`；
   - `thread/start` resolve 后，断言 `sess.refreshThreads` 以 `"srv-1"` 被调用。

- [ ] **Step 2: 运行测试验证其失败**

Run: `cd desktop && npm test -- src/hooks/useComposerActions.test.tsx src/hooks/useThreadMutations.test.tsx`
Expected: FAIL — `sess.refreshThreads` 被无参调用（未传入 `"srv-1"`）。

- [ ] **Step 3: 修改 `useComposerActions.ts`、`useThreadMutations.ts` 与 `App.tsx`**

1. `desktop/src/hooks/useComposerActions.ts`：
   - 在 `Deps` 中增加 `activeSlotRef?: { current: Slot };`，并将 `sess` 类型改为 `{ refreshThreads: (slot?: Slot) => Promise<unknown> }`。
   - `runSendAttempts` 入参新增 `targetSlot?: Slot`，L972 改为 `void sess.refreshThreads(targetSlot);`。
   - `sendInner` 在 `const c = clientRef.current;` 同处捕获 `const targetSlot = activeSlotRef?.current;`，传给 `runSendAttempts({ ..., targetSlot })`。
   - `/fork` 分支在 `c.request("thread/fork", ...)` 前捕获 `const targetSlot = activeSlotRef?.current;`，L583 改为 `await sess.refreshThreads(targetSlot);`。
2. `desktop/src/App.tsx`：
   - 在 `useComposerActions({ ... })`（约 L2125）中传入 `activeSlotRef: connectionContext.activeSlotRef,`。
3. `desktop/src/hooks/useThreadMutations.ts`：
   - `newThread` 在 `const c = clientRef.current;` 处捕获 `const targetSlot = activeSlotRef.current;`，L353-354 改为 `void sess.refreshThreads(targetSlot)`。

- [ ] **Step 4: 运行前端全量相关测试与类型检查**

Run: `cd desktop && npm test -- src/hooks/useSessionState.test.tsx src/hooks/notificationRouter.test.ts src/hooks/useComposerActions.test.tsx src/hooks/useThreadMutations.test.tsx && npx tsc --noEmit`
Expected: PASS，零类型错误。

- [ ] **Step 5: Commit Task 4**

```bash
git add desktop/src/hooks/useComposerActions.ts \
        desktop/src/hooks/useComposerActions.test.tsx \
        desktop/src/hooks/useThreadMutations.ts \
        desktop/src/hooks/useThreadMutations.test.tsx \
        desktop/src/App.tsx
git commit -m "fix(desktop): capture target slot before send and newThread list refreshes"
```

---

### Task 5: 端到端回归验证与门禁检查

- [ ] **Step 1: 运行 Rust 格式化与本地 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全绿通过。

- [ ] **Step 2: 运行前端类型检查与测试**

Run: `cd desktop && npx tsc --noEmit && npm test -- src/hooks/useSessionState.test.tsx src/hooks/notificationRouter.test.ts src/hooks/useComposerActions.test.tsx src/hooks/useThreadMutations.test.tsx src/components/ThreadSidebar.test.tsx`
Expected: 全绿通过。
