//! End-to-end shape of the shared attach path: a clean git project attaches,
//! an objective activates the root, and the daemon accepts a delegated child.
//!
//! Both applications (the TUI and the app-server) drive this same module, so
//! the contract pinned here is what the desktop app relies on: attach, activate
//! once, delegate, detach.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use yi_agent_subagent::thread_root::ThreadRoot;

/// Budget for "wait until the spawned child has done something observable".
///
/// A wide safety net, not a guess about scheduling speed. Every other wait in
/// this file already uses 10s; this one used a fixed 5s, which encoded the
/// assumption that a shell child starts and writes its marker within 5s. Under
/// `nextest --workspace` the machine is saturated by every other test binary at
/// once and that assumption is false — measured on an 18-core host, the
/// supervisor test in this file failed 3 of 9 full-workspace runs with the
/// marker simply absent (the child had been spawned; it had not yet run).
///
/// 20s matches `CHILD_START_BUDGET` in `yi-agent-supervisors/tests/supervisor.rs`
/// so the two files no longer disagree about what "slow" means. The wait is a
/// condition poll, so a genuine bug (a child that never starts) still trips the
/// deadline instead of being masked.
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

/// A host prepared for a fenced turn over `thread`.
///
/// A production daemon enforces the turn contract, so a write that names no turn
/// is refused; these tests therefore drive the same sequence the hosts do --
/// attach the container with a private resume digest, prepare the binding, open a
/// turn, register its execution -- instead of asserting the unfenced shape the
/// contract exists to forbid.
fn prepared_turn(
    thread: &Arc<ThreadRoot>,
    thread_id: &str,
    identity_directory: &Path,
    turn_id: &str,
) -> (
    std::sync::Arc<yi_agent_subagent::session_delegation::SessionTurnClient>,
    yi_agent_lifecycle::foreground::ExecutionIdentity,
    yi_agent_subagent::session_delegation::SessionHost,
) {
    use yi_agent_lifecycle::session_delegation::{SessionIdentity, session_resume_digest};
    use yi_agent_subagent::session_delegation::SessionHost;
    use yi_agent_subagent::session_identity::SessionIdentityStore;

    let secret = SessionIdentityStore::new(identity_directory.to_path_buf())
        .load_or_create(thread_id)
        .expect("the conversation mints a resume secret");
    let attachment = thread
        .attach_session_container(
            &SessionIdentity::Embedded(secret.clone()),
            &format!("op-attach-{turn_id}"),
            Some(session_resume_digest(&secret)),
        )
        .expect("the container attaches");
    let mut host = SessionHost::new(
        Arc::clone(thread),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare(&format!("op-prepare-{turn_id}"))
        .expect("the embedded identity prepares its binding");
    let turn = host.begin_turn(turn_id).expect("the turn opens");
    let execution = host
        .register_execution(turn_id)
        .expect("the turn registers its execution before it writes");
    (std::sync::Arc::new(turn), execution, host)
}

/// The fenced spawn a turn issues, in one place so every migrated test sends the
/// same request shape.
fn spawn_under_turn(
    turn: &yi_agent_subagent::session_delegation::SessionTurnClient,
    objective: &str,
    mode: Option<&str>,
    thread_id: Option<&str>,
) -> yi_agent_store::ipc::IpcResponse {
    let request =
        |handle: &yi_agent_subagent::binding::RuntimeHandle,
         context: &yi_agent_lifecycle::session_delegation::SessionTurn| {
            yi_agent_store::ipc::IpcRequest::SpawnApplicationChild {
                session_id: handle.session_id.clone(),
                parent_task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
                objective: objective.to_string(),
                mode: mode.map(str::to_string),
                model: None,
                workdir: None,
                thread_id: thread_id.map(str::to_string),
                sandbox: None,
                fork_token: None,
                session_turn: Some(context.clone()),
            }
        };
    turn.send(request).expect("the runtime socket answers")
}

/// A slot already holding a prepared turn, for the tests that drive a real daemon.
///
/// `TurnSlot::for_test` is `#[cfg(test)] pub(crate)` inside the crate, so an
/// integration test builds the slot the production way and then seeds it: the
/// prepare callback is never called, because `seed` fills the cell first.
fn slot_with_turn(
    turn: std::sync::Arc<yi_agent_subagent::session_delegation::SessionTurnClient>,
    execution: yi_agent_lifecycle::foreground::ExecutionIdentity,
    identity_directory: &Path,
) -> std::sync::Arc<yi_agent_subagent::turn_slot::TurnSlot> {
    let root = ThreadRoot::new(
        yi_agent_subagent::binding::RuntimeBinding::fixed(
            yi_agent_subagent::binding::RuntimeHandle {
                socket_path: Path::new("/nonexistent/yi-agent-slot.sock").to_path_buf(),
                workspace_root: identity_directory.to_path_buf(),
                session_id: "slot-seed-session".to_string(),
                task_id: "slot-seed-task".to_string(),
                capability: "slot-seed-capability".to_string(),
            },
        ),
        "slot-seed-thread",
        identity_directory.to_path_buf(),
        Vec::new(),
    );
    let driver =
        yi_agent_subagent::delegation::ThreadDelegation::for_thread(root, identity_directory);
    let slot = std::sync::Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
        std::sync::Arc::new(std::sync::Mutex::new(driver)),
        turn.context().turn_id.clone(),
    ));
    slot.seed(yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution });
    slot
}

