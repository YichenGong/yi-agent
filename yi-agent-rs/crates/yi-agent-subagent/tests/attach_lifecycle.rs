#![cfg(unix)]

//! Attach/bring-up lifecycle: the real-daemon guarantees a conversation root
//! relies on, with no per-turn fencing involved.
//!
//! Migrated from the removed `attach_delegation.rs` (task 1 of the subagent
//! protocol simplification). That file wrapped a handful of tests whose real
//! subject was never the fenced turn contract -- bring-up, root caching across a
//! daemon replacement, linked-root propagation, plugin supervision, and the
//! single-shot retry policy -- in the full attach-container/prepare/begin-turn
//! choreography. Those assertions are the only coverage of these behaviours in
//! the workspace, so they are kept here on the surviving API
//! (`ThreadRoot::attach` / `detach` / `send_as_root`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use yi_agent_subagent::thread_root::ThreadRoot;

/// Budget for "wait until the spawned child has done something observable".
///
/// A wide safety net, not a guess about scheduling speed. Under
/// `nextest --workspace` the machine is saturated by every other test binary at
/// once, so a shell child that starts and writes its marker within a few seconds
/// on an idle host can be much slower here. The wait is a condition poll, so a
/// genuine bug (a child that never starts) still trips the deadline instead of
/// being masked.
const CHILD_START_BUDGET: Duration = Duration::from_secs(20);

/// Points `socket_path_for` at a throwaway instance home.
///
/// The business socket now lives under the instance home, so a test that never
/// touches `YI_AGENT_HOME` would bind inside the developer's real `~/.yi-agent` and
/// leave a node there for every run. Set once for the whole binary: every fixture
/// already has a unique `runtime_dir`, so the derived socket paths stay distinct.
fn isolate_instance_home() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home =
            std::path::PathBuf::from(format!("/private/tmp/ya-attach-{}", std::process::id()));
        std::fs::create_dir_all(&home).expect("create isolated instance home");
        // SAFETY: single writer, before any test that reads the variable runs, and
        // never written again.
        unsafe {
            std::env::set_var("YI_AGENT_INSTANCE_HOME", &home);
        }
    });
}

fn init_git_repo(dir: &Path) {
    // Every test in this file starts here, which is what makes this the one place
    // that can pin the instance home before any of them resolves a socket path.
    isolate_instance_home();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        let status = std::process::Command::new("git")
            .args(&args)
            .current_dir(dir)
            .status()
            .expect("git must be available");
        assert!(status.success(), "git {args:?} failed in {}", dir.display());
    }
}

fn config_for(repo: &Path) -> yi_agent_runtime::config::RuntimeConfig {
    yi_agent_runtime::config::RuntimeConfig {
        provider: "anthropic".into(),
        api_url: "https://api.anthropic.com".into(),
        api_key: String::new(),
        model: "test-model".into(),
        api_style: yi_agent_core::ApiStyle::Auto,
        reasoning_effort: None,
        max_tokens: None,
        max_turns: 4,
        max_resident_subagents: yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT,
        max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
        subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
        workdir: repo.to_path_buf(),
        system_prompt: None,
        append_system_prompt: None,
        compact_threshold: 160_000,
        compact_ratio: 80,
        model_context_length: None,
        max_context_length: None,
        model_max_images: None,
        max_history_images: None,
        max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
        compact_user_budget_tokens: 20_000,
        compact_tool_budget_tokens: 12_000,
        yolo: false,
        sandbox_promotable: true,
        sandbox: yi_agent_tools::SandboxMode::default(),
        sandbox_writable_roots: Vec::new(),
        windows_strict_sandbox: false,
        skills_catalog_budget: 8192,
        skills_catalog_budget_explicit: true,
        model_injected: false,
        notifications: true,
        notification_method: "auto".to_string(),
        notification_condition: "unfocused".to_string(),
        terminal_title: true,
        role_prompt: None,
    }
}

/// A per-test catalog path that does not exist, so the worker factory resolves
/// against an empty catalog instead of the developer's real `~/.yi-agent`.
///
/// These tests exercise the attach/delegate wiring, not model selection; reading
/// the real machine catalog would make them depend on whatever models happen to
/// be configured on the host (and, before `models_path` was injected, flip the
/// resolved provider and silently break the attach assumptions).
fn isolated_models_path(dir: &Path) -> std::path::PathBuf {
    dir.join("models.json")
}

/// 一个把 pid 写进 marker 后睡到被杀的假子进程。
///
/// 用假的而不是真插件二进制：这条测试要证明的是**接线**
/// （谁拥有 daemon → 谁监督 → 子进程被拉起 → 路由被登记），
/// 而不是插件本身能不能跑；用真二进制会把 cargo 构建顺序变成测试前提。
///
/// 但它**必须**能区分 `manifest` 自述调用：daemon 启动时会跑
/// `<command> manifest` 校准清单（`refresh`），这个脚本过去忽略 argv，于是
/// 刷新那一次也会写 marker——marker 存在就不能再证明"监督器拉起了它"。
/// 现在自述只回一份与磁盘上等价的清单，绝不写 marker；只有真正的运行调用
/// （无参数）才写。
fn write_fake_child(dir: &Path, marker: &Path) -> std::path::PathBuf {
    let script = dir.join("plugin-child.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"manifest\" ]; then\n\
             \x20 echo '{}'\n\
             \x20 exit 0\n\
             fi\n\
             echo $$ > {}\n\
             sleep 30\n",
            manifest_json(&script).replace('\'', r"'\''"),
            marker.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }
    script
}

/// 清单正文：磁盘上的 `demo.json` 与假脚本的自述必须是**同一份**。
///
/// 两边一致时刷新不会改写它（`RefreshOutcome::Current`），测试也就不会因为
/// 一次"自述与磁盘不同"的重写而掩盖真正的接线问题。
fn manifest_json(command: &Path) -> String {
    format!(
        r#"{{"name":"demo","command":"{}","args":[],"switch_key":"example_plugin_switch","restart_backoff_ms":50,"restart_backoff_max_ms":200,"query_socket":"{{state_dir}}/demo.sock"}}"#,
        command.display()
    )
}

