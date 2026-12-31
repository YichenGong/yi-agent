use super::*;

use yi_agent_runtime::live_settings::sources::ValueSource;

/// 单轮逻辑是共享的 `watch::once`(Task 3 已在其自身 crate 内测过);这里只
/// 断言 app-server 用的是同名同款:读登记 → 把登记项目交给 ensurer。
#[test]
fn the_app_side_loop_ensures_every_registered_project() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    yi_agent_store::resident::require(dir.path(), &a, "example-plugin").unwrap();
    let mut seen: Vec<std::path::PathBuf> = Vec::new();
    let count = yi_agent_supervisors::watch::once(dir.path(), &mut |projects| {
        seen.extend_from_slice(projects)
    });
    assert_eq!(count, 1);
    assert_eq!(seen, vec![a]);
}

/// Drive a delegation tool the way a model's call does.
///
/// There is one delegation tool set and no per-turn secret to open, so a test
/// that wants to prove "this conversation can really spawn" calls the registered
/// tool by name through the same `Tool` path the model uses. Nothing is stubbed
/// at the tool boundary: the request goes over the real runtime socket.
async fn call_delegation_tool(
    tooling: &RuntimeTooling,
    name: &str,
    args: serde_json::Value,
) -> yi_agent_core::ToolResult {
    let tool = tooling.registry.get(name).unwrap_or_else(|| {
        panic!(
            "{name} must be registered, got {:?}",
            tooling.registry.names()
        )
    });
    tool.call(args).await
}

/// Concatenated text blocks of a tool result, for assertions on its output.
fn tool_result_text(result: &yi_agent_core::ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            yi_agent_core::ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The five tools a root agent needs to delegate.
const DELEGATION_TOOLS: [&str; 5] = [
    "spawn_agent",
    "send_message",
    "wait_agent",
    "inspect_agent",
    "cancel_agent",
];

/// A git project thread reaches the delegation tools.
///
/// This is the desktop half of the TUI's
/// `build_tui_root_tools_registers_subagent_tools_for_attached_runtime`: the
/// app-server never had the wiring, so the model had no `spawn_agent`.
// No per-turn gate exists: this drives a real `spawn_agent` over the socket.
#[tokio::test(flavor = "multi_thread")]
async fn a_git_project_gets_the_delegation_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-test",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");
    let names = tooling.registry.names();

    for expected in DELEGATION_TOOLS {
        assert!(
            names.contains(&expected.to_string()),
            "an attached root must expose {expected}, got {names:?}"
        );
    }

    // Existing is not enough: the five tools have to work here. Call the registered
    // `spawn_agent` through the same `Tool` path a model's call takes, so the test
    // fails the day a git project stops admitting a delegated child.
    yi_agent_subagent::attach::activate_root(
        &attached.socket_path,
        &attached.attached_root,
        "investigate the build",
    )
    .expect("activation must succeed");
    let spawned = call_delegation_tool(
        &tooling,
        "spawn_agent",
        serde_json::json!({"task": "a delegated read-only investigation", "mode": "read_only"}),
    )
    .await;
    assert!(
        !spawned.is_error,
        "a git project must admit a delegated child, got {spawned:?}"
    );
    let spawned_text = spawned
        .content
        .iter()
        .find_map(|block| match block {
            yi_agent_core::ContentBlock::Text(text) => Some(text.clone()),
            _ => None,
        })
        .expect("a spawn result carries text");
    let child: serde_json::Value =
        serde_json::from_str(&spawned_text).expect("a spawn result is JSON");
    assert!(
        child["task_id"].as_str().is_some_and(|id| !id.is_empty()),
        "the child must get an id to wait on, got {child}"
    );
}

/// One live controller backs both the root's builtin tools and the
/// subagent spawn tools: flipping the thread's YOLO switch must move the
/// root's `bash` sandbox, proving there is no second, static copy.
#[test]
fn delegation_tooling_uses_the_threads_live_yolo_switch() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();
    // The default test sandbox is workspace-write and promotable.
    assert!(cfg.sandbox_promotable);

    let attached = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &isolated_models_path(runtime.path()),
    )
    .expect("a clean git repo must attach");

    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: attached.socket_path.clone(),
            workspace_root: attached.workspace_root.clone(),
            session_id: attached.attached_root.session_id.clone(),
            task_id: attached.attached_root.task_id.clone(),
            capability: attached.attached_root.capability.clone(),
        },
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let switch = yi_agent_core::autonomy::YoloSwitch::new(false);
    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-test",
        switch.clone(),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");
    let bash = tooling.registry.get("bash").expect("bash is registered");
    assert_eq!(
        bash.sandbox_mode(),
        Some("workspace-write"),
        "with YOLO off the root bash runs under workspace-write"
    );

    // Flipping the thread's live switch must escalate the already-built
    // registry: the controller is shared, not snapshotted.
    switch.set(true);
    assert_eq!(
        bash.sandbox_mode(),
        Some("danger-full-access"),
        "flipping the thread YOLO switch must escalate the root bash sandbox"
    );
}

/// 驱动会话的 shell 必须看得见插件给的环境变量。
///
/// 这是 `state --self` 的**唯一**信息来源：模型看不到 thread id、更不知道自己在
/// 哪张卡上，只能靠装配期注入。若这里断了，`--self` 会报「当前不在卡片会话里」，
/// 而看板**不会**替它补状态——卡片就停在原处。
///
/// 断言打在**真跑起来的 bash** 上，而不是「参数传进去了」：从
/// `build_runtime_tooling` 到 `ToolsContext` 再到子进程有三道手，只有跑一次
/// 才发现哪一道把值丢了。
#[tokio::test]
async fn the_session_env_reaches_the_bash_child() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-test",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        Some(&crate::feature_gates::constant(false)),
        vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())],
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");

    let bash = tooling.registry.get("bash").expect("bash is registered");
    let result = bash
        .call(serde_json::json!({
            "command": "echo \"[$SUPERPOWERS_KANBAN_CARD]\"",
            "timeout": 5,
            "expected_timeout_sec": 3,
        }))
        .await;
    assert!(!result.is_error, "the child must run: {result:?}");
    let yi_agent_core::ContentBlock::Text(text) = &result.content[0] else {
        panic!("expected a text block");
    };
    assert!(
        text.contains("[card-1]"),
        "the plugin's handle must reach the child: {text}"
    );
}