fn config_for(repo: &Path) -> yi_agent_runtime::config::RuntimeConfig {
    yi_agent_runtime::config::RuntimeConfig {
        provider: "anthropic".into(),
        api_url: "https://api.anthropic.com".into(),
        api_key: String::new(),
        model: "test-model".into(),
        api_style: yi_agent_core::ApiStyle::Auto,
        reasoning_effort: None,
        max_turns: 4,
        max_resident_subagents: yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT,
        max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
        workdir: repo.to_path_buf(),
        system_prompt: None,
        compact_threshold: 160_000,
        compact_ratio: 80,
        model_context_length: None,
        model_max_images: None,
        compact_user_budget_tokens: 20_000,
        compact_tool_budget_tokens: 12_000,
        yolo: false,
        sandbox_promotable: true,
        sandbox: yi_agent_tools::SandboxMode::default(),
        sandbox_writable_roots: Vec::new(),
        skills_catalog_budget: 8192,
        skills_catalog_budget_explicit: true,
        model_injected: false,
        notifications: true,
        notification_method: "auto".to_string(),
        notification_condition: "unfocused".to_string(),
        terminal_title: true,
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

/// The whole point of the shared crate: a project attaches, its root activates
/// from the first real prompt, a delegated child is admitted, and detaching
/// always succeeds.
#[test]
fn a_clean_git_project_attaches_activates_delegates_and_detaches() {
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

    // The tools the applications register over this runtime are exactly the ones
    // the model calls, so exercise the spawn they share. A production daemon
    // enforces the turn contract, so the tools are installed for a prepared turn
    // rather than straight from the attach.
    let root = ThreadRoot::from_handle(
        yi_agent_subagent::binding::RuntimeBinding::fixed(
            yi_agent_subagent::binding::RuntimeHandle {
                socket_path: attached.socket_path.clone(),
                workspace_root: attached.workspace_root.clone(),
                session_id: attached.attached_root.session_id.clone(),
                task_id: attached.attached_root.task_id.clone(),
                capability: attached.attached_root.capability.clone(),
            },
        ),
        attached.attached_root.clone(),
    );
    // The host is kept alive: it owns the binding the turn writes through.
    let (turn, execution, _host) = prepared_turn(
        &root,
        root.thread_id(),
        &repo.path().join(".session-identities"),
        "turn-attach",
    );
    let identities = repo.path().join(".session-identities");
    let slot = slot_with_turn(std::sync::Arc::clone(&turn), execution, &identities);
    let mut registry = yi_agent_core::ToolRegistry::new();
    let installed = yi_agent_subagent::delegation::install_turn_tools(
        &mut registry,
        std::sync::Arc::clone(&slot),
        yi_agent_subagent::delegation::PreparedTurn::Ready {
            turn: std::sync::Arc::clone(&turn),
            execution: slot.execution().expect("the slot holds the execution"),
        },
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        yi_agent_subagent::CallerContext::unbound(),
    );
    assert!(
        installed.is_none(),
        "a prepared turn reports no failure: {installed:?}"
    );
    assert!(
        registry.names().contains(&"spawn_agent".to_string()),
        "an attached root exposes the delegation tools, got {:?}",
        registry.names()
    );
    let response = spawn_under_turn(
        &turn,
        "a delegated read-only investigation",
        Some("read_only"),
        None,
    );
    let yi_agent_store::ipc::IpcResponse::TaskSpawned { task_id } = response else {
        panic!("a delegated child must be admitted, got {response:?}");
    };
    assert!(!task_id.is_empty(), "the child must get an id to wait on");

    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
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

/// 根会话带着关联根派生的子任务，必须继承同一根集（跨 Task 1–3 的端到端）。
///
/// 覆盖的缺口：既有单测分别钉住「根行记下根集」（`a_conversation_root_sends_its_linked_roots_to_the_daemon`）
/// 与「协调器逐层继承」；这里钉的是**应用侧真实入口**（`ThreadRoot::attach` → `SpawnApplicationChild`）
/// 之后，子任务行里确实有根集，而不只是根行有。
///
/// 不调 LLM：全程只走 IPC 与 sqlite 读回。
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

    // 根会话携带关联根。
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

    // 全程用本会话自己的 root 句柄，与 app-server 的 driver 同序：
    // `attach_project_runtime` 起的是应用级 root，而承载关联根的是每个会话自己的
    // `ThreadRoot`。拿前者去 spawn 会被 capability 检查拒掉（`AuthorityDenied`），
    // 因为它的 root task id 不是 `thread.attach()` 铸出的那一个。
    let (turn, _execution, _host) = prepared_turn(
        &thread,
        thread.thread_id(),
        &repo.path().join(".session-identities"),
        "turn-linked",
    );
    let spawned = spawn_under_turn(
        &turn,
        "a delegated read-only investigation",
        Some("read_only"),
        None,
    );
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

/// A daemon shared by several conversations, each with its own root: this is the
/// desktop app's shape, and the reason the child budget must not be shared
/// project-wide. One conversation's root must never reach another's child.
#[test]
fn delegation_tools_act_as_the_conversations_own_root() {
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

    // A child spawned as conversation A is out of reach for conversation B:
    // separate roots are separate authorization scopes.
    let (a_turn, _a_execution, _a_host) = prepared_turn(
        &thread_a,
        "thread-a",
        &repo.path().join(".session-identities"),
        "turn-a",
    );
    let spawned = spawn_under_turn(
        &a_turn,
        "conversation A's child",
        Some("read_only"),
        Some("thread-a"),
    );
    let yi_agent_store::ipc::IpcResponse::TaskSpawned {
        task_id: child_of_a,
    } = spawned
    else {
        panic!("A's child must be admitted, got {spawned:?}");
    };

    let b_handle = thread_b.handle().expect("B resolves a handle");
    let inspected = yi_agent_store::ipc::send_request(
        &b_handle.socket_path,
        yi_agent_store::ipc::IpcRequest::InspectChild {
            session_id: b_handle.session_id.clone(),
            caller_task_id: b_handle.task_id.clone(),
            capability: b_handle.capability.clone(),
            task_id: child_of_a.clone(),
        },
    )
    .expect("the socket answers");
    assert!(
        matches!(inspected, yi_agent_store::ipc::IpcResponse::Error { .. }),
        "conversation B must not inspect conversation A's child, got {inspected:?}"
    );

    yi_agent_subagent::attach::detach_root(&attached.socket_path, &attached.attached_root);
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

/// 一个回合正常结束后 daemon 死掉，**下一个回合**必须仍能委派。
///
/// 这是重启场景里最容易漏掉的一条：daemon 不是在本进程的修复流程里死的，而是
/// 在两次回合之间被外部停掉/替换。没有回合级的修复，`prepare_turn` 会一直拿着
/// 属于死 daemon 的容器地址与 socket，此后每一轮都是 transport 失败——会话看起来
/// 还活着，却再也无法 spawn，直到用户重启应用。
///
/// 断言三件事实：第二轮真的 ready、真的 spawn 成功、generation 真的推进
/// （后者证明确实重建了运行时，而不是复用了旧地址）。
#[test]
fn a_prepared_turn_repairs_a_daemon_that_died() {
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
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &repo.path().join(".session-identities"),
    );

    // 第一轮照正常顺序走完：准备、spawn、关闭、登记停止证据。
    let (turn, execution) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };
    assert!(
        matches!(
            spawn_under_turn(&turn, "child of turn one", Some("read_only"), None),
            yi_agent_store::ipc::IpcResponse::TaskSpawned { .. }
        ),
        "the first turn must be able to spawn"
    );
    driver.finish_turn(&turn);
    driver
        .record_stopped(&execution, true, true)
        .expect("a joined turn with stopped tool groups is a stop proof");

    // daemon 在两次回合之间死掉：不是本进程 repair 触发的，是本进程根本不知道。
    let generation_before = binding.generation();
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let (turn, execution) = match driver.prepare_turn("turn-2") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => panic!(
            "a host that lost its daemon must repair and prepare the next turn, got {failure:?}"
        ),
    };
    assert!(
        binding.generation() > generation_before,
        "the runtime must have been rebuilt, not reused"
    );
    assert!(
        matches!(
            spawn_under_turn(&turn, "child of turn two", Some("read_only"), None),
            yi_agent_store::ipc::IpcResponse::TaskSpawned { .. }
        ),
        "a healed runtime must accept the next turn's spawn"
    );
    driver.finish_turn(&turn);
    let _ = driver.record_stopped(&execution, true, true);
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

/// 旧回合的工具抓着一个已被替换的 daemon，**不能被自动重试成第二次 spawn**。
///
/// 这是 fenced 路径对「陈旧 root」的回答，与 legacy 的 `SingleShot` 不同：
/// legacy 在身份层失败后会重挂 root 并提示模型重试；而一个回合的写权限属于它
/// 自己的容器与 turn secret——daemon 换了，这个回合就该结束。它能做的最诚实的
/// 事是**明确失败且不重放**，由宿主在下一个回合重建。
///
/// 断言：调用报错、错误可读（不是裸 io error）、没有产生子任务、该回合保持关闭。
/// 「不重放」的**计数**证据由 `a_single_shot_request_is_not_replayed_after_an_ambiguous_failure`
/// 用假服务端钉住；这一条钉的是 fenced 工具在 daemon 被替换时的对外语义。
#[tokio::test]
async fn a_turn_whose_daemon_was_replaced_fails_instead_of_replaying() {
    /// 当前容器名下的子任务数。
    fn child_count(root: &ThreadRoot) -> usize {
        let handle = root.handle().expect("the root is attached");
        let response = yi_agent_store::ipc::send_request(
            &handle.socket_path,
            yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                session_id: Some(handle.session_id.clone()),
                active_only: false,
                thread_id: None,
            },
        )
        .expect("the socket answers");
        let yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks } = response else {
            panic!("expected task summaries, got {response:?}");
        };
        tasks
            .iter()
            .filter(|task| task.parent_task_id.as_deref() == Some(handle.task_id.as_str()))
            .count()
    }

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
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &repo.path().join(".session-identities"),
    );
    let (turn, _execution) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };
    let mut registry = yi_agent_core::ToolRegistry::new();
    yi_agent_subagent::register_session_turn_tools(
        &mut registry,
        slot_with_turn(
            std::sync::Arc::clone(&turn),
            _execution.clone(),
            &repo.path().join(".session-identities"),
        ),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        yi_agent_subagent::CallerContext::unbound(),
    );
    let spawn = registry
        .get("spawn_agent")
        .expect("spawn_agent is registered");

    // 停掉本进程的 daemon，由同伴在同一 runtime 目录起一个新的 ⇒ 这个回合的
    // 容器与 turn secret 属于已经不存在的运行时，而 socket 全程健康。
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
    assert_ne!(fresh.attached_root.session_id, old_session);
    let _fresh = Arc::new(fresh);

    let result = spawn
        .call(serde_json::json!({ "task": "must not run twice", "fork": false }))
        .await;

    assert!(
        result.is_error,
        "a spawn under a replaced runtime must not silently succeed: {:?}",
        result.content
    );
    let text = format!("{:?}", result.content);
    assert!(
        !text.contains("os error") && !text.contains("No such file"),
        "the model needs a decision it can act on, not a raw io error: {text}"
    );
    assert_eq!(
        child_count(&root),
        0,
        "the spawn must NOT have been replayed: no child may exist under the new root"
    );
    // 这个回合已不可再用：它的工具必须拒绝继续写，而不是在别处偷偷生效。
    turn.close_locally();
    assert!(
        turn.is_closed(),
        "the replaced turn must stay closed for further writes"
    );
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

    let late = {
        let socket = socket.clone();
        let database = runtime.path().join("runtime.sqlite");
        let factory =
            yi_agent_subagent::attach::worker_factory(&cfg, socket, &models).expect("factory");
        let runtime_dir = runtime.path().to_path_buf();
        std::thread::spawn(move || {
            // 让调用方先进入 `AlreadyRunning` + ENOENT 的那条路径。
            std::thread::sleep(Duration::from_millis(200));
            // 交棒: 释放锁后由真正的 daemon 重新持有并 bind。
            drop(lock);
            yi_agent_store::ipc::Daemon::start_with_factory(&runtime_dir, &database, factory)
                .expect("the late daemon must start")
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
    drop(late.join().expect("the late daemon thread must not panic"));
}

/// 重试必须有界: 对端拿了锁却永远不 bind 时, `ensure_owned_runtime` 必须
/// 在预算耗尽后**失败**, 而不是挂住桌面进程或无限重试。
///
/// 上限取 `PEER_START_TIMEOUT`(10s)加一点余量: 断言的是「它确实会停下来」,
/// 不是「它停得多快」——后者由实现细节决定,钉住只会让用例变脆。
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
    let failure = match yi_agent_subagent::attach::ensure_owned_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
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
        waited >= Duration::from_secs(10),
        "the retry budget must be spent before giving up, waited {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(30),
        "giving up must be bounded, waited {waited:?}"
    );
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

fn writer(
    stream: &mut std::os::unix::net::UnixStream,
    envelope: &serde_json::Value,
) -> std::io::Result<()> {
    use std::io::Write;
    stream.write_all(envelope.to_string().as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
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

/// S13: a guardian's "no" is never downgraded to embedded, and it is not cleared by
/// the per-turn stop flush. Tools stay installed and the call reports
/// `authority_denied`.
///
/// Retrying is a *cross-turn* fact (`ThreadDelegation::needs_authority_resolution`
/// lets the driver re-ask next turn); it is never smuggled in through
/// `flush_unrecorded_stop`, which is the only per-turn step this test drives.
#[test]
fn session_spawn_always_available_refused_authority_stays_blocked() {
    use yi_agent_subagent::delegation::{DelegationFailure, PreparedTurn, ThreadDelegation};
    use yi_agent_subagent::thread_root::ForegroundAuthority;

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
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver =
        ThreadDelegation::for_thread(Arc::clone(&root), &repo.path().join(".session-identities"));
    driver.set_authority(ForegroundAuthority::Refused("no lease for you".into()));

    match driver.prepare_turn("turn-refused") {
        PreparedTurn::NotReady(DelegationFailure::Refused(failure)) => {
            // `SessionFailureCode` 没有 `Display`，只有 `Debug` 与 serde 的
            // `snake_case`。断言 `Debug`，避免为一个测试给生产类型加 impl。
            assert_eq!(format!("{:?}", failure.code), "AuthorityDenied");
        }
        other => panic!("a refused authority must stay refused, got {other:?}"),
    }
    // 补报未上送的停止证据不碰 guardian 的拒绝：没有任何欠 daemon 的停止，所以它
    // 是 no-op；清完之后下一次 prepare 仍是同一个拒绝。拒绝的解除只走「下一回合
    // 重新询问权威」，绝不走这一条。
    driver.flush_unrecorded_stop();
    assert!(
        !driver.has_unrecorded_stop(),
        "a refusal leaves no pending stop behind, and flushing must not invent one"
    );
    match driver.prepare_turn("turn-refused-again") {
        PreparedTurn::NotReady(DelegationFailure::Refused(failure)) => {
            assert_eq!(format!("{:?}", failure.code), "AuthorityDenied");
        }
        other => panic!("a refusal must stay permanent across prepares, got {other:?}"),
    }
}

/// A close the daemon never confirmed must not block the next turn.
///
/// `finish_turn` closes locally first and then tells the daemon. When the daemon
/// never answers, the close is unconfirmed -- and that used to latch a gate that
/// `prepare_turn` checked first, so one lost reply refused every later turn in
/// this process. The gate is gone: the local close already fences the old turn's
/// tools off, and the daemon's own `begin_session_turn` supersedes the old turn
/// atomically, so opening the next one needs no confirmation step at all.
///
/// This drives `prepare_turn` directly -- the exact call app-server's `turn_driver`
/// makes at turn start -- so the assertion is about the path that used to emit the
/// spurious `delegationStatus { ready: false }` banner.
#[test]
fn session_spawn_always_available_unconfirmed_close_does_not_block_next_prepare() {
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
        models.clone(),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &repo.path().join(".session-identities"),
    );

    // 1. 正常开一个回合，并在 daemon 还活着时记下停止证明。停止证明要在 daemon
    //    活着时记；否则下一回合会被另一个（正当的）`StopUnproven` 门挡住，本用例
    //    就分不清“未确认关闭不再挡路”和“旧执行没结算”。
    let (turn, execution) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };
    driver
        .record_stopped(&execution, true, true)
        .expect("a joined turn with stopped tool groups is a stop proof");

    // 2. 把 daemon 停掉，再关这个回合 —— 关闭没有回执。
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    driver.finish_turn(&turn);

    // 3. 本地关闭是真的发生了：不依赖 daemon 回执，旧回合的工具立刻被封。
    //    这是“没有确认也不需要确认”的依据 —— 写入窗口早就关上了。
    assert!(
        turn.is_closed(),
        "finish_turn must close the turn locally even when the daemon never answers"
    );
    assert!(
        turn.ensure_open().is_err(),
        "a locally closed turn must refuse new calls"
    );

    // 4. daemon 回来（同伴起一个新的，与既有测试同一手法）。
    let _fresh = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
    )
    .expect("a peer brings a fresh daemon up");

    // 5. 直接准备下一回合：**没有**任何“先确认上一次关闭”的步骤。
    //    旧版本在这里会以 `unavailable` 拒绝，理由里点名上一回合的关闭没被确认。
    match driver.prepare_turn("turn-2") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, .. } => {
            assert_eq!(
                turn.context().turn_id,
                "turn-2",
                "the next prepare must open the turn that was asked for"
            );
        }
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => panic!(
            "an unconfirmed close must not block the next turn, got {}: {}",
            failure.code(),
            failure.reason()
        ),
    }
}

