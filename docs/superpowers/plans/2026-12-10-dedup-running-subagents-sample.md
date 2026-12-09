# Deduplicate Running Subagents Sample by Daemon Socket Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent `daemon_sample` from querying and summing the same project daemon multiple times when multiple `ProjectRuntimes` entries (such as git linked worktrees) share one `socket_path`.

**Architecture:** Track visited `handle.socket_path` values in a `HashSet<PathBuf>` inside `power_busy::daemon_sample` before issuing the blocking `ListTaskSummaries` IPC. Keep `ProjectRuntimes` keying, `BusySampler`, RPC protocol, and frontend rendering unchanged.

**Tech Stack:** Rust (`yi-agent-app-server`), `std::collections::HashSet`, `cargo nextest`, `just ci`.

## Global Constraints

- Do not change `ProjectRuntimes` key semantics (`project_key(&cfg.workdir)`).
- Keep `binding.current_handle_no_touch()` so sampling never refreshes `last_active`.
- Do not change `ListTaskSummaries` IPC schema or frontend `runningSessions.ts` formulas.
- Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before completing.

---

### Task 1: Deduplicate `daemon_sample` by `handle.socket_path` with TDD regression test

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:16-21`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:161-203`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:502-590`

**Interfaces:**
- Consumes: `crate::power_busy::daemon_sample(&ProjectRuntimes) -> DaemonSample`
- Produces: unchanged signature `pub(crate) fn daemon_sample(runtimes: &ProjectRuntimes) -> DaemonSample`, now deduplicating IPC probes per unique `handle.socket_path`.

- [ ] **Step 1: Write the failing test**

In `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`, inside `mod tests` right after `daemon_sample_sums_running_subagents_across_projects` (around line 589), add a helper that accepts multiple connections and counts hits, plus the regression test:

```rust
    /// 造一个可连续受理多次 `ListTaskSummaries` 的假 daemon，并统计收到的请求次数。
    ///
    /// 受理线程按非阻塞轮询配合停止标志退出，避免测试在去重后只连一次时卡死在 `accept()`。
    fn spawn_counting_summaries_daemon(
        socket: std::path::PathBuf,
        tasks: Vec<yi_agent_store::ipc::IpcTaskSummary>,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<AtomicBool>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let hits_bg = Arc::clone(&hits);
        let stop_bg = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        hits_bg.fetch_add(1, Ordering::Relaxed);
                        stream.set_nonblocking(false).unwrap();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() {
                            continue;
                        }
                        let request: yi_agent_store::ipc::RequestEnvelope =
                            serde_json::from_str(line.trim_end())
                                .expect("request frame must parse");
                        let response = yi_agent_store::ipc::ResponseEnvelope {
                            protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                            request_id: request.request_id,
                            event_id: None,
                            event: None,
                            result: yi_agent_store::ipc::IpcResponse::TaskSummaries {
                                tasks: tasks.clone(),
                            },
                        };
                        let mut stream = stream;
                        let _ = writeln!(
                            stream,
                            "{}",
                            serde_json::to_string(&response)
                                .expect("response frame must serialize")
                        );
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        (hits, stop, handle)
    }

    /// 多个 worktree 共享同一个 daemon socket 时，`daemon_sample` 只能查一次、算一次，
    /// 不能把同一批运行中的 subagent 按 worktree 数量重复累加。
    #[test]
    fn daemon_sample_deduplicates_bindings_sharing_a_socket() {
        let dir = tempfile::TempDir::new().unwrap();

        // 共享 daemon（模拟主仓库 + 2 个 linked worktree 共用同一个 runtime.sock）：
        // 1 个 root + 2 个 running subagent。
        let shared_socket = dir.path().join("shared.sock");
        let (shared_hits, shared_stop, shared_daemon) = spawn_counting_summaries_daemon(
            shared_socket.clone(),
            vec![
                summary_fixture(true, "running"),
                summary_fixture(false, "running"),
                summary_fixture(false, "running"),
            ],
        );

        // 独立项目 daemon：1 个 running subagent，验证跨项目求和不受影响。
        let other_socket = dir.path().join("other.sock");
        let other_daemon = spawn_summaries_daemon(
            other_socket.clone(),
            vec![summary_fixture(false, "running")],
        );

        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        {
            let mut guard = runtimes.lock().unwrap();
            for name in ["main-repo", "wt-1", "wt-2"] {
                let ws = dir.path().join(name);
                let binding = RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: shared_socket.clone(),
                    workspace_root: ws.clone(),
                    session_id: String::new(),
                    task_id: String::new(),
                    capability: String::new(),
                });
                guard.insert(ws, Ok(binding));
            }
            let other_ws = dir.path().join("other-repo");
            let other_binding =
                RuntimeBinding::fixed(yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: other_socket,
                    workspace_root: other_ws.clone(),
                    session_id: String::new(),
                    task_id: String::new(),
                    capability: String::new(),
                });
            guard.insert(other_ws, Ok(other_binding));
        }

        let sample = daemon_sample(&runtimes);
        shared_stop.store(true, Ordering::Relaxed);
        let _ = shared_daemon.join();
        let _ = other_daemon.join();

        assert_eq!(
            sample.running_subagents, 3,
            "shared daemon must be counted once (2) plus other daemon (1)"
        );
        assert!(sample.busy);
        assert_eq!(
            shared_hits.load(Ordering::Relaxed),
            1,
            "shared daemon socket must be probed only once per sample"
        );
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(daemon_sample_deduplicates_bindings_sharing_a_socket)'
```
Expected: FAIL with `assertion left == right failed ... left: 7, right: 3` (shared daemon counted 3 times).

- [ ] **Step 3: Implement socket deduplication in `daemon_sample`**

In `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`:

1. Update imports at lines 16-21:
```rust
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
```

2. Update `daemon_sample` (lines 170-186) to skip already-visited `handle.socket_path`:
```rust
    // 遍历**全部** binding，不再短路：`running_subagents` 要跨所有已挂载项目求和。
    // 但同一 git 仓库的多个 linked worktree（或设置了 `YI_AGENT_RUNTIME_DIR` 时）
    // 会在 `runtimes` 里占多个键，却共享同一个 daemon socket；按 `socket_path` 去重，
    // 确保每个 daemon 每轮只查一次、不重复累加同一批 subagent。
    let mut sample = DaemonSample::default();
    let mut seen_sockets: HashSet<PathBuf> = HashSet::new();
    for binding in &bindings {
        // 关键：`current_handle_no_touch` 而不是 `current()`。
        let Ok(handle) = binding.current_handle_no_touch() else {
            continue;
        };
        if !seen_sockets.insert(handle.socket_path.clone()) {
            continue;
        }
```

- [ ] **Step 4: Run tests and formatting checks**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-app-server -E 'test(power_busy)'
```
Expected: All `power_busy` tests PASS, including `daemon_sample_deduplicates_bindings_sharing_a_socket` and `daemon_sample_sums_running_subagents_across_projects`.

- [ ] **Step 5: Run crate tests and full CI gate**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-app-server
```
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs
git commit -m "fix(app-server): deduplicate daemon_sample by socket path"
```