/// A plain directory has no checkout to move into, so the root runs in
/// place. That is the shared bring-up's decision (the TUI attaches a plain
/// directory the same way), not an app-server rule, and the tools it
/// registers are exactly as usable as the project is.
// No per-turn gate exists: this drives a real `spawn_agent` over the socket.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_git_cwd_attaches_in_place_with_the_delegation_tools() {
    let plain = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = plain.path().to_path_buf();

    let outcome = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &isolated_models_path(runtime.path()),
    );

    let attached = Arc::new(outcome.expect("a plain directory attaches as an in-place root"));
    assert_eq!(
        attached.workspace_root,
        attached
            .project_root
            .canonicalize()
            .expect("the project path canonicalizes"),
        "a non-git project has no checkout to move the root into"
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-test",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");
    let names = tooling.registry.names();
    for expected in DELEGATION_TOOLS {
        assert!(
            names.contains(&expected.to_string()),
            "attach in place still yields a root, so {expected} must be present, got {names:?}"
        );
    }

    assert_eq!(
        attached.workspace_root,
        attached
            .project_root
            .canonicalize()
            .expect("the project path canonicalizes"),
        "an in-place root is the project directory itself"
    );
    // Activation must still work: this is what the thread's first turn does,
    // and a plain directory is not itself a reason for that to fail.
    yi_agent_subagent::attach::activate_root(
        &attached.socket_path,
        &attached.attached_root,
        "investigate the build",
    )
    .expect("an in-place root must activate");

    // Read-only delegation works in a plain directory: it writes nothing, so
    // there is no worktree to recover into and no delivery to validate. The
    // desktop app's default cwd is $HOME, so this is the ordinary case, not an
    // edge one.
    let read_only = call_delegation_tool(
        &tooling,
        "spawn_agent",
        serde_json::json!({"task": "a read-only investigation", "mode": "read_only"}),
    )
    .await;
    assert!(
        !read_only.is_error,
        "a plain directory must still admit a read-only child, got {read_only:?}"
    );

    // Coding is where it stops: a commit is the recovery boundary a coding
    // child cannot work without. The refusal must be recognizable rather than a
    // bare internal error, so the model can explain it and offer to initialize.
    let coding = call_delegation_tool(
        &tooling,
        "spawn_agent",
        serde_json::json!({"task": "change the plain directory", "mode": "coding"}),
    )
    .await;
    assert!(
        coding.is_error,
        "a plain directory must refuse a coding child, got {coding:?}"
    );
    let refusal = coding
        .content
        .iter()
        .filter_map(|block| match block {
            yi_agent_core::ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert!(
        refusal.contains("coding_requires_git"),
        "the refusal must be actionable, got {refusal:?}"
    );
}

/// A conversation whose cwd is a git subdirectory must anchor its builtin
/// tools on that subdirectory, not on the outer repository root.
#[tokio::test(flavor = "multi_thread")]
async fn runtime_tooling_in_a_git_subdirectory_anchors_tools_to_the_subdirectory() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let subdir = repo.path().join("nested").join("ws_case");
    std::fs::create_dir_all(&subdir).unwrap();

    let mut cfg = test_config();
    cfg.workdir = subdir.clone();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a git subdirectory must attach"),
    );
    let expected_repo = repo.path().canonicalize().unwrap();
    let expected_subdir = subdir.canonicalize().unwrap();
    assert_eq!(
        attached.attached_root.workspace.repository_root, expected_repo,
        "repository_root must still identify the outer git repository"
    );
    assert_eq!(
        attached.workspace_root, expected_subdir,
        "workspace_root must stay at the attached subdirectory"
    );

    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-subdir",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-subdir".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        Some(&crate::feature_gates::constant(false)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");

    let write_tool = tooling.registry.get("write").expect("write tool");
    let write_res = write_tool
        .call(serde_json::json!({
            "path": "artifact.txt",
            "content": "subdir-only\n"
        }))
        .await;
    let write_text = tool_result_text(&write_res);
    assert!(!write_res.is_error, "write failed: {write_text}");
    assert!(
        subdir.join("artifact.txt").is_file(),
        "relative write must land inside the subdirectory"
    );
    assert!(
        !repo.path().join("artifact.txt").exists(),
        "relative write must NOT escape to the outer git repository root"
    );

    let bash_tool = tooling.registry.get("bash").expect("bash tool");
    let bash_res = bash_tool
        .call(serde_json::json!({ "command": "pwd" }))
        .await;
    let bash_text = tool_result_text(&bash_res);
    assert!(!bash_res.is_error, "bash failed: {bash_text}");
    let expected_subdir_str = expected_subdir.to_string_lossy();
    assert!(
        bash_text.contains(expected_subdir_str.as_ref()),
        "bash initial cwd must be the subdirectory ({expected_subdir_str}), got:\n{bash_text}"
    );
}