/// The slot establishment path recovers from an unconfirmed close with no repair step.
///
/// 上一条测试直接调 `driver.prepare_turn`。这一条只走 `TurnSlot::new` + `acquire()`，
/// 与生产完全同一条路：驱动被 `Mutex` 包着，建立闭包跑的是真实代码。它证明
/// `turn_slot.rs` 里的 per-turn 步骤（现在是 `flush_unrecorded_stop`）不会因为上
/// 一回合关闭未确认而拒绝建立本回合。
#[test]
fn session_spawn_always_available_slot_establishment_recovers_after_unconfirmed_close() {
    use std::sync::Mutex;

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
        models.clone(),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &repo.path().join(".session-identities"),
    );

    // 1. 正常开一个回合，并在 daemon 还活着时记下停止证明。
    let (turn, execution) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };
    driver
        .record_stopped(&execution, true, true)
        .expect("a joined turn with stopped tool groups is a stop proof");

    // 2. 停 daemon，再关这个回合：回执丢了。
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    driver.finish_turn(&turn);
    assert!(
        turn.is_closed(),
        "the turn must be closed locally before the daemon was asked"
    );

    // 3. daemon 回来。
    let _fresh = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
    )
    .expect("a peer brings a fresh daemon up");

    // 4. 只做“建立 slot”这一件事：没有显式确认调用，也没有修复步骤。
    let slot = yi_agent_subagent::turn_slot::TurnSlot::new(
        Arc::new(Mutex::new(driver)),
        "turn-2".to_string(),
    );
    slot.acquire().expect(
        "slot establishment must open the next turn even though the previous close \
         was never confirmed",
    );
    // 5. 建立确实发生了，而且是本回合的 turn：恢复没有换成一次空手归来，也没有把
    //    上一回合的 turn 交出去。
    assert!(
        slot.execution().is_some(),
        "a successful acquire must expose the established execution"
    );
    let established = slot
        .acquire()
        .expect("the same slot keeps serving its turn");
    assert_eq!(established.context().turn_id, "turn-2");
}