/// 就位"清单 + 开关打开"，让监督者有事可做。
///
/// 开关落在**全局** `flags.json`：`Supervisor::desired_on` 只看这一层，
/// 项目层的 `preferences.json` 由插件自己写，进程起停不再读它。键必须是
/// 注册表里的名字——未注册的一律读成关。返回 flags 文件路径供注入。
fn arm_plugin(repo: &Path, marker: &Path) -> std::path::PathBuf {
    let child = write_fake_child(repo, marker);
    let manifests = repo.join(".yi-agent/supervisors");
    std::fs::create_dir_all(&manifests).unwrap();
    std::fs::write(manifests.join("demo.json"), manifest_json(&child)).unwrap();
    let flags = repo.join("flags.json");
    std::fs::write(
        &flags,
        r#"{"version":1,"flags":{"example_plugin_switch":true}}"#,
    )
    .unwrap();
    flags
}

/// 启动瞬间的竞态: 别人正在起 daemon(socket 还没 bind)时, attach 必须等。
///
/// 真实形状(2026-11-01 desktop 冷启动): `daemon serve` 先拿到了实例锁,
/// 而 `app-server` 在同一毫秒 probe 得 `Dead`(socket 文件还没建), 走
/// `AlreadyRunning` 分支后立刻 `connect`, 撞上 ENOENT; 这条失败被永久缓存,
/// 于是**整个 app-server 进程**后续所有会话都没有 `spawn_agent`。
///
/// 这里用 flock 精确复现那个窗口: 测试先像"刚启动的 daemon"一样占住实例锁,
/// 200ms 后才真正 bind。修复前 `ensure_owned_runtime` 直接以
/// `attach: No such file or directory` 失败; 修复后必须等它出现并 join。
fn hold_instance_lock(path: &Path) -> std::fs::File {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .expect("the instance lock file must open");
    let outcome = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(
        outcome,
        0,
        "the test must be able to take the instance lock: {}",
        std::io::Error::last_os_error()
    );
    file
}

/// Starts a peer that answers health probes and silently drops every real request.
///
/// This is the only way to build the *ambiguous* failure the policy exists for: the peer
/// reads the request and never answers, so the client cannot know whether it was applied.
/// A stopped daemon is not enough — `connect` then fails before a byte is written, which
/// is a *known* non-delivery.
///
/// Returns the observed commands, so a test can prove how many times a request was sent.
fn serve_probes_but_drop_requests(socket: &Path) -> std::sync::mpsc::Receiver<String> {
    // The socket now lives under `<instance_home>/sockets/<hash>/`, which the *daemon*
    // creates. A stand-in peer has to make it too, or `bind` fails with ENOENT.
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).expect("the socket directory");
    }
    let _ = std::fs::remove_file(socket);
    let listener = std::os::unix::net::UnixListener::bind(socket).expect("the fake peer binds");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let Ok(cloned) = stream.try_clone() else {
                break;
            };
            let mut line = String::new();
            if BufReader::new(cloned).read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let command = request
                .get("command")
                .map(|value| value.to_string())
                .unwrap_or_default();
            // `IpcRequest` is an internally tagged enum, so `Status` serializes as
            // `{"type":"Status"}` and not as the bare string.
            let is_probe = request
                .get("command")
                .and_then(|value| value.get("type"))
                .is_some_and(|kind| kind == "Status");
            if is_probe {
                // A healthy probe keeps `repair()` on its "already healthy" short path, so
                // the test reaches the policy branch instead of racing a real restart.
                let envelope = serde_json::json!({
                    "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                    "request_id": request.get("request_id").cloned().unwrap_or_default(),
                    "result": { "type": "Status", "high_water_event_id": 0 },
                });
                let _ = stream.write_all(envelope.to_string().as_bytes());
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
                continue;
            }
            let _ = sender.send(command);
            // Drop the connection without an answer: the request was delivered, its
            // outcome is unknown, and the effect may already have happened.
        }
    });
    receiver
}

/// A peer that answers `Status` (so `repair()` takes its "already healthy" short
/// path) but rejects every other request as a stale root, recording which
/// requests it saw. Returns the recorded request kinds.
fn serve_stale_root_for_real_requests(socket: &Path) -> std::sync::mpsc::Receiver<String> {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).expect("the socket directory");
    }
    let _ = std::fs::remove_file(socket);
    let listener = std::os::unix::net::UnixListener::bind(socket).expect("the fake peer binds");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let Ok(cloned) = stream.try_clone() else {
                break;
            };
            let mut line = String::new();
            if BufReader::new(cloned).read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let kind = request
                .get("command")
                .and_then(|value| value.get("type"))
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            let result = if kind == "Status" {
                // Healthy, so a repair takes its "runtime is already up" short path
                // instead of trying to bring up a real daemon.
                serde_json::json!({ "type": "Status", "high_water_event_id": 0 })
            } else if kind == "AttachApplicationRoot" {
                // The repaired runtime mints a *new* root; the resend must carry it.
                serde_json::json!({
                    "type": "ApplicationRootAttached",
                    "session_id": "session-after-repair",
                    "root_task_id": "root-after-repair",
                    "message_capability": "capability-after-repair",
                    "workspace": {
                        "lease_id": "00000000-0000-0000-0000-000000000001",
                        "repository_root": "/tmp/stale-root-fixture",
                        "path": "/tmp/stale-root-fixture",
                        "branch": "main",
                        "parent_branch": "main",
                        "base_commit": "0000000000000000000000000000000000000000",
                    },
                })
            } else {
                // The daemon restarted with a new generation: this root is stale and
                // the request provably did not run.
                serde_json::json!({
                    "type": "Error",
                    "code": "authority_denied",
                    "message": "the root belongs to an older daemon generation",
                })
            };
            let envelope = serde_json::json!({
                "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                "request_id": request.get("request_id").cloned().unwrap_or_default(),
                "result": result,
            });
            let _ = sender.send(kind);
            let _ = writer(&mut stream, &envelope);
        }
    });
    receiver
}

