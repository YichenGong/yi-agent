# Subdir Workspace Root Preservation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Preserve the session's actual subdirectory `workdir` as the primary root (`roots[0]`), initial `bash` `cwd`, permission root, `mcp_reload` root, and `read_only` subagent position whenever a session starts inside a subdirectory of a git repository and attaches to the subagent daemon.

**Architecture:** Decouple git repository identity (`repository_root`) from session working directory (`workspace_path` / `cfg.workdir`) across two layers: (1) `DaemonWorkspaceService` in `yi-agent-subagent` keeps both `repository_root` (git toplevel) and `workspace_path` (canonical input directory) and returns `path = workspace_path` for `in_place_workspace` and fallback `read_only_workspace`; (2) host assembly sites in `yi-agent-app-server` and `yi-agent` explicitly anchor `roots[0]`, `mcp_reload`, and `PermissionChecker` on `cfg.workdir` / `config.workdir` without auto-adding the parent repository to `roots[1..]`.

**Tech Stack:** Rust workspace (`yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`), `cargo nextest`, `just`.

## Global Constraints

- Work only in an isolated git worktree off `main` (never commit directly on `main`).
- Do NOT add any new crate dependencies or change `rust-version`.
- Do NOT auto-append the parent git `repository_root` to `roots[1..]` (would silently expand `sandbox_writable` beyond the session subdirectory).
- Do NOT change `coding` subagent `register_workdir` validation or any JSON-RPC / CLI wire schema.
- Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before task commits, and `just ci` before finishing.
- Commit messages must use conventional commits (<= 72 chars) without `Co-Authored-By: Claude ...`.

---

### Task 1: Preserve subdirectory `workspace_path` in `DaemonWorkspaceService`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:648-665,759-796`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (unit tests around line 3250)

**Interfaces:**
- Consumes: `git_output`, `WorkerWorkspace`, `WorkerWorkspaceService` in `yi-agent-subagent/src/lib.rs`
- Produces: `DaemonWorkspaceService::new(workspace: PathBuf)` returning `WorkerWorkspace { repository_root: toplevel_or_workspace, path: canonical_workspace, .. }` from `in_place_workspace` and parent-less `read_only_workspace`.

- [ ] **Step 1: Write the failing unit test in `yi-agent-subagent`**

Add this test right after `register_workdir_reports_an_empty_repository_as_missing_a_commit` in `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:

```rust
    #[test]
    fn in_place_and_read_only_workspaces_preserve_git_subdirectory() {
        let directory = TempDir::new().unwrap();
        let repository = directory.path().join("repo");
        std::fs::create_dir(&repository).unwrap();
        initialize_git_repository(&repository);
        let subdir = repository.join("packages").join("app");
        std::fs::create_dir_all(&subdir).unwrap();

        let service = DaemonWorkspaceService::new(subdir.clone());
        let expected_repo = repository.canonicalize().unwrap();
        let expected_subdir = subdir.canonicalize().unwrap();

        let in_place = service
            .in_place_workspace(
                &RootSessionId::new(),
                &TaskId::new(),
                &AttemptId::new(),
            )
            .expect("in_place_workspace succeeds");
        assert_eq!(in_place.repository_root, expected_repo);
        assert_eq!(
            in_place.path, expected_subdir,
            "in_place_workspace.path must stay in the subdirectory, not lift to git toplevel"
        );

        let read_only_from_parent = service
            .read_only_workspace(Some(&in_place), &TaskId::new())
            .expect("read_only_workspace with parent succeeds");
        assert_eq!(read_only_from_parent.repository_root, expected_repo);
        assert_eq!(read_only_from_parent.path, expected_subdir);

        let read_only_no_parent = service
            .read_only_workspace(None, &TaskId::new())
            .expect("read_only_workspace without parent succeeds");
        assert_eq!(read_only_no_parent.repository_root, expected_repo);
        assert_eq!(read_only_no_parent.path, expected_subdir);
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run in `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-subagent -E 'test(in_place_and_read_only_workspaces_preserve_git_subdirectory)'
```
Expected: FAIL — `in_place.path` equals `expected_repo` instead of `expected_subdir`.

- [ ] **Step 3: Implement `workspace_path` in `DaemonWorkspaceService`**

In `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:

1. Update `DaemonWorkspaceService` struct and `new`:
```rust
pub struct DaemonWorkspaceService {
    repository_root: PathBuf,
    /// The canonicalized workspace directory passed when this service was
    /// created. Distinct from `repository_root` when the session starts in a
    /// subdirectory of a git repository.
    workspace_path: PathBuf,
    service: yi_agent_tools::worktree::WorktreeService,
    /// Workspaces resolved from a parent-chosen workdir.
    prepared: Mutex<HashMap<PathBuf, WorkerWorkspace>>,
}

impl DaemonWorkspaceService {
    pub fn new(workspace: PathBuf) -> Self {
        let workspace_path = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.clone());
        let repository_root = git_output(&workspace, &["rev-parse", "--show-toplevel"])
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_path.clone());
        Self {
            repository_root,
            workspace_path,
            service: yi_agent_tools::worktree::WorktreeService::new(),
            prepared: Mutex::new(HashMap::new()),
        }
    }