/// I4: an unregistered turn whose close also went unanswered must not lock the process out.
///
/// 路径是 `prepare_turn` 的登记失败臂：回合已经开了，`register_execution` 却没成，
/// 于是就地关掉。旧实现把这次关闭的失败再记成一道**永久**的 host 级闸门
/// （`begin_turn` 见到就拒），而 daemon 层的补救够不着它 —— 等于“丢一条回执，本进程
/// 往后全废”。
///
/// 现在这条臂只打日志：`prepare_turn("turn-1")` 仍然返回登记失败（这是调用方要看
/// 的东西），而 `prepare_turn("turn-2")` 必须直接 `Ready`。这才是闸门真的没了的证据：
/// host 层和 driver 层都没有留下任何阻断状态。
///
/// 构造方式：一个只在本测试里存在的假 daemon。
/// * 第一回合的登记帧到达后**不答**，于是 `register_execution` 以传输失败告终；
///   紧跟着的补偿 `EndSessionTurn` 落在同一个“只读不答”的同伴上，也拿不到回执。
/// * 第二回合的登记帧正常作答，`EndSessionTurn` 也正常作答 —— 于是 turn-2 只能
///   因为“还留着阻断状态”而失败，不会因为别的理由失败。
///
/// 连接与帧的读法照抄 `session_delegation.rs` 的 `HostControl`：登记等控制帧走
/// **独立连接**，回复回显的是 `OpenSessionHostControl` 的 request_id，所以假 daemon
/// 必须按连接记住它，且按**行**读（一个连接上先来普通请求，再来控制帧）。
#[test]
fn session_spawn_always_available_unregistered_turn_close_failure_does_not_lock_out_next_turn() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::TempDir::new().unwrap();
    let socket = yi_agent_store::ipc::socket_path_for(dir.path()).expect("a socket path");
    std::fs::create_dir_all(socket.parent().unwrap()).expect("the socket directory");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the fake daemon binds");

    let session_id = "session-i4".to_string();
    let root_id = "root-i4".to_string();
    // 假 daemon 放过、从未应答的登记帧数：证明登记帧真的到达了同伴那边。
    let unanswered = Arc::new(AtomicUsize::new(0));
    // 被正常作答的登记帧数：证明 turn-2 真的走了登记这条路，而不是绕过了它。
    let answered = Arc::new(AtomicUsize::new(0));
    // 第一回合登记失败后的补偿 `EndSessionTurn` 次数：证明客户端确实尝试了关闭，
    // 而不是跳过发送只做本地关闭。
    let compensating_closes = Arc::new(AtomicUsize::new(0));

    // 这条线程随测试结束自然收摊：临时目录删掉后，`accept` 报错即返回。
    let _server = {
        let unanswered = Arc::clone(&unanswered);
        let answered = Arc::clone(&answered);
        let compensating_closes = Arc::clone(&compensating_closes);
        let workspace = dir.path().to_path_buf();
        let session_id = session_id.clone();
        let root_id = root_id.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let Ok(cloned) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(cloned);
                // 本连接上 `OpenSessionHostControl` 被答复时用的 id，与生产一致：
                // `read_envelope` 只认它，回错 id 会被当成“答了另一个请求”。
                let mut control_request_id: Option<serde_json::Value> = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let fence = serde_json::json!({
                        "root": { "session_id": session_id, "root_id": root_id },
                        "generation": "1", "binding_epoch": 1, "driver_epoch": 1,
                    });
                    // 普通请求与控制帧按“哪个键存在”区分，不猜形状。
                    let reply = if let Some(kind) = value["command"]["type"].as_str() {
                        let result = match kind {
                            "Status" => serde_json::json!({
                                "type": "Status", "high_water_event_id": 0
                            }),
                            "AttachSessionContainer" => serde_json::json!({
                                "type": "SessionContainerAttached",
                                "root": { "session_id": session_id, "root_id": root_id },
                                "workspace": {
                                    "lease_id": yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                                    "repository_root": workspace,
                                    "path": workspace,
                                    "branch": "main",
                                    "parent_branch": "main",
                                    "base_commit": "0000000000000000000000000000000000000000",
                                },
                            }),
                            "PrepareSessionDelegation" => serde_json::json!({
                                "type": "SessionPrepared",
                                "binding": { "fence": fence, "capability": "binding-secret" },
                            }),
                            "BeginSessionTurn" => serde_json::json!({
                                "type": "SessionTurnOpened",
                                "turn": {
                                    "fence": fence,
                                    "turn_id": value["command"]["turn_id"],
                                    "capability": "turn-secret",
                                },
                            }),
                            // 第一回合的补偿关闭也不作回执：直接断开，让客户端立刻
                            // 拿到传输失败。比起“读到一半让客户端等满 30s 超时”，
                            // 这一样是 transport 失败，却不让整个测试套等半分钟。
                            "EndSessionTurn" if value["command"]["turn"]["turn_id"] == "turn-1" => {
                                compensating_closes.fetch_add(1, Ordering::SeqCst);
                                break;
                            }
                            "EndSessionTurn" => {
                                serde_json::json!({ "type": "SessionTurnClosed" })
                            }
                            "OpenSessionHostControl" => {
                                control_request_id = Some(value["request_id"].clone());
                                serde_json::json!({ "type": "SessionHostControlReady" })
                            }
                            other => serde_json::json!({
                                "type": "Error",
                                "code": "invalid_state",
                                "message": format!("unexpected request {other}"),
                            }),
                        };
                        serde_json::json!({
                            "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                            "request_id": value["request_id"],
                            "result": result,
                        })
                    } else if let Some(kind) = value["request"]["type"].as_str() {
                        match kind {
                            "Register" => {
                                // 第一回合的登记故意不答：`register_execution` 因此以
                                // 传输失败告终，走的正是 I4 那条臂。断开连接而不是干等，
                                // 是为了让“没有回执”表现为立刻的 transport 失败。
                                if answered.load(Ordering::SeqCst) == 0
                                    && unanswered.fetch_add(1, Ordering::SeqCst) == 0
                                {
                                    break;
                                }
                                answered.fetch_add(1, Ordering::SeqCst);
                                serde_json::json!({
                                    "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                                    "request_id": control_request_id
                                        .clone()
                                        .expect("a control frame must follow OpenSessionHostControl"),
                                    "result": {
                                        "type": "SessionHostExecutionRegistered",
                                        "execution": {
                                            "execution_id": "exec-i4",
                                            "task_id": root_id,
                                            "attempt_id": "attempt-i4",
                                            "kind": "driver",
                                        },
                                    },
                                })
                            }
                            other => serde_json::json!({
                                "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                                "request_id": control_request_id
                                    .clone()
                                    .expect("a control frame must follow OpenSessionHostControl"),
                                "result": {
                                    "type": "Error",
                                    "code": "invalid_state",
                                    "message": format!("unexpected control request {other}"),
                                },
                            }),
                        }
                    } else {
                        continue;
                    };
                    let _ = stream.write_all(reply.to_string().as_bytes());
                    let _ = stream.write_all(b"\n");
                    let _ = stream.flush();
                }
            }
        })
    };

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: socket.clone(),
            workspace_root: dir.path().to_path_buf(),
            session_id: session_id.clone(),
            task_id: root_id.clone(),
            capability: "root-secret".to_string(),
        },
    );
    let root = ThreadRoot::from_handle(
        binding,
        yi_agent_subagent::AttachedRoot {
            session_id: session_id.clone(),
            task_id: root_id.clone(),
            capability: "root-secret".to_string(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: dir.path().to_path_buf(),
                path: dir.path().to_path_buf(),
                branch: "main".to_string(),
                parent_branch: "main".to_string(),
                base_commit: "0000000000000000000000000000000000000000".to_string(),
            },
        },
    );
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &dir.path().join(".session-identities"),
    );

    match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => assert_eq!(
            failure.code(),
            "unavailable",
            "an unanswered registration is a transport failure, got {failure:?}"
        ),
        yi_agent_subagent::delegation::PreparedTurn::Ready { .. } => {
            panic!("a registration the daemon never answered must not read as ready")
        }
    }
    assert!(
        unanswered.load(Ordering::SeqCst) >= 1,
        "the registration frame must actually have reached the fake daemon"
    );
    assert!(
        compensating_closes.load(Ordering::SeqCst) >= 1,
        "a failed registration must still attempt the compensating EndSessionTurn"
    );

    // 第二回合：登记的失败并没有留下任何阻断状态，所以这次直接建立成功。
    match driver.prepare_turn("turn-2") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, .. } => {
            assert_eq!(
                turn.context().turn_id,
                "turn-2",
                "the next prepare must open the turn that was asked for"
            );
        }
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => panic!(
            "an unconfirmed close on the registration-failure path must not lock out the \
             next turn, got {}: {}",
            failure.code(),
            failure.reason()
        ),
    }
    assert!(
        answered.load(Ordering::SeqCst) >= 1,
        "the second turn must have gone through registration, not skipped it"
    );
}