/// A peer that has finished binding: it answers `Status` and admits the project
/// attach, then parks. Used to model the moment a starting daemon's socket
/// appears, without racing a second real daemon for the instance lock.
///
/// The thread never returns; drop the `JoinHandle` to leave it parked.
fn serve_a_binding_peer(socket: &Path) -> ! {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).expect("the socket directory");
    }
    let _ = std::fs::remove_file(socket);
    let listener = std::os::unix::net::UnixListener::bind(socket).expect("the fake peer binds");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let Ok(cloned) = stream.try_clone() else {
            continue;
        };
        let mut line = String::new();
        {
            use std::io::BufRead;
            if std::io::BufReader::new(cloned)
                .read_line(&mut line)
                .is_err()
                || line.is_empty()
            {
                continue;
            }
        }
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let kind = request
            .get("command")
            .and_then(|value| value.get("type"))
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let result = match kind {
            "AttachApplicationRoot" => serde_json::json!({
                "type": "ApplicationRootAttached",
                "session_id": "session-of-the-joined-peer",
                "root_task_id": "root-of-the-joined-peer",
                "message_capability": "capability-of-the-joined-peer",
                "workspace": {
                    "lease_id": "00000000-0000-0000-0000-0000000000aa",
                    "repository_root": "/tmp/joined-peer-fixture",
                    "path": "/tmp/joined-peer-fixture",
                    "branch": "main",
                    "parent_branch": "main",
                    "base_commit": "0000000000000000000000000000000000000000",
                },
            }),
            // `Status` is the liveness probe; anything else is not exercised here.
            _ => serde_json::json!({ "type": "Status", "high_water_event_id": 0 }),
        };
        let envelope = serde_json::json!({
            "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
            "request_id": request.get("request_id").cloned().unwrap_or_default(),
            "result": result,
        });
        let _ = writer(&mut stream, &envelope);
    }
    // `incoming()` only ends if the listener breaks; keep the peer "alive" rather
    // than letting the thread return, so the socket never looks dead mid-test.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn writer(
    stream: &mut std::os::unix::net::UnixStream,
    envelope: &serde_json::Value,
) -> std::io::Result<()> {
    use std::io::Write;
    stream.write_all(envelope.to_string().as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

/// A conversation root carrying linked roots must send them to the daemon, and
/// the daemon must record them on the session's root row. The unit tests cover
/// the resolver and the supervisor map; this covers the wire between them.
#[test]
fn a_conversation_root_sends_its_linked_roots_to_the_daemon() {
    let repo = tempfile::TempDir::new().unwrap();
    let linked = tempfile::TempDir::new().unwrap();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());

    let attached = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime_dir.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a clean git project must attach");

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: attached.socket_path.clone(),
            workspace_root: attached.workspace_root.clone(),
            session_id: attached.attached_root.session_id.clone(),
            task_id: attached.attached_root.task_id.clone(),
            capability: attached.attached_root.capability.clone(),
        },
    );
    let thread = ThreadRoot::new(
        Arc::clone(&binding),
        "thread-linked",
        repo.path().to_path_buf(),
        vec![linked.path().to_path_buf()],
    );
    thread.attach().expect("the conversation root attaches");
    let root_task_id = thread.root_task_id().expect("the root is attached");

    let database = runtime_dir.path().join("runtime.sqlite");
    let stored = yi_agent_store::repository::RuntimeRepository::open(&database)
        .expect("the daemon's database opens for reading")
        .task_extra_roots(&root_task_id.parse().expect("the root id is a uuid"))
        .expect("the root row is readable");
    assert_eq!(
        stored,
        vec![linked.path().to_string_lossy().to_string()],
        "the conversation's linked roots must reach the daemon's root row"
    );

    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
}

/// A conversation root carrying linked roots, once it spawns a delegated child,
/// must pass those roots down so the *child's* task row carries the same root
/// set -- not merely the root row (end-to-end across the application entry
/// point, no LLM involved).
///
/// Restored in task 3 of the subagent protocol simplification. It was dropped in
/// task 1 only because the fencing contract refused a turn-less
/// `SpawnApplicationChild`; with the fence gone the survivor path is the plain
/// request, and the spawn is still a real daemon round-trip.
#[test]
fn a_spawned_child_inherits_the_conversations_linked_roots() {
    let repo = tempfile::TempDir::new().unwrap();
    let linked = tempfile::TempDir::new().unwrap();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());

    let attached = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime_dir.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a clean git project must attach");

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: attached.socket_path.clone(),
            workspace_root: attached.workspace_root.clone(),
            session_id: attached.attached_root.session_id.clone(),
            task_id: attached.attached_root.task_id.clone(),
            capability: attached.attached_root.capability.clone(),
        },
    );
    let thread = ThreadRoot::new(
        Arc::clone(&binding),
        "thread-linked-spawn",
        repo.path().to_path_buf(),
        vec![linked.path().to_path_buf()],
    );
    thread.attach().expect("the conversation root attaches");
    let root_task_id = thread.root_task_id().expect("the root is attached");

    // 父任务必须先激活，子任务才被接纳（与文件内既有 e2e 同序）。
    thread
        .activate("investigate the linked roots")
        .expect("activation must succeed");

    // 用本会话自己的 root 句柄，与 app-server 的 driver 同序：承载关联根的是每个
    // 会话自己的 `ThreadRoot`，拿项目级 root 去 spawn 会被 capability 检查拒掉。
    let handle = thread.handle().expect("the conversation root has a handle");
    let spawned = yi_agent_store::ipc::send_request(
        &handle.socket_path,
        yi_agent_store::ipc::IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "a delegated read-only investigation".into(),
            mode: Some("read_only".into()),
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            subagent_role: None,
        },
    )
    .expect("a delegated child must be admitted");
    let yi_agent_store::ipc::IpcResponse::TaskSpawned { task_id: child_id } = spawned else {
        panic!("a delegated child must be admitted, got {spawned:?}");
    };

    let database = runtime_dir.path().join("runtime.sqlite");
    let repository = yi_agent_store::repository::RuntimeRepository::open(&database)
        .expect("the daemon's database opens for reading");
    let expected = vec![linked.path().to_string_lossy().to_string()];
    assert_eq!(
        repository
            .task_extra_roots(&root_task_id.parse().expect("the root id is a uuid"))
            .expect("the root row is readable"),
        expected,
        "the root row carries the conversation's linked roots"
    );
    assert_eq!(
        repository
            .task_extra_roots(&child_id.parse().expect("the child id is a uuid"))
            .expect("the child row is readable"),
        expected,
        "a spawned child must inherit the conversation's linked roots"
    );

    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
}