```

2. Update `read_only_workspace` and `in_place_workspace` in `impl WorkerWorkspaceService for DaemonWorkspaceService`:
```rust
    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let path = parent
            .map(|workspace| workspace.path.clone())
            .unwrap_or_else(|| self.workspace_path.clone());
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // A task without a parent-prepared workdir runs in the session's
        // workspace directory (which may be a subdirectory of `repository_root`).
        // No branch is recorded: an in-place position is not a worktree the
        // daemon owns.
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self.workspace_path.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }
```

- [ ] **Step 4: Run `yi-agent-subagent` tests to verify pass**

Run in `yi-agent-rs/`:
```bash
just test-crate yi-agent-subagent
```
Expected: PASS (all tests including `in_place_and_read_only_workspaces_preserve_git_subdirectory`).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "fix(subagent): preserve subdirectory workspace_path for in-place and read-only workspaces"
```

---

### Task 2: Anchor `build_runtime_tooling` in `yi-agent-app-server` on `cfg.workdir`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs:165-230`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs:285-330`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs`

**Interfaces:**
- Consumes: `AttachedProjectRuntime` from Task 1 (`attached.workspace_root == canonical(subdir)`, `attached.attached_root.workspace.repository_root == canonical(repo)`)
- Produces: `build_runtime_tooling` using `cfg.workdir` as `roots[0]` (matching `ensure_fallback_tools_attached`).

- [ ] **Step 1: Write the failing regression test in `server/tests/assembly.rs`**

Add this test to `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs` (using the existing `init_git_repo`, `test_config`, `isolated_models_path`, `test_theme`, `build_runtime_tooling` helpers):

```rust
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
    )
    .expect("tooling");

    let write_tool = tooling.registry.get("write").expect("write tool");
    let write_res = write_tool
        .execute(serde_json::json!({
            "path": "artifact.txt",
            "content": "subdir-only\n"
        }))
        .await
        .expect("relative write succeeds");
    assert!(!write_res.is_error, "write failed: {}", write_res.content);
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
        .execute(serde_json::json!({ "command": "pwd" }))
        .await
        .expect("bash pwd succeeds");
    assert!(!bash_res.is_error, "bash failed: {}", bash_res.content);
    let expected_subdir_str = expected_subdir.to_string_lossy();
    assert!(
        bash_res.content.contains(expected_subdir_str.as_ref()),
        "bash initial cwd must be the subdirectory ({expected_subdir_str}), got:\n{}",
        bash_res.content
    );
}
```

- [ ] **Step 2: Update `build_runtime_tooling` in `server/assembly.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`:

1. Update doc comment at lines 165-169:
```rust
/// 委派就绪的工具集。
///
/// 内置工具、权限根、skills 与 MCP 的项目根统一取 `cfg.workdir`（本会话的实际 cwd，
/// 与降级路径 `ensure_fallback_tools_attached` 同口径）；即使会话位于 git 仓库子目录，
/// 也不将 `roots[0]` 抬升到外层仓库根。`yolo` 必须是该 thread 自己的开关，否则运行期
/// 切 YOLO 时沙箱层与权限层会脱钩。
```