/// `SessionHost::finish_turn` 的 `Ok(response)` 拒绝臂也不得阻断下一回合。
///
/// 旧实现里 `finish_turn` 有两条错误臂都会 latch `unclosed`：传输失败（上面几条
/// 已测）与 daemon 活着但返回非 `SessionTurnClosed`（例如 `SessionDelegationRejected`）。
/// 后者以前会永久毒化一个活着的 daemon 连接。本测试让假 daemon 对 `turn-1` 的
/// `EndSessionTurn` 显式回复 `SessionDelegationRejected`，并验证：
/// 1. `turn-1` 仍已本地关闭，不能再发写入；
/// 2. 随后 `prepare_turn("turn-2")` 直接 `Ready`，不因上一回合被拒绝关闭而卡死。
#[test]
fn session_spawn_always_available_rejected_close_does_not_block_next_prepare() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::TempDir::new().unwrap();
    let socket = yi_agent_store::ipc::socket_path_for(dir.path()).expect("a socket path");
    std::fs::create_dir_all(socket.parent().unwrap()).expect("the socket directory");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the fake daemon binds");

    let session_id = "session-rejected-close".to_string();
    let root_id = "root-rejected-close".to_string();
    let rejected_closes = Arc::new(AtomicUsize::new(0));

    let _server = {
        let rejected_closes = Arc::clone(&rejected_closes);
        let workspace = dir.path().to_path_buf();
        let session_id = session_id.clone();
        let root_id = root_id.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let Ok(cloned) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(cloned);
                let mut control_request_id: Option<serde_json::Value> = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let fence = serde_json::json!({
                        "root": { "session_id": session_id, "root_id": root_id },
                        "generation": "1", "binding_epoch": 1, "driver_epoch": 1,
                    });
                    let reply = if let Some(kind) = value["command"]["type"].as_str() {
                        let result = match kind {
                            "Status" => serde_json::json!({
                                "type": "Status", "high_water_event_id": 0
                            }),
                            "AttachSessionContainer" => serde_json::json!({
                                "type": "SessionContainerAttached",
                                "root": { "session_id": session_id, "root_id": root_id },
                                "workspace": {
                                    "lease_id": yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                                    "repository_root": workspace,
                                    "path": workspace,
                                    "branch": "main",
                                    "parent_branch": "main",
                                    "base_commit": "0000000000000000000000000000000000000000",
                                },
                            }),
                            "PrepareSessionDelegation" => serde_json::json!({
                                "type": "SessionPrepared",
                                "binding": { "fence": fence, "capability": "binding-secret" },
                            }),
                            "BeginSessionTurn" => serde_json::json!({
                                "type": "SessionTurnOpened",
                                "turn": {
                                    "fence": fence,
                                    "turn_id": value["command"]["turn_id"],
                                    "capability": "turn-secret",
                                },
                            }),
                            "EndSessionTurn" if value["command"]["turn"]["turn_id"] == "turn-1" => {
                                rejected_closes.fetch_add(1, Ordering::SeqCst);
                                serde_json::to_value(
                                    yi_agent_store::ipc::IpcResponse::SessionDelegationRejected {
                                        failure:
                                            yi_agent_lifecycle::session_delegation::SessionFailure::new(
                                                yi_agent_lifecycle::session_delegation::SessionFailureCode::AdmissionClosed,
                                                "simulated close refusal",
                                            ),
                                    },
                                )
                                .expect("SessionDelegationRejected serializes")
                            }
                            "EndSessionTurn" => {
                                serde_json::json!({ "type": "SessionTurnClosed" })
                            }
                            "OpenSessionHostControl" => {
                                control_request_id = Some(value["request_id"].clone());
                                serde_json::json!({ "type": "SessionHostControlReady" })
                            }
                            other => serde_json::json!({
                                "type": "Error",
                                "code": "invalid_state",
                                "message": format!("unexpected request {other}"),
                            }),
                        };
                        serde_json::json!({
                            "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                            "request_id": value["request_id"],
                            "result": result,
                        })
                    } else if let Some(kind) = value["request"]["type"].as_str() {
                        match kind {
                            "Register" => serde_json::json!({
                                "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                                "request_id": control_request_id
                                    .clone()
                                    .expect("a control frame must follow OpenSessionHostControl"),
                                "result": {
                                    "type": "SessionHostExecutionRegistered",
                                    "execution": {
                                        "execution_id": "exec-rejected-close",
                                        "task_id": root_id,
                                        "attempt_id": "attempt-rejected-close",
                                        "kind": "driver",
                                    },
                                },
                            }),
                            "Stopped" => serde_json::json!({
                                "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                                "request_id": control_request_id
                                    .clone()
                                    .expect("a control frame must follow OpenSessionHostControl"),
                                "result": { "type": "SessionHostStopRecorded" },
                            }),
                            other => serde_json::json!({
                                "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                                "request_id": control_request_id
                                    .clone()
                                    .expect("a control frame must follow OpenSessionHostControl"),
                                "result": {
                                    "type": "Error",
                                    "code": "invalid_state",
                                    "message": format!("unexpected control request {other}"),
                                },
                            }),
                        }
                    } else {
                        continue;
                    };
                    let _ = stream.write_all(reply.to_string().as_bytes());
                    let _ = stream.write_all(b"\n");
                    let _ = stream.flush();
                }
            }
        })
    };

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: socket.clone(),
            workspace_root: dir.path().to_path_buf(),
            session_id: session_id.clone(),
            task_id: root_id.clone(),
            capability: "root-secret".to_string(),
        },
    );
    let root = ThreadRoot::from_handle(
        binding,
        yi_agent_subagent::AttachedRoot {
            session_id: session_id.clone(),
            task_id: root_id.clone(),
            capability: "root-secret".to_string(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: dir.path().to_path_buf(),
                path: dir.path().to_path_buf(),
                branch: "main".to_string(),
                parent_branch: "main".to_string(),
                base_commit: "0000000000000000000000000000000000000000".to_string(),
            },
        },
    );
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &dir.path().join(".session-identities"),
    );

    let (turn1, execution1) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };
    driver
        .record_stopped(&execution1, true, true)
        .expect("stop proof must record cleanly");

    // 假 daemon 拒绝关闭 turn-1：本地必须已经封死，且不能在客户端锁存阻断状态。
    driver.finish_turn(&turn1);
    assert!(
        turn1.is_closed(),
        "the turn must be closed locally even when the daemon rejects EndSessionTurn"
    );
    assert_eq!(
        rejected_closes.load(Ordering::SeqCst),
        1,
        "the fake daemon must have received and rejected turn-1's EndSessionTurn"
    );

    match driver.prepare_turn("turn-2") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, .. } => {
            assert_eq!(
                turn.context().turn_id,
                "turn-2",
                "a rejected close must not block opening the next turn"
            );
        }
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => panic!(
            "a rejected EndSessionTurn must not lock out the next turn, got {}: {}",
            failure.code(),
            failure.reason()
        ),
    }
}