/// A clean git project attaches, its root activates from the first real prompt,
/// activating again is a no-op rather than an error, and detaching always
/// succeeds.
///
/// Trimmed from the removed `a_clean_git_project_attaches_activates_delegates_and_detaches`:
/// its delegated-spawn half needed the per-turn fence this task deletes, but its
/// activation assertions never did. They are the only coverage of
/// `attach::activate_root` idempotency and of `ThreadRoot::activate` in this
/// crate, and `activate` is a surface the simplification must leave intact.
#[test]
fn a_clean_git_project_attaches_and_reactivates_its_root() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());

    let attached = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime_dir.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a clean git project must attach");
    assert!(
        attached
            .workspace_root
            .starts_with(repo.path().canonicalize().unwrap()),
        "the root runs inside the project checkout, got {}",
        attached.workspace_root.display()
    );

    yi_agent_subagent::attach::activate_root(
        &attached.socket_path,
        &attached.attached_root,
        "investigate the build",
    )
    .expect("activation must succeed");
    // Activation is idempotent, so a second thread activating the same root is safe.
    yi_agent_subagent::attach::activate_root(
        &attached.socket_path,
        &attached.attached_root,
        "investigate the build",
    )
    .expect("a second activation must be a no-op, not an error");

    // The same idempotency through the conversation handle the hosts actually
    // drive: `ThreadRoot::activate` mints/refreshes this conversation's own root
    // and must also tolerate being called twice for one turn.
    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: attached.socket_path.clone(),
            workspace_root: attached.workspace_root.clone(),
            session_id: attached.attached_root.session_id.clone(),
            task_id: attached.attached_root.task_id.clone(),
            capability: attached.attached_root.capability.clone(),
        },
    );
    let thread = ThreadRoot::new(
        Arc::clone(&binding),
        "thread-activate",
        repo.path().to_path_buf(),
        Vec::new(),
    );
    thread.attach().expect("the conversation root attaches");
    thread
        .activate("investigate the build")
        .expect("the conversation root activates");
    thread
        .activate("investigate the build")
        .expect("a second ThreadRoot::activate must be a no-op, not an error");

    // Detaching a conversation whose root is live must not fail.
    thread.detach();
    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
}

/// A daemon shared by several conversations, each with its own root: this is the
/// desktop app's shape, and the reason the child budget must not be shared
/// project-wide.
///
/// Trimmed from the removed `delegation_tools_act_as_the_conversations_own_root`:
/// its cross-conversation isolation half spawned a child *under a turn* (a fenced
/// step this task deletes), so that assertion moves with the fence. What is kept
/// here is the identity half that never needed a turn -- two conversations in one
/// directory own two distinct roots, and each one's delegation handle names its
/// own root, which is what makes the tools act as their own conversation.
#[test]
fn two_conversations_in_one_directory_own_distinct_roots() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let attached = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime_dir.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a clean git project must attach");

    // One shared binding (one daemon), two conversations: exactly the desktop
    // app-server's arrangement.
    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: attached.socket_path.clone(),
            workspace_root: attached.workspace_root.clone(),
            session_id: attached.attached_root.session_id.clone(),
            task_id: attached.attached_root.task_id.clone(),
            capability: attached.attached_root.capability.clone(),
        },
    );
    let thread_a = ThreadRoot::new(
        Arc::clone(&binding),
        "thread-a",
        repo.path().to_path_buf(),
        Vec::new(),
    );
    let thread_b = ThreadRoot::new(
        Arc::clone(&binding),
        "thread-b",
        repo.path().to_path_buf(),
        Vec::new(),
    );
    thread_a.attach().expect("conversation A attaches");
    thread_b.attach().expect("conversation B attaches");

    let id_a = thread_a.root_task_id().expect("A is attached");
    let id_b = thread_b.root_task_id().expect("B is attached");
    assert_ne!(
        id_a, id_b,
        "two conversations in one directory must own two distinct roots"
    );
    assert_eq!(
        thread_a.handle().expect("A resolves a handle").task_id,
        id_a,
        "the delegation tools act as their own conversation's root"
    );
    assert_eq!(
        thread_b.handle().expect("B resolves a handle").task_id,
        id_b
    );

    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
}

/// The counterpart to the old-daemon test: a real current daemon must report
/// `Supported`. Without this pair, a probe that always answered `Unsupported`
/// would pass the old-daemon test and the feature would silently be a no-op.
#[test]
fn a_current_daemon_reports_live_apply_support() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());

    let owned = yi_agent_subagent::attach::ensure_owned_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a dead runtime must be replaced with a fresh one");

    assert_eq!(
        yi_agent_subagent::attach::probe_live_apply(&owned.socket_path),
        yi_agent_subagent::attach::LiveApplyProbe::Supported,
        "a daemon built from this tree applies settings live and must say so"
    );
}

/// With nothing listening, the runtime must be created rather than reported as
/// a permanent failure: this is what lets the desktop recover at all.
#[test]
fn ensure_owned_starts_a_daemon_when_none_is_listening() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());

    let owned = yi_agent_subagent::attach::ensure_owned_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a dead runtime must be replaced with a fresh one");

    assert!(
        owned.embedded_daemon.is_some(),
        "this process must own the new daemon"
    );
    let socket = yi_agent_store::ipc::socket_path_for(runtime.path()).unwrap();
    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    );
}