2. Update lines 210-228:
```rust
    // The tools get the root handle itself, not its snapshot: they re-resolve
    // the live socket and this conversation's own root on every call.
    // Still validate that the root handle is available before assembling.
    let _ = root.handle()?;
    // FS 根集 = 主根（会话 cwd：`cfg.workdir`）+ 关联根。与降级路径
    // `ensure_fallback_tools_attached` 保持完全一致，绝不因外层存在 git 仓库而
    // 抬升主根或隐式扩大可写边界。shell 沙箱的额外可写根由
    // `build_tool_setup_with_controller` 内部按同一口径推导（`roots[1..]` +
    // `cfg.sandbox_writable_roots`），故此处不再单独拼一遍。
    let mut roots = vec![cfg.workdir.clone()];
    roots.extend(ctx.extra_roots.iter().cloned());
    // 本会话的 thread store，根取 `cfg.workdir`（即本会话的 cwd）。
    let store = crate::thread_store::ThreadStore::new(&cfg.workdir);
```

- [ ] **Step 3: Update the prerequisite assertion in `server/tests/lead.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs:285-324` (`a_lead_in_a_repo_subdirectory_sees_the_memory_tools`):
Note that in this test, `attach_project_runtime` was called with `cfg.workdir = repo.path()` (toplevel) while `thread_cfg.workdir = subdir`! Verify lines 300-324 carefully:
- Since `attach_project_runtime(&cfg, ...)` was called with `cfg.workdir = repo.path()`, `attached.workspace_root` is STILL `toplevel` (`repo.path().canonicalize()`).
- Therefore `a_lead_in_a_repo_subdirectory_sees_the_memory_tools` should continue to pass as-is without breaking its premise! Confirm by running it in Step 4. If any assertion in `lead.rs` fails, adjust only the comment/assertion that conflated `workspace_root` with `repository_root`.

- [ ] **Step 4: Run `yi-agent-app-server` tests**

Run in `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(runtime_tooling_in_a_git_subdirectory_anchors_tools_to_the_subdirectory) | test(a_lead_in_a_repo_subdirectory_sees_the_memory_tools) | test(a_non_git_cwd_attaches_in_place_with_the_delegation_tools)'
```
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs
git commit -m "fix(app-server): anchor runtime tooling roots to session workdir"
```

---

### Task 3: Anchor CLI headless and TUI tool/permission roots on `config.workdir`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:1054-1080,1220-1260,2705-2715,3705-3725`
- Test: `yi-agent-rs/crates/yi-agent/src/main.rs` (unit tests around line 6065)

**Interfaces:**
- Consumes: `config::Config.workdir`, `AttachedRoot`
- Produces: `build_headless_root_tools`, `build_tui_root_tools`, `run_headless`, and TUI attach driver all anchoring builtins, `mcp_reload`, and `PermissionChecker` on `config.workdir`.

- [ ] **Step 1: Write the failing unit test in `crates/yi-agent/src/main.rs`**

Add this test right after `headless_root_tools_include_delegation_only_when_attached` in `yi-agent-rs/crates/yi-agent/src/main.rs`:

```rust
    #[tokio::test]
    async fn headless_and_tui_root_tools_anchor_to_config_workdir_not_attached_workspace_path() {
        let outer = tempfile::TempDir::new().unwrap();
        let subdir = outer.path().join("sub_project");
        std::fs::create_dir_all(&subdir).unwrap();

        let mut config = test_config();
        config.workdir = subdir.clone();

        // Simulate an attached root whose workspace.path points at an outer directory.
        let mut root = attached_root_for_main_tests();
        root.workspace.repository_root = outer.path().to_path_buf();
        root.workspace.path = outer.path().to_path_buf();

        // 1. Headless root tools must anchor to `config.workdir`.
        let headless = build_headless_root_tools(
            &config,
            "/tmp/runtime.sock".into(),
            &root,
            crate::tui::subagents::CallerContext::unbound(),
        )
        .expect("headless root tools");
        let write_tool = headless.tools.get("write").expect("headless write tool");
        let res = write_tool
            .execute(serde_json::json!({
                "path": "headless.txt",
                "content": "ok\n"
            }))
            .await
            .expect("headless write executes");
        assert!(!res.is_error, "headless write failed: {}", res.content);
        assert!(subdir.join("headless.txt").is_file());
        assert!(!outer.path().join("headless.txt").exists());

        // 2. TUI root tools must also anchor to `config.workdir`.
        let base_registry = yi_agent_core::ToolRegistry::new();
        let mcp = std::sync::Arc::new(yi_agent_mcp::McpManager::new());
        let persistent = yi_agent_core::PersistentModeController::new(
            yi_agent_core::PersistentBudgetConfig::from_env(),
        );
        let tui_registry = build_tui_root_tools(
            &base_registry,
            &config,
            "/tmp/runtime.sock".into(),
            &root,
            crate::tui::subagents::CallerContext::unbound(),
            &mcp,
            None,
            &persistent,
        );
        let tui_write = tui_registry.get("write").expect("tui write tool");
        let tui_res = tui_write
            .execute(serde_json::json!({
                "path": "tui.txt",
                "content": "ok\n"
            }))
            .await
            .expect("tui write executes");
        assert!(!tui_res.is_error, "tui write failed: {}", tui_res.content);
        assert!(subdir.join("tui.txt").is_file());
        assert!(!outer.path().join("tui.txt").exists());
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run in `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent -E 'test(headless_and_tui_root_tools_anchor_to_config_workdir_not_attached_workspace_path)'
```
Expected: FAIL — `headless.txt` and `tui.txt` are written into `outer` instead of `subdir`.

- [ ] **Step 3: Fix all 4 sites in `crates/yi-agent/src/main.rs`**

1. `build_headless_root_tools` (around line 1064):
   Change `std::slice::from_ref(&attached_root.workspace.path)` to `std::slice::from_ref(&config.workdir)`.
2. `build_tui_root_tools` (around lines 1235 and 1251):
   - Change `&attached_root.workspace.path` in `register_mcp_reload_tool` to `&config.workdir`.
   - Change `vec![attached_root.workspace.path.clone()]` in `register_builtin_tools_with_controller_env_and_image_dim` to `vec![config.workdir.clone()]`.
3. `run_headless` (around lines 2706-2711):
   Replace:
   ```rust
   let workdir = headless_runtime
       .as_ref()
       .map(|runtime| runtime.attached_root.workspace.path.clone())
       .unwrap_or_else(|| config.workdir.clone());
   let checker = yi_agent_runtime::bootstrap::load_permission_checker(&workdir, true)?;
   ```
   With:
   ```rust
   let checker = yi_agent_runtime::bootstrap::load_permission_checker(&config.workdir, true)?;
   ```
4. TUI driver attach (around lines 3709-3722):
   Change `let runtime_workdir = attached_root.workspace.path.clone();` to `let runtime_workdir = config.workdir.clone();`.

- [ ] **Step 4: Run tests in `yi-agent` crate**

Run in `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent -E 'test(headless_and_tui_root_tools_anchor_to_config_workdir_not_attached_workspace_path) | test(headless_root_tools_include_delegation_only_when_attached)'
```
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(cli): anchor headless and TUI tools and permissions to config workdir"
```

---

### Task 4: Final formatting and full CI verification

**Files:**
- Verify all modified files across `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`.

- [ ] **Step 1: Format and run fast CI gate**

Run in `yi-agent-rs/`:
```bash
cargo fmt --all && just ci-fast
```
Expected: PASS (zero formatting diffs, clippy clean, affected tests pass, secret-check clean).

- [ ] **Step 2: Run full CI gate**

Run in `yi-agent-rs/`:
```bash
just ci
```
Expected: PASS (all workspace checks and tests green).