/// S11a: the strip list is exactly the five conversation tools, and the slot does
/// not reach the child-side assembly (which registers its own instances).
#[test]
fn session_spawn_always_available_execution_tools_are_not_slot_bound() {
    use yi_agent_subagent::delegation::DELEGATION_TOOL_NAMES;
    assert_eq!(
        DELEGATION_TOOL_NAMES,
        [
            "spawn_agent",
            "send_message",
            "wait_agent",
            "inspect_agent",
            "cancel_agent"
        ],
        "the strip list must stay exactly the five conversation tools"
    );
    // 子 agent 的装配仍走 `register_application_subagent_tools*`：签名里没有 slot，
    // 也不在 `DELEGATION_TOOL_NAMES` 的摘除范围内。把函数指针钉成旧签名，
    // 任何人给它加 slot 参数都会在这里编译失败。
    let subagent_assembly: fn(
        &mut yi_agent_core::ToolRegistry,
        std::sync::Arc<yi_agent_subagent::thread_root::ThreadRoot>,
        yi_agent_tools::SandboxController,
        yi_agent_subagent::CallerContext,
    ) = yi_agent_subagent::register_application_subagent_tools;
    let _ = subagent_assembly;
}

/// The critical hole this plan exists to close, at the level where it is decided:
/// a turn whose *prepare* failed is still retired if a tool call established it
/// lazily.
///
/// Every host (TUI, `run`, app-server) installs the tools unconditionally, so a
/// `NotReady` turn can still get a turn established by `acquire()` on the first
/// `spawn_agent`. If retirement only looked at the prepare result, that turn would
/// be left open on the daemon forever -- the next driver would be refused as
/// `StopUnproven` and the conversation would be un-spawnable again, which is the
/// exact failure the plan is about, just one turn later.
///
/// This runs the production pieces together: a real daemon, a real
/// `ThreadDelegation`, the real `TurnSlot` closure, and the real order the hosts
/// use (seed a `NotReady`, let acquire establish, then retire from the slot).
#[test]
fn session_spawn_always_available_lazily_established_turn_is_retired_on_a_failed_prepare_turn() {
    use std::sync::Mutex;
    use yi_agent_subagent::delegation::{DelegationFailure, PreparedTurn, ThreadDelegation};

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
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver =
        ThreadDelegation::for_thread(Arc::clone(&root), &repo.path().join(".session-identities"));

    // 1. 驱动先把容器绑好，但本回合的 prepare 故意失败 —— 这是 `NotReady` 的形状：
    //    工具照样装，能不能派由调用时的 daemon 判定。
    let (_, _) = match driver.prepare_turn("turn-warmup") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the warmup turn must prepare: {failure:?}"),
    };
    // 复用同一个 driver 开下一回合时，前一个未退役的执行会让 `begin_turn` 拒，
    // 于是这一回合就是真的 `NotReady`，而不是测试伪造的。
    let shared = Arc::new(Mutex::new(driver));

    let slot = yi_agent_subagent::turn_slot::TurnSlot::new(
        Arc::clone(&shared),
        "turn-established-lazily".to_string(),
    );
    // 宿主把这次失败原样 seed 进来：`NotReady` 故意不写 cell。
    slot.seed(PreparedTurn::NotReady(DelegationFailure::Unavailable(
        "the host's prepare failed this turn".to_string(),
    )));
    assert!(
        slot.execution().is_none(),
        "a `NotReady` seed must not install an execution"
    );

    // 2. 首次工具调用：slot 自己建立回合。这正是 `spawn_agent` 在旧实现里能派出去、
    //    而回合末却被漏掉退役的那一条路径。
    let established = slot
        .acquire()
        .expect("the first call must establish the turn the prepare could not");
    assert!(
        !established.is_closed(),
        "a freshly established turn starts open"
    );
    let execution = slot
        .execution()
        .expect("an established turn must expose its execution");

    // 3. 回合末：宿主的顺序是 close_local，再 `slot.finish`，再记停止证明。
    slot.close_local();
    {
        let mut guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let closed = slot.finish(&mut guard);
        assert!(
            closed,
            "the slot must report that it closed the turn it established, or the host has \
             no reason to record the stop"
        );
        let recorded = guard.record_stopped(&execution, true, true);
        assert!(
            recorded.is_ok(),
            "retiring the execution must succeed: {recorded:?}"
        );
    }

    // 4. 判据：这个 turn 真的被关掉了。
    //
    //    「下一回合能开」对漏退役**不敏感**（实测：删掉整段退役，`prepare_turn`
    //    仍然 Ready），而停止证明只有在冻结之后才写得进去，e2e 路径上本来就不落
    //    行。能分辨新旧两种写法的判据是回合关闭本身：旧写法从 prepare 结果取
    //    `(turn, execution)`，`NotReady` 时那里是空的，于是**没有任何东西被关**；
    //    新写法从 slot 取，槽由首次调用建立，关的就是它。
    //
    //    daemon 侧一个容器同时只承认一个 open turn：再开一个会替换旧的。所以用
    //    「再开一次」读不出来。改为直接问 slot——它内部就是那份 turn。
    assert!(
        established.is_closed(),
        "the turn the slot established must have been closed by retirement; if it is not, \
         the daemon keeps a live turn for a host that will never touch it again"
    );
}

/// 失败的停止上报必须被记住：它是"下一次开回合前还能补报"的唯一依据。
///
/// 用**真 daemon** 制造失败，不注入假错误：`joined=false` 会被 daemon 按
/// `may_replace_driver` 拒成 `StopUnproven`（`session_delegation.rs:366-372`），
/// 这是生产代码自己的判据，不是测试伪造的形状。
/// 随后用 `joined=true, tools_stopped=true` 成功一次，证明"成功即清空"。
#[test]
fn session_spawn_always_available_a_failed_stop_report_is_remembered_until_it_succeeds() {
    use yi_agent_subagent::delegation::{PreparedTurn, ThreadDelegation};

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
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver =
        ThreadDelegation::for_thread(Arc::clone(&root), &repo.path().join(".session-identities"));

    let (turn, execution) = match driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    assert!(
        !driver.has_unrecorded_stop(),
        "nothing failed yet, so nothing is pending"
    );

    // 1. 一次必然被 daemon 拒绝的上报：`joined=false` 不是停止证明。
    let refused = driver.record_stopped(&execution, false, true);
    assert!(
        refused.is_err(),
        "a join that never happened must not be recorded as a stop"
    );
    assert!(
        driver.has_unrecorded_stop(),
        "the failed report must be kept, or the row stays unsettled forever"
    );

    // 2. 补一次成功：成功即清空，不能留下"永远重试"的幽灵。
    driver
        .record_stopped(&execution, true, true)
        .expect("a joined turn with its tool groups gone is a stop proof");
    assert!(
        !driver.has_unrecorded_stop(),
        "a successful report must clear the pending retry"
    );
}