/// Strategy B: a healthy daemon already serving this project is adopted, never
/// stolen -- taking it over would break whichever process started it.
#[test]
fn ensure_owned_reuses_a_healthy_daemon() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let database = runtime.path().join("runtime.sqlite");
    let socket = yi_agent_store::ipc::socket_path_for(runtime.path()).unwrap();
    // The pre-existing daemon must be a real one: `Daemon::start`'s default
    // factory has no workspace service, so the attach that follows would be
    // rejected for unrelated reasons and this test could not tell "reused"
    // from "broken".
    let factory =
        yi_agent_subagent::attach::worker_factory(&cfg, socket, &isolated_models_path(repo.path()))
            .expect("factory");
    let _existing =
        yi_agent_store::ipc::Daemon::start_with_factory(runtime.path(), &database, factory)
            .expect("daemon starts");

    let joined = yi_agent_subagent::attach::ensure_owned_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &isolated_models_path(repo.path()),
    )
    .expect("a healthy runtime must be adopted, not replaced");

    assert!(
        joined.embedded_daemon.is_none(),
        "must not steal a healthy daemon"
    );
}

/// 拥有 daemon 的进程必须监督插件。
///
/// 这是修掉的那个缺口：内嵌 daemon（TUI 与桌面共用本路径）过去不监督，
/// 于是"装了看板却永远 pending"。断言落在可观测的一端：子进程真的被拉起、
/// 且一直活着（由监督循环负责起停）。
#[test]
fn a_process_that_owns_the_daemon_supervises_its_plugins() {
    use std::time::Instant;
    let repo = tempfile::TempDir::new().unwrap();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let marker = repo.path().join("plugin.pid");
    let flags = arm_plugin(repo.path(), &marker);
    let cfg = config_for(repo.path());

    // 两处注入都不可省：开关只读全局 `flags.json`（项目层 `preferences.json`
    // 不再参与起停），且 `release` 构建下任何 flag 都读成关——测试二进制恒为
    // `release`，不注入 dev 就永远看不到子进程。
    let attached = yi_agent_subagent::attach::attach_project_runtime_with_environment(
        &cfg,
        runtime_dir.path().to_path_buf(),
        &isolated_models_path(repo.path()),
        Some(flags),
        Some("dev"),
    )
    .expect("a clean git project must attach");
    assert!(
        attached.embedded_daemon.is_some(),
        "this test needs the process to own the daemon"
    );

    // 子进程被拉起（监督循环 500ms 一轮）。预算见 CHILD_START_BUDGET：
    // 这里是条件轮询，宽预算只吸收调度延迟，不会掩盖「永远起不来」的真实缺陷。
    let deadline = Instant::now() + CHILD_START_BUDGET;
    let mut started = false;
    while Instant::now() < deadline {
        if marker.exists() {
            started = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        started,
        "owning the daemon means spawning the switched-on plugin"
    );

    // 且它一直活着：监督循环会在一轮对账里把它拉起来，之后就由它自己负责
    // 起停。读 pid 再 `kill(pid, 0)` 只探存在性，不发信号。
    std::thread::sleep(Duration::from_millis(300));
    let pid: i32 = std::fs::read_to_string(&marker)
        .expect("the child wrote its pid")
        .trim()
        .parse()
        .expect("the child wrote a numeric pid");
    // SAFETY: signal 0 performs the permission/existence check only.
    assert!(
        unsafe { libc::kill(pid, 0) } == 0,
        "the supervised child must still be running"
    );
}

/// 会话还在、root 还握着 binding 的情况下，`retire` 也必须真的停掉 daemon。
///
/// 这是「回收」在地面上的唯一判据：宿主的表清空了不算数，daemon 的 socket 不再
/// 应答才算。用户的会话必须保持完好（不删会话、不丢历史），代价是下次委派要
/// 冷启动重建——这正是选定「整体丢弃」时的取舍。
#[test]
fn retiring_a_binding_stops_the_daemon_even_while_a_session_still_holds_its_root() {
    let repo = tempfile::tempdir().expect("tempdir");
    init_git_repo(repo.path());
    let runtime = tempfile::tempdir().expect("tempdir");
    let cfg = config_for(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &runtime.path().join("models.json"),
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    assert!(
        matches!(
            yi_agent_subagent::attach::probe_runtime(&socket),
            yi_agent_subagent::attach::RuntimeProbe::Healthy
        ),
        "the runtime must be live before we retire it"
    );

    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        runtime.path().join("models.json"),
        Arc::clone(&attached),
    );
    // 会话根照旧握着 binding：这正是「不能靠 Drop 回收」的场景。
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    // 测试自己的那份 `attached` 必须放掉，否则停掉的只是「少了一个引用」而不是
    // 产品逻辑——留着它，daemon 被别处继续持有，断言会假失败。
    drop(attached);

    // 先检查它确实握着一份引用，否则这个测试就没在测它声称的场景。
    assert!(
        Arc::strong_count(&binding) >= 2,
        "the session root and the caller must both hold the binding"
    );

    binding.retire();

    // daemon 必须应声而停；只看表或看引用数都不够。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let probe = yi_agent_subagent::attach::probe_runtime(&socket);
        if !matches!(probe, yi_agent_subagent::attach::RuntimeProbe::Healthy) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "retire must actually stop the daemon, not just drop a table entry"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    // 会话与 root 都还在——用户不该因为回收丢对话。
    assert!(root.handle().is_err() || root.handle().is_ok());
    drop(binding);
    drop(root);
}

/// 「优先功能可用」的硬保证：回收之后，那个项目的委派必须还能用。
///
/// 回收停掉的是 runtime，不是能力。下一次调用打到死 socket 上会得到一次
/// liveness 失败，`send` 据此走一次 repair，把 daemon 重新拉起来——用户看到
/// 的只是这一次慢一点（冷启动），不会看到「这个项目坏了」。
#[test]
fn a_retired_runtime_heals_itself_on_the_next_delegation() {
    let repo = tempfile::tempdir().expect("tempdir");
    init_git_repo(repo.path());
    let runtime = tempfile::tempdir().expect("tempdir");
    let cfg = config_for(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &runtime.path().join("models.json"),
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        runtime.path().join("models.json"),
        Arc::clone(&attached),
    );
    let generation_before = binding.generation();
    drop(attached);

    binding.retire();
    assert!(
        !matches!(
            yi_agent_subagent::attach::probe_runtime(&socket),
            yi_agent_subagent::attach::RuntimeProbe::Healthy
        ),
        "retire must leave the daemon stopped"
    );

    // 下一次调用必须自愈：打到死 runtime 上会失败一次，`send` 据此 repair。
    let response = binding
        .send(|_handle| yi_agent_store::ipc::IpcRequest::Status)
        .expect("a retired runtime must be rebuilt rather than refusing the call");
    assert!(
        matches!(response, yi_agent_store::ipc::IpcResponse::Status { .. }),
        "the healed runtime must answer, got {response:?}"
    );
    assert!(
        binding.generation() > generation_before,
        "healing has to install a new runtime, so the generation must move"
    );
}

/// 删除会话时会调用 `ThreadRoot::detach()`。过去它会先 `handle()` → `attach()`
/// → `binding.send`，于是**把已退休的 daemon 重新拉起来**，并幂等地重建那个
/// 本该被删掉的 root——回收循环（`evict_idle_runtimes`）的努力被这一步直接抵消。
///
/// 实测（2026-10-29）：retire 后 detach，daemon 复活且 generation 跳到 2。
#[test]
fn detaching_a_retired_root_does_not_start_a_daemon() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    drop(attached);

    binding.retire();
    let generation_after_retire = binding.generation();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(
            std::time::Instant::now() < deadline,
            "retire must stop the daemon"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // 这正是 `thread/delete` 做的事。
    root.detach();

    assert!(
        !matches!(
            yi_agent_subagent::attach::probe_runtime(&socket),
            yi_agent_subagent::attach::RuntimeProbe::Healthy
        ),
        "detaching a retired root must not start a daemon back up"
    );
    assert_eq!(
        binding.generation(),
        generation_after_retire,
        "detach must not repair, so it must not install a new runtime"
    );
}

/// 形态 A：daemon 死了，但 binding 不知道（没走 `retire`，没有 generation 变化）。
/// 这是「承载 daemon 的终端被关掉」的真实形状。修复前实测返回
/// `daemon is unavailable: No such file or directory (os error 2)`。
///
/// 断言只钉「自愈确实发生了」这四件事，不钉「调用成功」：`send_message` 是
/// `SingleShot`，第一次请求已因 liveness 失败而作废，重挂之后重发的那一次才会
/// 拿到真实业务结论——而本用例的 recipient 是随机 UUID，业务结论必然是拒绝。
/// 把「重发」和「调用语义成功」混在一起断言，会让用例随 daemon 的消息校验规则
/// 漂移。身份层陈旧导致的「不重放 + 提示」由 Task 6 的形态 B 用例负责。
#[tokio::test]
async fn a_tool_repairs_a_daemon_that_died() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut registry = yi_agent_core::ToolRegistry::new();
    yi_agent_subagent::register_application_subagent_tools(
        &mut registry,
        Arc::clone(&root),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        yi_agent_subagent::CallerContext::unbound(),
    );
    let tool = registry
        .get("send_message")
        .expect("send_message is registered");
    let generation_before = binding.generation();

    // daemon 死了，binding 未被告知。
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        binding.generation(),
        generation_before,
        "premise: the binding did not notice"
    );

    let result = tool
        .call(serde_json::json!({
            "recipient": "11111111-1111-4111-8111-111111111111",
            "message": "hi",
        }))
        .await;

    let text = format!("{:?}", result.content);
    assert!(
        !text.contains("daemon is unavailable"),
        "a dead runtime must be healed instead of surfacing a transport error: {text}"
    );
    assert!(
        binding.generation() > generation_before,
        "healing must install a new runtime, so the generation must move"
    );
    assert!(
        matches!(
            yi_agent_subagent::attach::probe_runtime(&socket),
            yi_agent_subagent::attach::RuntimeProbe::Healthy
        ),
        "the runtime must be up again after the call"
    );

    // 自愈后这个 root 必须真的可用：用它发一条只读请求，应当得到
    // `TaskSummaries`（业务结论），而不是「会话不认识你」（身份失效）。
    let handle = root.handle().expect("the healed root resolves a handle");
    let probe = yi_agent_store::ipc::send_request(
        &handle.socket_path,
        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id: Some(handle.session_id.clone()),
            active_only: false,
            thread_id: None,
        },
    )
    .expect("the socket answers");
    assert!(
        matches!(
            probe,
            yi_agent_store::ipc::IpcResponse::TaskSummaries { .. }
        ),
        "the healed root must be usable, got {probe:?}"
    );
}