/// `build_runtime_tooling` anchors on `cfg.workdir` even when the resettled
/// root handle reports a different `workspace_root`.
///
/// Task 1 already makes the ordinary subdirectory attach report the canonical
/// subdirectory, so the end-to-end test above passes both before and after
/// this rule. This test pins the rule itself by reproducing the split the
/// production bug had: the root is attached at the repository toplevel while
/// the session's own cwd (`cfg.workdir`) is a subdirectory.
#[tokio::test(flavor = "multi_thread")]
async fn runtime_tooling_anchors_on_the_session_workdir_not_the_handle_workspace_root() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let subdir = repo.path().join("nested").join("ws_case");
    std::fs::create_dir_all(&subdir).unwrap();

    let mut attached_cfg = test_config();
    attached_cfg.workdir = repo.path().to_path_buf();
    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &attached_cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a git repo must attach"),
    );
    let expected_repo = repo.path().canonicalize().unwrap();
    assert_eq!(
        attached.workspace_root, expected_repo,
        "precondition: the root handle reports the repository toplevel"
    );

    let expected_subdir = subdir.canonicalize().unwrap();
    let mut cfg = attached_cfg;
    cfg.workdir = subdir.clone();
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-subdir-split",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-subdir".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        Some(&crate::feature_gates::constant(false)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");

    let write_tool = tooling.registry.get("write").expect("write tool");
    let write_res = write_tool
        .call(serde_json::json!({
            "path": "artifact.txt",
            "content": "subdir-only\n"
        }))
        .await;
    let write_text = tool_result_text(&write_res);
    assert!(!write_res.is_error, "write failed: {write_text}");
    assert!(
        subdir.join("artifact.txt").is_file(),
        "relative write must land inside the session workdir"
    );
    assert!(
        !repo.path().join("artifact.txt").exists(),
        "relative write must NOT escape to the handle's workspace_root"
    );

    let bash_tool = tooling.registry.get("bash").expect("bash tool");
    let bash_res = bash_tool
        .call(serde_json::json!({ "command": "pwd" }))
        .await;
    let bash_text = tool_result_text(&bash_res);
    assert!(!bash_res.is_error, "bash failed: {bash_text}");
    let expected_subdir_str = expected_subdir.to_string_lossy();
    assert!(
        bash_text.contains(expected_subdir_str.as_ref()),
        "bash initial cwd must be the session workdir ({expected_subdir_str}), got:\n{bash_text}"
    );
}

/// One directory must never key two ways depending on whether it exists yet.
///
/// Attach runs while the project exists, but a lookup can be asked to key a
/// path that is momentarily absent; if the two disagree the map misses and
/// delegation goes silently dark. `/tmp` vs `/private/tmp` on macOS is the
/// everyday case: canonicalizing resolved it only once the directory was
/// there, so an absent path used to key as its literal spelling.
#[test]
#[cfg(unix)]
fn a_project_directory_keys_the_same_before_and_after_it_exists() {
    // Reach the directory through a symlinked parent so its literal spelling
    // and its canonical path genuinely differ -- this is the shape of the
    // macOS `/tmp` -> `/private/tmp` divergence.
    let real = tempfile::TempDir::new().unwrap();
    let link_holder = tempfile::TempDir::new().unwrap();
    let link = link_holder.path().join("linked");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let child = link.join("project");

    let absent_key = project_key(&child);
    std::fs::create_dir_all(&child).unwrap();
    let present_key = project_key(&child);

    assert_eq!(
        absent_key, present_key,
        "keying an absent directory must match keying it once it exists"
    );
    assert_eq!(
        present_key,
        child.canonicalize().unwrap(),
        "an existing directory must key as its canonical path"
    );
}

/// A path whose ancestor is a symlink keys identically whether reached
/// through the link or the target, so two spellings of one project share a
/// runtime instead of attaching two.
#[test]
#[cfg(unix)]
fn a_symlinked_project_keys_by_its_target() {
    let target = tempfile::TempDir::new().unwrap();
    let link_parent = tempfile::TempDir::new().unwrap();
    let link = link_parent.path().join("link");
    std::os::unix::fs::symlink(target.path(), &link).unwrap();

    assert_eq!(project_key(&link), project_key(target.path()));
}

/// Two threads in one cwd share the daemon but never the root: sharing the
/// root is what made every conversation in a directory split one
/// `MAX_DIRECT_CHILDREN` budget.
///
/// It drives the real wiring (`attach_delegation`), not two hand-built
/// `ThreadRoot`s: a test that builds its own roots would stay green even
/// while the wiring still shared one.
#[tokio::test(flavor = "multi_thread")]
async fn two_threads_in_one_cwd_share_the_daemon_but_not_the_root() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();
    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    let cwd = cfg.workdir.to_string_lossy().to_string();

    let first = attach_delegation_async(
        &runtimes,
        &thread_roots,
        runtime.path(),
        &isolated_models_path(runtime.path()),
        &cfg,
        &cwd,
        "thread-a",
        &test_theme(),
        Vec::new(),
        &crate::lead::LeadInbox::new(),
        &crate::lead::LeadActionInbox::new(),
        // 组长开关：这些用例断言的是 root 复用，不涉组长工具，关着即可
        // （也顺带钉住「关掉时装配不报错」）。
        None,
        // 这些用例不涉注入：空集与 RPC 路径一致。
        Vec::new(),
        &crate::test_support::empty_workspace_index(),
        // 这些用例不涉运行期设置：静态装配。
        None,
        // These cases exercise root reuse, not sandbox resolution; `None` keeps
        // the configured defaults from `cfg`.
        None,
        &crate::peer_messaging::PeerInbox::new(),
        &crate::feature_gates::constant(false),
        None,
        None, /* peer_relay */
        // 这些用例不涉延迟装配：工厂建完整工具集后再委派覆盖。
        false,
        build_test_agent(
            None,
            &cfg.workdir,
            crate::thread_store::ThreadMode::Normal,
            &crate::server::SessionAssembleContext::default(),
        )
        .unwrap(),
    )
    .await
    .expect("attach must not fail when not deferred");
    let second = attach_delegation_async(
        &runtimes,
        &thread_roots,
        runtime.path(),
        &isolated_models_path(runtime.path()),
        &cfg,
        &cwd,
        "thread-b",
        &test_theme(),
        Vec::new(),
        &crate::lead::LeadInbox::new(),
        &crate::lead::LeadActionInbox::new(),
        // 组长开关：这些用例断言的是 root 复用，不涉组长工具，关着即可
        // （也顺带钉住「关掉时装配不报错」）。
        None,
        // 这些用例不涉注入：空集与 RPC 路径一致。
        Vec::new(),
        &crate::test_support::empty_workspace_index(),
        // 这些用例不涉运行期设置：静态装配。
        None,
        // These cases exercise root reuse, not sandbox resolution; `None` keeps
        // the configured defaults from `cfg`.
        None,
        &crate::peer_messaging::PeerInbox::new(),
        &crate::feature_gates::constant(false),
        None,
        None, /* peer_relay */
        // 这些用例不涉延迟装配：工厂建完整工具集后再委派覆盖。
        false,
        build_test_agent(
            None,
            &cfg.workdir,
            crate::thread_store::ThreadMode::Normal,
            &crate::server::SessionAssembleContext::default(),
        )
        .unwrap(),
    )
    .await
    .expect("attach must not fail when not deferred");

    assert_eq!(runtimes.lock().unwrap().len(), 1, "one daemon per project");
    let a = first
        .runtime
        .expect("thread a attached")
        .root_task_id()
        .expect("thread a root is attached");
    let b = second
        .runtime
        .expect("thread b attached")
        .root_task_id()
        .expect("thread b root is attached");
    assert_ne!(a, b, "two conversations must not share one root");
}