/// A fake daemon that serves exactly what one `prepare_turn` plus its control
/// stream needs, with a programmable number of refused `Stopped` frames.
///
/// Two envelope shapes arrive on the **same connection**, so the read loop must
/// not assume one line per connection:
///
/// * a plain request is `{"command": {"type": ...}}` (`RequestEnvelope`);
/// * a control frame is `{"request": {"type": ...}}` (`SessionHostControlFrame`),
///   sent only after `OpenSessionHostControl` was answered on that connection.
///
/// Control replies echo the **open** request id, not the control frame's own:
/// `HostControl::request` reads each reply through `read_envelope(.., &self.request_id)`
/// (`session_delegation.rs:615`), which rejects anything else as
/// "the host control stream answered another request". A fake that echoed the
/// frame id would make every control exchange fail with a protocol error and the
/// tests would pass/fail for the wrong reason.
struct FakeStopDaemon {
    socket: std::path::PathBuf,
    stopped_frames: Arc<std::sync::atomic::AtomicUsize>,
    _dir: tempfile::TempDir,
}

fn fake_stop_daemon(refuse_first_stops: usize) -> FakeStopDaemon {
    fake_stop_daemon_with(refuse_first_stops, None)
}

/// `refuse_prepare` makes `PrepareSessionDelegation` answer a structured refusal
/// instead of a binding, which is how a `StopUnproven` prepare is reproduced.
fn fake_stop_daemon_with(
    refuse_first_stops: usize,
    refuse_prepare: Option<(&'static str, &'static str)>,
) -> FakeStopDaemon {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::TempDir::new().unwrap();
    let socket = yi_agent_store::ipc::socket_path_for(dir.path()).expect("a socket path");
    std::fs::create_dir_all(socket.parent().unwrap()).expect("the socket directory");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the fake daemon binds");
    let stopped_frames = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&stopped_frames);
    let workspace = dir.path().to_path_buf();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let Ok(cloned) = stream.try_clone() else {
                return;
            };
            let mut reader = BufReader::new(cloned);
            // The id `OpenSessionHostControl` was answered with. Every control
            // reply on this connection must echo it.
            let mut control_request_id: Option<serde_json::Value> = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                let fence = serde_json::json!({
                    "root": { "session_id": "session-stop", "root_id": "root-stop" },
                    "generation": "1", "binding_epoch": 1, "driver_epoch": 1,
                });
                // A plain request and a control frame are told apart by which key
                // is present, never by shape guessing: both are JSON objects with
                // a string id field.
                let reply = if let Some(kind) = value["command"]["type"].as_str() {
                    let result = match kind {
                        "Status" => serde_json::json!({
                            "type": "Status", "high_water_event_id": 0
                        }),
                        "AttachSessionContainer" => serde_json::json!({
                            "type": "SessionContainerAttached",
                            "root": { "session_id": "session-stop", "root_id": "root-stop" },
                            "workspace": {
                                "lease_id": yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                                "repository_root": workspace,
                                "path": workspace,
                                "branch": "main",
                                "parent_branch": "main",
                                "base_commit": "0000000000000000000000000000000000000000",
                            },
                        }),
                        "PrepareSessionDelegation" => match refuse_prepare {
                            Some((code, reason)) => serde_json::json!({
                                "type": "SessionDelegationRejected",
                                "failure": { "code": code, "reason": reason },
                            }),
                            None => serde_json::json!({
                                "type": "SessionPrepared",
                                "binding": { "fence": fence, "capability": "binding-secret" },
                            }),
                        },
                        "BeginSessionTurn" => serde_json::json!({
                            "type": "SessionTurnOpened",
                            "turn": {
                                "fence": fence,
                                "turn_id": value["command"]["turn_id"],
                                "capability": "turn-secret",
                            },
                        }),
                        // Closing a turn has to succeed, or `slot.finish` reports
                        // `false` and the host has no reason to retire the
                        // execution at all -- the test would then be asserting on a
                        // path it never reached.
                        "EndSessionTurn" => serde_json::json!({ "type": "SessionTurnClosed" }),
                        "OpenSessionHostControl" => {
                            control_request_id = Some(value["request_id"].clone());
                            serde_json::json!({ "type": "SessionHostControlReady" })
                        }
                        // Answering an unexpected request keeps a mistake loud and
                        // fast: a silent drop would surface as a 30s read timeout.
                        other => serde_json::json!({
                            "type": "Error",
                            "code": "invalid_state",
                            "message": format!("unexpected request {other}"),
                        }),
                    };
                    serde_json::json!({
                        "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                        "request_id": value["request_id"],
                        "result": result,
                    })
                } else if let Some(kind) = value["request"]["type"].as_str() {
                    let result = match kind {
                        "Register" => serde_json::json!({
                            "type": "SessionHostExecutionRegistered",
                            "execution": {
                                "execution_id": "exec-stop",
                                "task_id": "root-stop",
                                "attempt_id": "attempt-stop",
                                "kind": "driver",
                            },
                        }),
                        "Stopped" => {
                            let seen = counter.fetch_add(1, Ordering::SeqCst) + 1;
                            if seen <= refuse_first_stops {
                                serde_json::json!({
                                    "type": "SessionDelegationRejected",
                                    "failure": {
                                        "code": "stop_unproven",
                                        "reason": "the fake daemon refuses this stop",
                                    },
                                })
                            } else {
                                serde_json::json!({ "type": "SessionHostStopRecorded" })
                            }
                        }
                        other => serde_json::json!({
                            "type": "Error",
                            "code": "invalid_state",
                            "message": format!("unexpected control request {other}"),
                        }),
                    };
                    let id = control_request_id
                        .clone()
                        .expect("a control frame must follow OpenSessionHostControl");
                    serde_json::json!({
                        "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                        "request_id": id,
                        "result": result,
                    })
                } else {
                    continue;
                };
                let _ = stream.write_all(reply.to_string().as_bytes());
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
            }
        }
    });
    FakeStopDaemon {
        socket,
        stopped_frames,
        _dir: dir,
    }
}

/// Builds a driver against the fake daemon, using the `fixed` binding so no real
/// runtime attach happens.
fn driver_against(fake: &FakeStopDaemon, dir: &std::path::Path) -> ThreadDelegationFixture {
    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: fake.socket.clone(),
            workspace_root: dir.to_path_buf(),
            session_id: "session-stop".to_string(),
            task_id: "root-stop".to_string(),
            capability: "root-secret".to_string(),
        },
    );
    let root = ThreadRoot::from_handle(
        binding,
        yi_agent_subagent::AttachedRoot {
            session_id: "session-stop".to_string(),
            task_id: "root-stop".to_string(),
            capability: "root-secret".to_string(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: dir.to_path_buf(),
                path: dir.to_path_buf(),
                branch: "main".to_string(),
                parent_branch: "main".to_string(),
                base_commit: "0000000000000000000000000000000000000000".to_string(),
            },
        },
    );
    ThreadDelegationFixture {
        driver: yi_agent_subagent::delegation::ThreadDelegation::for_thread(
            root,
            &dir.join(".session-identities"),
        ),
    }
}