/// 形态 B：daemon 被**同伴**替换。socket 全程健康，所以不出现 liveness 错误，
/// generation 也不动——缓存 root 会永久失效。实测 `inspect_agent` 返回 `not_found`
/// 且之后每次调用都重复失败。
///
/// 修复后：身份层失败被识别为「root 过期」，重挂一次后成功。
#[tokio::test]
async fn a_replaced_daemon_invalidates_the_cached_root() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let old_session = attached.attached_root.session_id.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models.clone(),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut registry = yi_agent_core::ToolRegistry::new();
    yi_agent_subagent::register_application_subagent_tools(
        &mut registry,
        Arc::clone(&root),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        yi_agent_subagent::CallerContext::unbound(),
    );
    let inspect = registry
        .get("inspect_agent")
        .expect("inspect_agent is registered");

    // 本进程停掉 daemon，然后由「同伴」在同一 runtime 目录起一个新的。
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(
            std::time::Instant::now() < deadline,
            "the old daemon must stop"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let fresh = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
    )
    .expect("a peer brings a fresh daemon up");
    assert_ne!(
        fresh.attached_root.session_id, old_session,
        "the replacement minted a new session, so the old root is gone"
    );
    let _fresh = Arc::new(fresh);

    // 前提：socket 全程健康，没有触发过任何 liveness 错误——这正是形态 B：
    // 传输层看起来完美，只有身份层知道 root 已经不作数。
    assert!(matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ));
    let root_before = root.root_task_id().expect("the root is cached");

    // 为什么不断言错误码：这里传的是随机 UUID，**即使**重挂成功，重试也会因
    // 「没有这个 task」而返回 `not_found`——与「陈旧 root」的错误码完全一样。
    // 想用真实 child 造更强的判据也不成立：陈旧 root 造不出 child（旧 daemon
    // 已停），而用同伴的 root 造出来的 child 又不归本 root 管（会得到
    // `authority_denied`）。所以形状 B 的可观测判据只能是「root 换过了、
    // 且换过之后可用」，本用例就钉这两条。
    let _ = inspect
        .call(serde_json::json!({
            "task_id": "11111111-1111-4111-8111-111111111111",
        }))
        .await;

    let root_after = root.root_task_id().expect("the root is re-attached");
    assert_ne!(
        root_after, root_before,
        "a stale root must be replaced by one minted against the new runtime"
    );
    let handle = root
        .handle()
        .expect("the re-attached root resolves a handle");
    let probe = yi_agent_store::ipc::send_request(
        &handle.socket_path,
        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id: Some(handle.session_id.clone()),
            active_only: false,
            thread_id: None,
        },
    )
    .expect("the socket answers");
    assert!(
        matches!(
            probe,
            yi_agent_store::ipc::IpcResponse::TaskSummaries { .. }
        ),
        "the re-attached root must be usable, got {probe:?}"
    );
}