/// The sandbox a conversation runs under comes from its own baseline, not from
/// `cfg.sandbox`.
///
/// `cfg.sandbox` is the default for *new* conversations. Re-opening an old one
/// after a settings change must not silently promote it, so `attach_delegation`
/// takes the resolved baseline explicitly and applies it to a per-call copy of
/// the config. This drives the real wiring: `cfg` here is left at
/// `workspace-write` while the conversation's baseline says `read-only`, and the
/// registry's `bash` must follow the baseline.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_baseline_wins_over_todays_default_sandbox() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();
    // The process default is the widest of the three; only the baseline may
    // decide, so this difference is what the assertion below detects.
    cfg.sandbox = yi_agent_tools::SandboxMode::WorkspaceWrite;
    assert!(cfg.sandbox_promotable);

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    let cwd = cfg.workdir.to_string_lossy().to_string();
    let baseline =
        crate::session_sandbox::SandboxBaseline::new("read-only", false).expect("valid mode");

    let activation = attach_delegation_async(
        &runtimes,
        &thread_roots,
        runtime.path(),
        &isolated_models_path(runtime.path()),
        &cfg,
        &cwd,
        "thread-read-only",
        &test_theme(),
        Vec::new(),
        &crate::lead::LeadInbox::new(),
        &crate::lead::LeadActionInbox::new(),
        None,
        Vec::new(),
        &crate::test_support::empty_workspace_index(),
        None,
        Some(baseline),
        &crate::peer_messaging::PeerInbox::new(),
        &crate::feature_gates::constant(false),
        None,
        None, /* peer_relay */
        // 这些用例不涉延迟装配：工厂建完整工具集后再委派覆盖。
        false,
        build_test_agent(
            None,
            &cfg.workdir,
            crate::thread_store::ThreadMode::Normal,
            &crate::server::SessionAssembleContext::default(),
        )
        .unwrap(),
    )
    .await
    .expect("attach must not fail when not deferred");
    let registry = activation.built.agent.tools();
    let bash = registry.get("bash").expect("bash is registered");
    assert_eq!(
        bash.sandbox_mode(),
        Some("read-only"),
        "the conversation's own baseline must win over cfg.sandbox"
    );
    // And the shared config must be untouched: it belongs to every other
    // conversation in this process.
    assert_eq!(
        cfg.sandbox,
        yi_agent_tools::SandboxMode::WorkspaceWrite,
        "attaching one conversation must not rewrite the shared config"
    );
    assert!(cfg.sandbox_promotable, "nor its promotable flag");
}

/// A runtime whose daemon died (its owning terminal was closed, say) must
/// come back on the next call instead of being cached as a failure forever.
///
/// The first half is the exact desktop failure: a daemon started by another
/// process exits, and the socket it left behind answers nothing.
#[test]
fn a_dead_runtime_is_repaired_on_the_next_tool_call() {
    let repo = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let runtime = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let binding = attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    )
    .expect("a git project must attach");
    let socket = binding.current().unwrap().socket_path.clone();

    // Simulate the owning process exiting: drop every handle to the runtime
    // (this binding and the cached one) so its embedded daemon is dropped too.
    drop(binding);
    runtimes.lock().unwrap().clear();
    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Dead,
        "the daemon must be gone before we test recovery"
    );

    // Asking again must replace the dead runtime rather than cache the miss.
    let repaired = attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    )
    .expect("a dead runtime must be replaced, not cached as a failure");
    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&repaired.current().unwrap().socket_path),
        yi_agent_subagent::attach::RuntimeProbe::Healthy,
        "the repaired runtime must be reachable"
    );
}

/// A project directory that no longer exists must not be brought up.
#[test]
fn a_vanished_project_directory_is_refused_and_not_recreated() {
    let repo = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let runtime = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();
    let workdir = cfg.workdir.clone();

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));

    drop(repo);

    // `RuntimeBinding` 不实现 `Debug`，故用 match 而不是 `expect_err`。
    let error = match attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    ) {
        Ok(_) => panic!("a vanished project directory must not attach"),
        Err(error) => error,
    };
    assert!(
        error.contains(&workdir.display().to_string()),
        "the error must name the missing directory, got: {error}"
    );
    assert!(
        !workdir.exists(),
        "refusing to attach must not recreate the project directory"
    );

    std::fs::create_dir_all(&workdir).unwrap();
    init_git_repo(&workdir);
    attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    )
    .expect("a restored project directory must attach on the next call");
}

/// A transient attach failure must not be cached as a permanent one.
///
/// The incident (2026-11-01 desktop cold start): the first `thread/start` raced
/// the `daemon serve` that was binding the socket, `attach` failed with ENOENT,
/// and because the cache stores `Err` values the whole app-server process kept
/// answering "delegation unavailable" -- every later thread silently lost
/// `spawn_agent` until the desktop was restarted.
///
/// Inserting the failure by hand is the point: `attach_cwd_runtime` stores
/// whatever `ensure_owned_runtime` returns, so a test that can only fail it
/// through a real race would be flaky rather than a regression guard.
#[test]
fn a_transient_attach_failure_is_not_cached_as_a_permanent_one() {
    let repo = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let runtime = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let key = project_key(&cfg.workdir);
    runtimes.lock().unwrap().insert(
        key,
        Err(yi_agent_subagent::attach::AttachFailure::transient(
            "attach",
            "No such file or directory (os error 2)",
        )),
    );

    let binding = attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    )
    .expect("a transient attach failure must be retried, not replayed from the cache");

    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&binding.current().unwrap().socket_path),
        yi_agent_subagent::attach::RuntimeProbe::Healthy,
        "the retry must land on a live runtime"
    );
}