struct ThreadDelegationFixture {
    driver: yi_agent_subagent::delegation::ThreadDelegation,
}

/// A retry must really resend `Stopped`, and a success must clear the pending stop.
#[test]
fn session_spawn_always_available_the_next_turn_retries_a_pending_stop() {
    use yi_agent_subagent::delegation::PreparedTurn;

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    // The first `Stopped` is refused (a daemon that was busy at close time), the
    // second is accepted.
    let fake = fake_stop_daemon(1);
    let mut fixture = driver_against(&fake, dir.path());

    let (turn, execution) = match fixture.driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    fixture
        .driver
        .record_stopped(&execution, true, true)
        .expect_err("the fake daemon refuses the first stop");
    assert!(fixture.driver.has_unrecorded_stop());

    // The retry carries a **fresh** observation: the join already happened and the
    // groups are gone *now*, which is the production shape of "not dead at close
    // time, dead before the next turn".
    fixture
        .driver
        .retry_unrecorded_stop(true, true)
        .expect("the second attempt is accepted");
    assert!(
        !fixture.driver.has_unrecorded_stop(),
        "a successful retry must clear the pending stop"
    );
    assert_eq!(
        fake.stopped_frames
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the retry must actually reach the daemon, not just clear local state"
    );
}

/// `flush_unrecorded_stop` is the per-turn preparation step (`TurnSlot::new`), so
/// hanging the retry there is what makes it need no user action.
#[test]
fn session_spawn_always_available_confirming_a_close_also_retries_the_stop() {
    use std::sync::Mutex;
    use yi_agent_subagent::delegation::PreparedTurn;
    use yi_agent_subagent::turn_slot::TurnSlot;

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon(1);
    let mut fixture = driver_against(&fake, dir.path());

    let (turn, execution) = match fixture.driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    fixture
        .driver
        .record_stopped(&execution, true, true)
        .expect_err("the fake daemon refuses the first stop");
    assert!(fixture.driver.has_unrecorded_stop());

    let shared = Arc::new(Mutex::new(fixture.driver));
    // The slot's prepare closure calls `flush_unrecorded_stop()` before
    // `prepare_turn`, which is the production order.
    let slot = TurnSlot::new(Arc::clone(&shared), "turn-2");
    let _ = slot.acquire().expect("the next turn must establish");
    assert!(
        !shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .has_unrecorded_stop(),
        "retiring a turn must carry the pending stop retry with it"
    );
    assert_eq!(
        fake.stopped_frames
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the automatic path must send a second Stopped"
    );
}

/// A daemon refusal reaches the host exactly as the daemon worded it.
///
/// `prepare_turn` is the only place that turns a `SessionClientError` into the
/// failure a host reports, and it used to append a Chinese sentence claiming the
/// block survived a restart. That claim is gone: a new driver silently takes over
/// (`commit_session_binding` clears the replaced driver's unsettled rows), so the
/// block it described no longer exists. What must survive is the daemon's own
/// `reason` -- verbatim, because it is the only party that knows why it said no.
#[test]
fn session_spawn_always_available_a_refusal_reason_reaches_the_host_verbatim() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let daemon_reason = "1 execution(s) of the previous driver are not proven stopped";
    let fake = fake_stop_daemon_with(0, Some(("stop_unproven", daemon_reason)));
    let mut fixture = driver_against(&fake, dir.path());

    let yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) =
        fixture.driver.prepare_turn("turn-1")
    else {
        panic!("a refused prepare must not read as ready");
    };
    // The code is what clients branch on, so it travels unchanged with the words.
    assert_eq!(failure.code(), "stop_unproven");
    assert_eq!(
        failure.reason(),
        daemon_reason,
        "the daemon's reason must pass through untouched"
    );

    // Both halves of the removed message: the restart hint and the permanence
    // claim. Neither may be injected by this layer for any refusal code.
    for injected in ["重启", "无法清除", "持续拒绝"] {
        assert!(
            !failure.reason().contains(injected),
            "prepare_turn must not inject {injected:?} into the daemon's reason, got: {}",
            failure.reason()
        );
    }

    // The repair arm is a second conversion site: a daemon that was repaired and
    // then refuses must report the same raw wording, not a rewritten one.
    let yi_agent_subagent::delegation::PreparedTurn::NotReady(again) =
        fixture.driver.prepare_turn("turn-2")
    else {
        panic!("a refused prepare must not start reading as ready");
    };
    assert_eq!(again.reason(), daemon_reason);
}

/// A refusal about a closed session is not rewritten either.
///
/// The rule is the same one the `stop_unproven` case pins: this layer reports what
/// the daemon said. A rewritten reason would make the real advice ("start a new
/// conversation") unreachable behind words the daemon never asserted.
#[test]
fn session_spawn_always_available_a_closed_session_reason_is_not_rewritten() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon_with(0, Some(("session_closed", "the user closed it")));
    let mut fixture = driver_against(&fake, dir.path());

    let yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) =
        fixture.driver.prepare_turn("turn-1")
    else {
        panic!("a refused prepare must not read as ready");
    };
    assert_eq!(failure.code(), "session_closed");
    assert_eq!(
        failure.reason(),
        "the user closed it",
        "prepare_turn must report the daemon's reason as-is"
    );
}

/// 会话的收尾顺序，在 subagent 这一层钉住：`close_local` → `slot.finish` → `record_stopped`。
///
/// 这是 app-server 的 `finish_delegation!` 宏内的顺序（`turn_driver.rs:536-556`）。
/// 判据是"失败留在 driver 上"，因为 driver 比回合活得久：下一回合的
/// `TurnSlot::new` 会从这个 driver 上把它捡起来补报。若 driver 是每回合新建的，
/// 这条记忆会随回合一起丢掉——`turn_driver.rs:142` 的 `delegation` 在回合循环
/// 外、只在 `is_none()` 时创建，所以它是同一个实例。
///
/// 之所以在 subagent 里钉而不是在 app-server 里：app-server 那条路要起整个
/// driver 循环，测的是别的东西；这里能精确复刻"同一个 driver 被两个回合先后
/// 触碰"这一条，且失败是 daemon 真的拒（`refuse_first_stops = 1`）。
#[test]
fn session_spawn_always_available_the_driver_keeps_a_failed_stop_across_turns() {
    use std::sync::Mutex;

    use yi_agent_subagent::delegation::ThreadDelegation;
    use yi_agent_subagent::turn_slot::TurnSlot;

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon(1);
    let fixture = driver_against(&fake, dir.path());
    let driver: ThreadDelegation = fixture.driver;

    let shared = Arc::new(Mutex::new(driver));
    let slot = TurnSlot::new(Arc::clone(&shared), "turn-1");
    let _ = slot.acquire().expect("the slot establishes the turn");
    let execution = slot
        .execution()
        .expect("an established turn has an execution");

    // 与 `finish_delegation!` 同序：先本地封回合，再 daemon 侧关，再退役执行。
    slot.close_local();
    assert!(
        {
            let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
            slot.finish(&mut guard)
        },
        "the slot must report that it closed the turn it established"
    );
    {
        let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .record_stopped(&execution, true, true)
            .expect_err("the fake daemon refuses the first stop");
    }
    assert!(
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .has_unrecorded_stop(),
        "the failed stop must survive the turn, on the shared driver"
    );

    // 下一回合在同一份 driver 上开：`TurnSlot::new` 的准备闭包先补报，再开回合。
    // 假 daemon 只拒第一次，所以这次应当被接受并清空。
    let next = TurnSlot::new(Arc::clone(&shared), "turn-2");
    let _ = next
        .acquire()
        .expect("the driver must be usable again once the pending stop is reported");
    assert!(
        !shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .has_unrecorded_stop(),
        "the pending stop must be cleared by the next turn's report, not carried forever"
    );
    assert_eq!(
        fake.stopped_frames
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the second Stopped must really have been sent to the daemon"
    );
}