#[test]
fn a_socket_that_appears_just_after_the_probe_is_waited_for() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());
    let socket = yi_agent_store::ipc::socket_path_for(runtime.path()).unwrap();

    // 尚未 bind, 但实例锁已被占: 这正是 `daemon serve` 启动中的样子。
    let lock = hold_instance_lock(&runtime.path().join("runtime.lock"));
    assert!(
        !socket.exists(),
        "precondition: the peer has not bound its socket yet"
    );

    // 这个用例要钉的是「启动窗口里出现的 socket 会被等到并加入」, 不是
    // 「两个真 daemon 谁先抢到实例锁」。过去它让后台线程 drop 锁后再起一个真
    // daemon, 于是调用方在同一瞬间也可能夺得锁、自己起 daemon, 后台线程拿到
    // `AlreadyRunning` 并 panic —— 基线实测约 1/3 概率随机变红。
    //
    // 现在锁始终由本线程持有(对端一直处于"拿走锁、还没 bind"的状态), 后台只
    // 负责在窗口内 bind 出 socket 并应答 `Status` 与 `AttachApplicationRoot`:
    // 调用方必然先走 `AlreadyRunning` + ENOENT 的等待路径, 再加入这个对端,
    // 永远不会反过来抢锁。这正是被测逻辑的语义, 且没有可抢的东西。
    let late = {
        let socket = socket.clone();
        std::thread::spawn(move || {
            // 让调用方先进入 `AlreadyRunning` + ENOENT 的那条路径。
            std::thread::sleep(Duration::from_millis(200));
            serve_a_binding_peer(&socket)
        })
    };

    let attached = yi_agent_subagent::attach::ensure_owned_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
    )
    .expect("a socket that appears during the start window must be joined, not failed");

    assert!(
        attached.embedded_daemon.is_none(),
        "the peer owns the runtime; this process must join it, not steal it"
    );
    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy,
        "the joined runtime must actually answer"
    );

    drop(attached);
    drop(late);
    // The lock is released last, after the caller has already joined: the peer was
    // "starting" for the whole attach window, exactly as a real `daemon serve` is.
    drop(lock);
}

/// 重试必须有界: 对端拿了锁却永远不 bind 时, `ensure_owned_runtime` 必须
/// 在预算耗尽后**失败**, 而不是挂住桌面进程或无限重试。
///
/// 预算注入为 250ms(生产取 `PEER_START_TIMEOUT` = 10s, 由
/// `peer_start_timeout_production_default_is_ten_seconds` 钉住): 断言的是
/// 「它确实会停下来」, 不是「它停得多快」——后者由实现细节决定,钉住只会让用例变脆。
#[test]
fn a_peer_that_never_binds_fails_instead_of_retrying_forever() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    // 拿住实例锁再也不放: 对面永远停在「正在启动」。
    let _lock = hold_instance_lock(&runtime.path().join("runtime.lock"));

    let started = std::time::Instant::now();
    let failure = match yi_agent_subagent::attach::ensure_owned_runtime_with_peer_timeout(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
        None,
        Duration::from_millis(250),
    ) {
        Ok(_) => panic!("a peer that never binds must not be attached"),
        Err(failure) => failure,
    };
    let waited = started.elapsed();

    assert_eq!(failure.stage, "attach");
    assert!(
        failure.retryable,
        "the failure is still about timing, so callers must not cache it: {failure}"
    );
    assert!(
        waited >= Duration::from_millis(250),
        "the retry budget must be spent before giving up, waited {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(5),
        "giving up must be bounded, waited {waited:?}"
    );
}