/// A *non*-transient failure stays cached: retrying it on every thread would
/// re-run a doomed bring-up forever, which is what the cache exists to prevent.
#[test]
fn a_non_transient_failure_is_still_cached() {
    let repo = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let runtime = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let key = project_key(&cfg.workdir);
    let stored = yi_agent_subagent::attach::AttachFailure::new(
        "worker factory",
        "the catalog cannot be read",
    );
    runtimes
        .lock()
        .unwrap()
        .insert(key.clone(), Err(stored.clone()));

    let error = match attach_cwd_runtime(
        &runtimes,
        runtime.path(),
        &cfg,
        &isolated_models_path(runtime.path()),
        // 这些用例不涉及运行期设置：静态装配，与历史行为一致。
        None,
    ) {
        Ok(_) => panic!("a cached non-transient failure must be replayed"),
        Err(error) => error,
    };
    assert_eq!(
        error,
        stored.to_string(),
        "the cached cause must be replayed verbatim"
    );
}

/// The incident, end to end.
#[test]
fn a_reclaimed_worktree_converges_instead_of_retrying_forever() {
    let directory = tempfile::TempDir::new().unwrap();
    let deep_slug = "2026-10-17-backend-module-split-design-2026-10-17-backend-module-split";
    let workdir = directory.path().join(deep_slug);
    std::fs::create_dir_all(&workdir).unwrap();
    init_git_repo(&workdir);
    let mut cfg = test_config();
    cfg.workdir = workdir.clone();
    let runtime = workdir.join(".yi-agent/runtime");

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let binding = attach_cwd_runtime(
        &runtimes,
        &runtime,
        &cfg,
        &isolated_models_path(&runtime),
        None,
    )
    .expect("a git project must attach");
    let socket = binding.current().unwrap().socket_path.clone();
    assert_eq!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy,
        "the runtime must be live before we reclaim its directory"
    );
    assert!(
        !socket.starts_with(&runtime),
        "precondition: the socket must live outside the runtime directory"
    );

    drop(binding);
    std::fs::remove_dir_all(&workdir).unwrap();

    let error = match attach_cwd_runtime(
        &runtimes,
        &runtime,
        &cfg,
        &isolated_models_path(&runtime),
        None,
    ) {
        Ok(_) => panic!("a reclaimed worktree must not attach"),
        Err(error) => error,
    };
    assert!(
        error.contains(&workdir.display().to_string()),
        "the error must name the missing directory, got: {error}"
    );
    assert!(
        !workdir.exists(),
        "the refusal must not recreate the reclaimed project directory"
    );

    let mut socket_died = false;
    for _ in 0..240 {
        if !socket.exists() {
            socket_died = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let _ = std::fs::remove_file(&socket);
    assert!(
        socket_died,
        "the daemon must stop once its runtime directory is gone"
    );

    for _ in 0..5 {
        assert!(
            attach_cwd_runtime(
                &runtimes,
                &runtime,
                &cfg,
                &isolated_models_path(&runtime),
                None
            )
            .is_err(),
            "a reclaimed worktree stays refused"
        );
    }
    assert!(
        !workdir.exists(),
        "repeated refusals must not recreate the reclaimed project directory"
    );
}

/// 开关关掉时，**任何**会话都没有组长工具。
///
/// 这是「开关只能关不能开」的硬证据：普通会话拿不到 `ask_lead`，组长会话也
/// 拿不到那 6 个工具。门禁加在装配期，所以这条断言直接覆盖
/// `build_runtime_tooling` 的两个注册分支。
#[test]
fn no_lead_tools_exist_when_the_flag_is_off() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let project_key = repo.path().join(".yi-agent").display().to_string();

    let plain = tooling_names_for(
        repo.path(),
        runtime.path(),
        "thread-plain",
        project_key.clone(),
        Some(false),
    );
    assert!(
        !plain.contains(&"ask_lead".to_string()),
        "a plain session must have no ask_lead when the flag is off: {plain:?}"
    );

    // 组长会话：落一份真的 `role:"lead"` meta，让 `is_lead_thread` 为真。
    let store = crate::thread_store::ThreadStore::new(repo.path());
    let (lead_meta, _) = crate::lead::ensure_lead_meta(&store, repo.path()).expect("lead meta");
    let lead = tooling_names_for(
        repo.path(),
        runtime.path(),
        &lead_meta.thread_id,
        project_key,
        Some(false),
    );
    assert!(
        !lead.iter().any(|n| n.contains("lead")),
        "a lead must have no lead tools when the flag is off: {lead:?}"
    );
}

/// 开关打开时，两类会话各拿各的工具，且互不越界。
#[test]
fn lead_tools_follow_the_flag() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let project_key = repo.path().join(".yi-agent").display().to_string();

    let plain = tooling_names_for(
        repo.path(),
        runtime.path(),
        "thread-plain",
        project_key.clone(),
        Some(true),
    );
    assert!(
        plain.contains(&"ask_lead".to_string()),
        "a plain session gets ask_lead when the flag is on: {plain:?}"
    );
    assert!(
        !plain.contains(&"lead_remember".to_string()),
        "the flag must not turn a plain session into a lead: {plain:?}"
    );

    let store = crate::thread_store::ThreadStore::new(repo.path());
    let (lead_meta, _) = crate::lead::ensure_lead_meta(&store, repo.path()).expect("lead meta");
    let lead = tooling_names_for(
        repo.path(),
        runtime.path(),
        &lead_meta.thread_id,
        project_key,
        Some(true),
    );
    for name in [
        "lead_remember",
        "lead_recall",
        "lead_list_threads",
        "lead_read_thread",
    ] {
        assert!(
            lead.contains(&name.to_string()),
            "{name} must be registered for a lead when the flag is on: {lead:?}"
        );
    }
    assert!(
        !lead.contains(&"ask_lead".to_string()),
        "a lead must not ask itself: {lead:?}"
    );
}

/// 四个编排写工具只在 `lead_enabled && is_lead` 时注册,且元数据必须是「需确认
/// = 否 / 只读 = 否 / Extension{lead}」——它们是组长亲手改项目状态的手段,
/// 伪装成只读或被要求逐次确认都会让编排直接不可用。
#[test]
fn lead_thread_registers_orchestration_tools_only_when_flag_enabled() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let project_key = repo.path().join(".yi-agent").display().to_string();
    const ORCHESTRATION_TOOLS: [&str; 4] = [
        "lead_create_thread",
        "lead_close_thread",
        "lead_delete_thread",
        "lead_send_message",
    ];

    let registry_for = |thread_id: &str, enabled: Option<bool>| {
        tooling_registry_for(
            repo.path(),
            runtime.path(),
            thread_id,
            project_key.clone(),
            enabled,
        )
    };

    let store = crate::thread_store::ThreadStore::new(repo.path());
    let (lead_meta, _) = crate::lead::ensure_lead_meta(&store, repo.path()).expect("lead meta");

    // 组长 + 开关开:四把工具俱在,且元数据符合编排语义。
    let lead_on = registry_for(&lead_meta.thread_id, Some(true));
    for name in ORCHESTRATION_TOOLS {
        let tool = lead_on
            .get(name)
            .unwrap_or_else(|| panic!("{name} must be registered for a lead with the flag on"));
        let metadata = tool.metadata();
        assert!(
            !metadata.requires_confirmation,
            "{name} is an orchestration tool and must not demand confirmation"
        );
        assert!(
            !metadata.read_only,
            "{name} mutates state and must not be read-only"
        );
        assert_eq!(
            metadata.source,
            yi_agent_core::ToolSource::Extension {
                name: "lead".to_string()
            },
            "{name} must be attributed to the lead extension"
        );
    }
    assert!(
        lead_on.get("ask_lead").is_none(),
        "a lead must not ask itself"
    );

    // 组长 + 开关关:四把工具都不注册。
    let lead_off = registry_for(&lead_meta.thread_id, Some(false));
    for name in ORCHESTRATION_TOOLS {
        assert!(
            lead_off.get(name).is_none(),
            "{name} must not be registered when the lead flag is off"
        );
    }

    // 普通会话 + 开关开:只有 ask_lead,没有编排写工具。
    let plain_on = registry_for("thread-plain", Some(true));
    assert!(
        plain_on.get("ask_lead").is_some(),
        "a plain session gets ask_lead when the flag is on"
    );
    for name in ORCHESTRATION_TOOLS {
        assert!(
            plain_on.get(name).is_none(),
            "a plain session must never gain {name}"
        );
    }
}

/// `device/revoke` 对**在线** ws 设备的映射查找必须真的接上:撤销某设备时,
/// 主循环经 `ws_clients_for_device` 找到它的 ws 连接并摘除。这里直接验证这条
/// 查找路径——ws 的 E2E 里 B 是"另一台设备",它靠这条映射被踢下线。
#[tokio::test(flavor = "multi_thread")]
async fn ws_clients_for_device_resolves_through_the_installed_registry() {
    let registry: WsDeviceRegistry = Arc::new(StdMutex::new(HashMap::new()));
    // `install_device_registry` 幂等:进程里若已有 ws server 先设过全局句柄,
    // 它返回的是那**第一张**表,而不是本次传入的。故必须往返回值里插,才能
    // 保证 `ws_clients_for_device` 读到;往局部 `registry` 里插会在并发测试下
    // 抖动失败。
    let global = install_device_registry(registry);
    let cid = crate::broadcast::ClientId::ws(uuid::Uuid::new_v4());
    global.lock().unwrap_or_else(|p| p.into_inner()).insert(
        "dev-abc".to_string(),
        std::collections::HashSet::from([cid.clone()]),
    );

    assert!(
        !ws_clients_for_device("dev-abc").is_empty(),
        "an online ws device must resolve to its ClientId"
    );
    // 未知设备(或连接已摘除)返回 None,`device/revoke` 于是只改设备表。
    assert!(ws_clients_for_device("dev-missing").is_empty());
}

/// 每个 thread 的工具集都必须带主题工具——这是「对话切主题」的落点。
#[test]
fn the_theme_tool_is_registered_into_a_thread_registry() {
    let dir = tempfile::TempDir::new().unwrap();
    let handle = crate::theme_tool::ThemeHandle::new(dir.path().to_path_buf());
    let mut registry = yi_agent_core::ToolRegistry::new();
    register_theme_tool(&mut registry, handle);
    assert!(
        registry.get("set_theme").is_some(),
        "a thread registry must carry the theme tool"
    );
}

/// 委派可用时,`build_runtime_tooling` 造出的 registry 也必须带主题工具
/// (否则每个 git 项目里的 thread 都说不了「切主题」)。
#[test]
fn delegation_tooling_carries_the_theme_tool() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let mut cfg = test_config();
    cfg.workdir = repo.path().to_path_buf();

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &isolated_models_path(runtime.path()),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        isolated_models_path(runtime.path()),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());

    let tooling = build_runtime_tooling(
        &cfg,
        &root,
        "thread-test",
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        "proj-test".to_string(),
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        // 组长开关：这些用例钉的是「组长之外的判定」（卡片会话、worktree、
        // 谁是谁的组长），开关必须开着它们才测得到目标逻辑。
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling");
    assert!(
        tooling.registry.get("set_theme").is_some(),
        "the delegation registry must carry the theme tool, got {:?}",
        tooling.registry.names()
    );
}

/// 非委派路径(非 git 目录)用的是 bootstrap 工具集的克隆。那一步必须既
/// 补上主题工具、又保留原有工具——用真实的 bootstrap 工具集断言,而不是
/// 自搭一个空注册表。
#[test]
fn the_non_delegation_registry_carries_the_theme_tool() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let built = yi_agent_runtime::bootstrap::bootstrap_agent(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
    )
    .expect("a default config bootstraps without network");
    assert!(
        built.tools.get("bash").is_some(),
        "precondition: the bootstrap carries real tools"
    );

    let registry = registry_with_theme_tool(&built.tools, test_theme());
    assert!(
        registry.get("set_theme").is_some(),
        "the non-delegation registry must carry the theme tool, got {:?}",
        registry.names()
    );
    assert!(
        registry.get("bash").is_some(),
        "cloning the bootstrap registry must keep its original tools"
    );
}