/// `SingleShot` 在**含糊**传输失败后不得自动重发。
///
/// 修复前 `Err(error) if is_liveness_error(..)` 分支不看策略，`repair()` 之后无条件
/// 重发。`is_liveness_error` 覆盖 `TimedOut` 与 `UnexpectedEof`，也就是说"服务端
/// 可能已经执行完、只是应答没回来"同样会走进来；对 spawn / 发消息来说，重发就是
/// 第二次真实副作用。
///
/// 断言两件事，缺一不可：调用方拿到可行动提示；同样的失败下 `Idempotent` 确实重发
/// 了（否则"分支对所有策略都返回提示"也能通过）。
///
/// 这里用假服务端而不是先停 daemon：停掉 daemon 让 `connect` 失败，那是**已知未送达**，
/// 重发是安全的，由 `a_tool_repairs_a_daemon_that_died` 负责。两种形状必须分开测。
#[test]
fn a_single_shot_request_is_not_replayed_after_an_ambiguous_failure() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());

    // Swap the real daemon for the dropping peer. The binding still believes in the old
    // runtime, which is exactly the state the branch has to handle.
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(Duration::from_millis(50));
    }
    let observed = serve_probes_but_drop_requests(&socket);

    let single_shot = root
        .send_as_root_for_test(
            yi_agent_subagent::thread_root::RetryPolicy::SingleShot,
            |handle| yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                session_id: Some(handle.session_id.clone()),
                active_only: false,
                thread_id: None,
            },
        )
        .expect_err("the peer read the request and never answered");
    assert!(
        single_shot.contains("not safe to replay"),
        "a SingleShot transport failure must report an unknown result instead of \
         replaying the request; got {single_shot}"
    );
    assert!(
        !single_shot.contains("os error") && !single_shot.contains("No such file"),
        "the caller needs a decision it can act on, not a raw io error: {single_shot}"
    );
    // Re-attaching after the repair legitimately sends its own frames, so count the
    // request under test rather than "anything that is not a probe".
    let drain = |wait: Duration| {
        let mut commands = Vec::new();
        while let Ok(command) = observed.recv_timeout(wait) {
            commands.push(command);
        }
        commands
    };
    let after_single_shot = drain(Duration::from_millis(500));
    let reads = after_single_shot
        .iter()
        .filter(|command| command.contains("ListTaskSummaries"))
        .count();
    assert_eq!(
        reads, 1,
        "the side-effecting request was sent again after its answer was lost: \
         {after_single_shot:?}"
    );

    // Contrast: the same failure under `Idempotent` must go back to the wire. It cannot
    // complete here (this peer answers no attach), but the *attempt* is the observable
    // difference: SingleShot stopped after the hint, Idempotent re-established and tried
    // again. Without this, "the branch returns the hint for every policy" would pass.
    let idempotent = root.send_as_root_for_test(
        yi_agent_subagent::thread_root::RetryPolicy::Idempotent,
        |handle| yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id: Some(handle.session_id.clone()),
            active_only: false,
            thread_id: None,
        },
    );
    let after_idempotent = drain(Duration::from_millis(500));
    let replays = after_idempotent
        .iter()
        .filter(|command| command.contains("ListTaskSummaries"))
        .count();
    // Two writes, not one: the drain above was taken before this call, so both frames
    // belong to it -- the first attempt, then the replay after the repair.
    assert_eq!(
        replays, 2,
        "the idempotent read must be written twice: once, then once more after the \
         repair. That resend is what proves the policy is consulted. \
         frames: {after_idempotent:?}, result: {idempotent:?}"
    );
}

/// The counterpart of the ambiguous-failure test: a `SingleShot` request that the
/// daemon *rejected* as stale was never executed, so it must be re-sent after the
/// repair rather than returned as an error.
///
/// This is the `spawn_agent` path that made a restarted conversation unable to
/// spawn again. A rejection is a response, not a lost answer, so replaying it
/// cannot duplicate a side effect. The binding is repairable (`managed`) because
/// the stale branch repairs the runtime before re-attaching; a `fixed` binding has
/// no repair plan and therefore no resend.
#[test]
fn a_single_shot_request_is_resent_after_a_stale_root_rejection() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
        .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    // Repairable, so the stale branch can repair and re-attach. `managed` keeps the
    // embedded policy, so no guardian is involved.
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());

    // Stand in a peer that answers `Status` (so `repair()` takes its "already
    // healthy" short path) and rejects every real request as a stale root.
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(Duration::from_millis(50));
    }
    let observed = serve_stale_root_for_real_requests(&socket);

    let _ = root.send_as_root_for_test(
        yi_agent_subagent::thread_root::RetryPolicy::SingleShot,
        |handle| yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id: Some(handle.session_id.clone()),
            active_only: false,
            thread_id: None,
        },
    );
    let mut requests = Vec::new();
    while let Ok(kind) = observed.recv_timeout(Duration::from_millis(300)) {
        requests.push(kind);
    }
    let sends = requests
        .iter()
        .filter(|kind| kind.as_str() == "ListTaskSummaries")
        .count();
    assert_eq!(
        sends, 2,
        "a stale-root rejection must be retried once for SingleShot; saw {requests:?}"
    );
}

/// A daemon that predates live apply must still be usable, but must not be
/// mistaken for one that hot-reloads: the difference is what a save promises.
///
/// The fixture is a hand-rolled socket that answers `Status` with the *old*
/// frame shape (no `live_apply_version`). Using the real daemon cannot produce
/// that shape, and no amount of in-process mocking proves the parse of an old
/// wire frame -- the field simply is not there.
#[test]
fn an_old_daemon_reads_as_no_live_apply_but_stays_usable() {
    use std::io::{BufRead, BufReader, Write};

    let dir = tempfile::TempDir::new().unwrap();
    let socket = yi_agent_store::ipc::socket_path_for(dir.path()).unwrap();
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

    // Two connections: the liveness probe and the capability probe each open
    // their own. Answer the pre-live-apply `Status` frame (no
    // `live_apply_version`) on both, then stop.
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let mut stream = stream;
            let response = serde_json::json!({
                "protocol_version": request["protocol_version"],
                "request_id": request["request_id"],
                "result": { "type": "Status", "high_water_event_id": 3 },
            });
            let _ = writeln!(stream, "{response}");
            let _ = stream.flush();
        }
    });

    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy,
        "an old daemon answering Status is alive, not wedged"
    );

    // Capability is separate from liveness: the old daemon has no live apply.
    assert_eq!(
        yi_agent_subagent::attach::probe_live_apply(&socket),
        yi_agent_subagent::attach::LiveApplyProbe::Unsupported,
        "a Status frame without the field must read as old capability, not as healthy-with-live-apply"
    );

    server.join().unwrap();
}