/// A rebuild replaces the `Agent` value, so every place that rebuilds has to
/// carry the live-settings source across explicitly. This pins the app-server
/// path: a rebuilt thread agent must still read the shared source, and a save
/// after the rebuild must be visible without another rebuild.
#[test]
fn rebuilt_agent_keeps_live_settings_binding() {
    let dir = tempfile::TempDir::new().unwrap();
    let settings_path = dir.path().join("settings.json");
    // The document is nested; `commit` accepts dotted keys but the file reader
    // expects the nested shape (the same one the settings UI writes).
    std::fs::write(&settings_path, r#"{"agent": {"max_turns": 5}}"#).unwrap();
    let overrides = yi_agent_runtime::config::ConfigOverrides {
        provider: Some("anthropic".to_string()),
        api_key: Some("sk-test".to_string()),
        model: Some("test-model".to_string()),
        workdir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let (cfg, binding) = yi_agent_runtime::config::RuntimeConfig::load_lenient_with_binding(
        &overrides,
        &settings_path,
    )
    .expect("test config loads");

    let built = yi_agent_runtime::bootstrap::bootstrap_agent_with_binding(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
        binding.clone(),
    )
    .expect("a binding-backed bootstrap");
    let source = built
        .agent
        .live_settings_source()
        .expect("the bootstrap must attach the source");
    assert_eq!(
        source.snapshot().expect("snapshot").max_turns,
        Some(5),
        "the attached source must read the shared settings"
    );

    let rebuilt = rebuild_thread_agent_with_theme(
        built,
        None,
        test_theme(),
        &SessionAssembleContext::default(),
    );
    let carried = rebuilt
        .agent
        .live_settings_source()
        .expect("the rebuild must carry the live-settings source");
    assert_eq!(
        carried.snapshot().expect("snapshot").max_turns,
        Some(5),
        "a rebuilt agent must keep reading the same source"
    );

    binding
        .live
        .commit(
            &serde_json::json!({"agent.max_turns": 11}),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("commit");
    assert_eq!(
        rebuilt
            .agent
            .live_settings_source()
            .expect("still attached")
            .snapshot()
            .expect("snapshot")
            .max_turns,
        Some(11),
        "a save after the rebuild must reach the same agent"
    );
    let effective = binding.sources.resolve(&binding.live.refresh().settings);
    assert_eq!(effective.max_turns, 11);
    assert_eq!(
        effective.source_for("agent.max_turns"),
        Some(ValueSource::Settings),
        "the frozen table must still resolve runtime keys"
    );
}

/// 重建 agent 会经过 `Agent::new`,它从零开始、**没有**权限检查器。
/// 非委派路径既然要重建,就必须把审批路径装回去,否则非 git 目录静默失去审批。
#[test]
fn rebuilding_the_thread_agent_keeps_the_approval_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    let built = yi_agent_runtime::bootstrap::bootstrap_agent(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
    )
    .expect("a default config bootstraps without network");
    assert!(
        built.agent.permission_checker().is_some(),
        "precondition: the bootstrap attaches the checker"
    );

    let rebuilt = rebuild_thread_agent_with_theme(
        built,
        None,
        test_theme(),
        &SessionAssembleContext::default(),
    );
    assert!(
        rebuilt.agent.permission_checker().is_some(),
        "the rebuilt agent must keep the permission checker"
    );
    assert!(
        rebuilt.agent.decision_rx().is_some(),
        "the rebuilt agent must keep the decision receiver"
    );
}

/// A test binding over an isolated `settings.json` (same shape the production
/// host builds from a real settings file).
fn deferred_test_binding(
    dir: &std::path::Path,
) -> (
    RuntimeConfig,
    yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
) {
    let settings_path = dir.join("settings.json");
    std::fs::write(&settings_path, r#"{"agent": {"max_turns": 5}}"#).unwrap();
    let overrides = yi_agent_runtime::config::ConfigOverrides {
        provider: Some("anthropic".to_string()),
        api_key: Some("sk-test".to_string()),
        model: Some("test-model".to_string()),
        workdir: Some(dir.to_path_buf()),
        ..Default::default()
    };
    yi_agent_runtime::config::RuntimeConfig::load_lenient_with_binding(&overrides, &settings_path)
        .expect("test config loads")
}

/// 安全不变量:延迟工具装配建出的 agent 初始只有主题工具与占位权限检查器;
/// `ensure_fallback_tools_attached` 必须补回完整内置工具(`bash` 等)并换成真实
/// 权限检查器(不是占位那份),同时沿用原 agent 的审批通道。
#[test]
fn ensure_fallback_tools_attached_restores_builtin_tools_and_real_checker() {
    let dir = tempfile::TempDir::new().unwrap();
    let (cfg, binding) = deferred_test_binding(dir.path());

    let deferred = yi_agent_runtime::bootstrap::bootstrap_agent_with_binding_deferred_tools(
        &cfg,
        yi_agent_runtime::bootstrap::PermissionMode::Interactive,
        binding.clone(),
    )
    .expect("deferred bootstrap");
    let built = rebuild_thread_agent_with_theme(
        deferred,
        None,
        test_theme(),
        &SessionAssembleContext::default(),
    );
    // Precondition: the deferred agent carries no builtin tools, only the theme
    // tool, and the placeholder checker.
    let names = built.agent.tools().names();
    assert!(
        !names.iter().any(|n| n == "bash"),
        "deferred agent must not carry builtin tools yet, got {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "set_theme"),
        "the theme tool is still registered on the deferred agent, got {names:?}"
    );
    let placeholder = built
        .agent
        .permission_checker()
        .expect("deferred bootstrap installs a placeholder checker");

    let input = FallbackToolingInput {
        cfg: cfg.clone(),
        cwd: dir.path().to_string_lossy().to_string(),
        thread_id: "thread-fallback".to_string(),
        extra_roots: Vec::new(),
        theme: test_theme(),
        sandbox_baseline: None,
        live_settings: Some(binding),
    };
    let rebuilt = ensure_fallback_tools_attached(built, &input)
        .expect("the fallback must rebuild real tools in a plain directory");

    let names = rebuilt.agent.tools().names();
    assert!(
        names.iter().any(|n| n == "bash"),
        "the fallback must restore builtin tools, got {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "set_theme"),
        "the fallback registry must still carry the theme tool, got {names:?}"
    );
    let checker = rebuilt
        .agent
        .permission_checker()
        .expect("the fallback must install a real checker");
    assert!(
        !Arc::ptr_eq(&placeholder, &checker),
        "the placeholder permission checker must be replaced"
    );
    assert!(
        rebuilt.agent.decision_rx().is_some(),
        "the approval channel must survive the fallback rebuild"
    );
    assert!(
        rebuilt.agent.live_settings_source().is_some(),
        "the live-settings source must survive the fallback rebuild"
    );
}

/// 生产路径:`defer_tool_setup = true` 下工厂跳过初始工具装配,紧接着的
/// `attach_delegation_async` 成功时最终 agent 必须拿到完整内置工具、委派工具与
/// 真实权限检查器。
#[tokio::test(flavor = "multi_thread")]
async fn deferred_attach_success_ends_with_full_tools_and_real_checker() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let (mut cfg, binding) = deferred_test_binding(repo.path());
    cfg.model = crate::test_support::TEST_MODEL.to_string();
    cfg.workdir = repo.path().to_path_buf();
    let cwd = cfg.workdir.to_string_lossy().to_string();

    let factory = production_factory_with_binding(
        cfg.clone(),
        test_theme(),
        fixed_watcher(test_catalog()),
        Some(binding.clone()),
    );
    let ctx = SessionAssembleContext::default().with_defer_tool_setup(true);
    let built = factory(
        None,
        &cfg.workdir,
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("the deferred factory must build an agent without network");
    let names = built.agent.tools().names();
    assert!(
        !names.iter().any(|n| n == "bash"),
        "precondition: defer_tool_setup must skip builtin tools, got {names:?}"
    );
    let placeholder = built
        .agent
        .permission_checker()
        .expect("deferred factory installs a placeholder checker");

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    let activation = attach_delegation_async(
        &runtimes,
        &thread_roots,
        runtime.path(),
        &isolated_models_path(runtime.path()),
        &cfg,
        &cwd,
        "thread-deferred-ok",
        &test_theme(),
        Vec::new(),
        &crate::lead::LeadInbox::new(),
        &crate::lead::LeadActionInbox::new(),
        Some(&crate::feature_gates::constant(true)),
        Vec::new(),
        &crate::test_support::empty_workspace_index(),
        Some(&binding),
        None,
        &crate::peer_messaging::PeerInbox::new(),
        &crate::feature_gates::constant(false),
        None,
        None, /* peer_relay */
        true,
        built,
    )
    .await
    .expect("a deferred attach that degrades must still fall back, not fail");

    assert!(
        activation.tooling_error.is_none(),
        "delegation must attach: {:?}",
        activation.tooling_error
    );
    assert!(activation.runtime.is_some(), "the root must be attached");
    let names = activation.built.agent.tools().names();
    for expected in ["bash", "set_theme", "spawn_agent"] {
        assert!(
            names.iter().any(|n| n == expected),
            "the final agent after attach must expose {expected}, got {names:?}"
        );
    }
    let checker = activation
        .built
        .agent
        .permission_checker()
        .expect("the checker must be installed");
    assert!(
        !Arc::ptr_eq(&placeholder, &checker),
        "the placeholder checker must be replaced by the real one"
    );
}

/// 失败路径:委派装配被强制拒绝且 agent 是按延迟工具装配建出时,
/// `attach_delegation_async` 仍须返回完整工具集(兜底重建)+ 真实权限检查器,
/// 同时保留 `tooling_error`,且不向 `thread_roots` 登记 root。
#[tokio::test(flavor = "multi_thread")]
async fn deferred_attach_failure_falls_back_to_full_tools() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    let (mut cfg, binding) = deferred_test_binding(repo.path());
    cfg.model = crate::test_support::TEST_MODEL.to_string();
    cfg.workdir = repo.path().to_path_buf();
    let cwd = cfg.workdir.to_string_lossy().to_string();

    let factory = production_factory_with_binding(
        cfg.clone(),
        test_theme(),
        fixed_watcher(test_catalog()),
        Some(binding.clone()),
    );
    let ctx = SessionAssembleContext::default().with_defer_tool_setup(true);
    let built = factory(
        None,
        &cfg.workdir,
        crate::thread_store::ThreadMode::Normal,
        &ctx,
    )
    .expect("the deferred factory must build an agent without network");
    let placeholder = built
        .agent
        .permission_checker()
        .expect("deferred factory installs a placeholder checker");

    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    runtimes.lock().unwrap().insert(
        project_key(&cfg.workdir),
        Err(yi_agent_subagent::attach::AttachFailure::new(
            "fixture",
            "the test forces the degraded assembly",
        )),
    );
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    let tid = "thread-deferred-degraded";
    let activation = attach_delegation_async(
        &runtimes,
        &thread_roots,
        runtime.path(),
        &isolated_models_path(runtime.path()),
        &cfg,
        &cwd,
        tid,
        &test_theme(),
        Vec::new(),
        &crate::lead::LeadInbox::new(),
        &crate::lead::LeadActionInbox::new(),
        None,
        Vec::new(),
        &crate::test_support::empty_workspace_index(),
        Some(&binding),
        None,
        &crate::peer_messaging::PeerInbox::new(),
        &crate::feature_gates::constant(false),
        None,
        None, /* peer_relay */
        true,
        built,
    )
    .await
    .expect("a degraded deferred attach must return a fallback-rebuilt agent");

    assert!(
        activation.tooling_error.is_some(),
        "the degraded staging reason must still be reported"
    );
    assert!(activation.runtime.is_none(), "no root may be published");
    assert!(
        !thread_roots.lock().unwrap().contains_key(tid),
        "a failed attach must not leave a root behind"
    );
    let names = activation.built.agent.tools().names();
    for expected in ["bash", "set_theme"] {
        assert!(
            names.iter().any(|n| n == expected),
            "the fallback agent must expose {expected}, got {names:?}"
        );
    }
    let checker = activation
        .built
        .agent
        .permission_checker()
        .expect("the fallback must install a real checker");
    assert!(
        !Arc::ptr_eq(&placeholder, &checker),
        "the placeholder checker must not survive the fallback"
    );
    assert!(
        activation.built.agent.decision_rx().is_some(),
        "the approval channel must survive the fallback"
    );
}
