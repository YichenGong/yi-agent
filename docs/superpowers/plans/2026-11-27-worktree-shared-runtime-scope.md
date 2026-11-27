# Git Linked Worktree Shared Runtime Scope Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Resolve git linked worktrees (and their subdirectories) to the main repository's runtime directory and `project_key` so managed sessions in worktrees reuse the main repository's guardian/daemon and desktop lease instead of failing with `authority_denied`.

**Architecture:** Add a pure filesystem helper `runtime_project_root(project: &Path) -> PathBuf` in `yi-agent-lifecycle::scope` (no new dependencies, no `git` subprocess) that inspects `.git` files and `<gitdir>/commondir` to map linked worktrees back to the main checkout root while leaving normal repos, non-git dirs, bare repos, and submodules untouched. Wire `runtime_directory` and `resolve` through it, then delegate `yi-agent-subagent::attach::project_runtime_directory` and `yi-agent-app-server::rpc::kanban::wake_project_daemon_with_policy` to that single source of truth.

**Tech Stack:** Rust (`yi-agent-lifecycle`, `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`), `cargo test` / `just ci`.

## Global Constraints

- `yi-agent-lifecycle` must remain dependency-light (no `tokio`, no `rusqlite`, no `yi-agent-core`, no `git` subprocess spawning in production code).
- `YI_AGENT_RUNTIME_DIR` environment override must keep highest precedence in `runtime_directory`.
- Non-git directories, normal git repositories, bare repositories, and git submodules (no `commondir` file) must continue resolving to their own path unchanged.
- All changes must be committed in `.worktrees/worktree-shared-runtime-scope` on branch `fix/worktree-shared-runtime-scope`, formatted with `cargo fmt --all`, and verified with `just ci` before merging.

---

### Task 1: Resolve linked worktrees to the main repository root in `yi-agent-lifecycle`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`

**Interfaces:**
- Produces:
  - `pub fn runtime_project_root(project: &Path) -> PathBuf` in `yi_agent_lifecycle::scope`
  - Updated `pub fn runtime_directory(project: &Path) -> PathBuf` using `runtime_project_root`
  - Updated `pub fn resolve(runtime: &Path, project: &Path, instance_home: &Path) -> io::Result<RuntimeScope>` computing `project_key` from `runtime_project_root(project)`

- [ ] **Step 1: Write the failing unit tests in `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`**

Add tests inside the existing `#[cfg(test)] mod tests` block at the bottom of `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`:

```rust
    /// Creates a fake main repository + linked worktree layout on disk without
    /// invoking the `git` binary (testing the exact `.git` + `commondir` contract).
    fn make_linked_worktree_fixture(
        root: &Path,
        relative_gitdir: bool,
    ) -> (PathBuf, PathBuf) {
        let main_repo = root.join("main-repo");
        let worktree_admin = main_repo.join(".git/worktrees/card-1");
        std::fs::create_dir_all(&worktree_admin).unwrap();
        std::fs::write(worktree_admin.join("commondir"), "../..\n").unwrap();

        let worktree = main_repo.join(".worktrees/kanban/card-1");
        std::fs::create_dir_all(&worktree).unwrap();
        let gitdir_value = if relative_gitdir {
            "../../../.git/worktrees/card-1".to_string()
        } else {
            worktree_admin.display().to_string()
        };
        std::fs::write(worktree.join(".git"), format!("gitdir: {gitdir_value}\n")).unwrap();

        (main_repo, worktree)
    }

    #[test]
    fn linked_worktree_resolves_to_main_repository_root_for_absolute_and_relative_gitdir() {
        for relative in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (main_repo, worktree) = make_linked_worktree_fixture(dir.path(), relative);
            let expected = std::fs::canonicalize(&main_repo).unwrap();

            assert_eq!(
                runtime_project_root(&worktree),
                expected,
                "relative={relative}: worktree root should map to main repo"
            );

            let nested = worktree.join("crates/sub");
            std::fs::create_dir_all(&nested).unwrap();
            assert_eq!(
                runtime_project_root(&nested),
                expected,
                "relative={relative}: worktree subdir should map to main repo"
            );
        }
    }

    #[test]
    fn normal_repo_non_git_and_submodule_keep_their_own_root() {
        let dir = tempfile::tempdir().unwrap();

        // Plain non-git directory.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(runtime_project_root(&plain), plain);

        // Normal git repo (`.git` is a directory).
        let normal = dir.path().join("normal");
        std::fs::create_dir_all(normal.join(".git")).unwrap();
        assert_eq!(runtime_project_root(&normal), normal);

        // Submodule (`.git` file pointing to `.git/modules/<name>`, no `commondir`).
        let super_repo = dir.path().join("super");
        let module_gitdir = super_repo.join(".git/modules/sub");
        std::fs::create_dir_all(&module_gitdir).unwrap();
        let sub = super_repo.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        assert_eq!(runtime_project_root(&sub), sub);
    }

    #[test]
    fn main_repo_and_linked_worktree_resolve_to_identical_runtime_scope() {
        if std::env::var_os("YI_AGENT_RUNTIME_DIR").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (main_repo, worktree) = make_linked_worktree_fixture(dir.path(), false);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let main_rt = runtime_directory(&main_repo);
        let wt_rt = runtime_directory(&worktree);
        assert_eq!(
            canonicalize_allowing_missing(&main_rt).unwrap(),
            canonicalize_allowing_missing(&wt_rt).unwrap()
        );

        let main_scope = resolve(&main_rt, &main_repo, &home).unwrap();
        let wt_scope = resolve(&wt_rt, &worktree, &home).unwrap();
        assert_eq!(main_scope, wt_scope);
        assert_eq!(main_scope.conflict_with(&wt_scope), None);
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo test -p yi-agent-lifecycle --lib linked_worktree_resolves_to_main_repository_root
```
Expected: FAIL with `cannot find function runtime_project_root in this scope`.

- [ ] **Step 3: Implement `runtime_project_root` and wire `runtime_directory` and `resolve`**

In `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`:

1. Add `runtime_project_root`:
```rust
/// The repository root that owns the runtime scope for `project`.
///
/// For a git linked worktree (or any directory inside one), git writes a `.git`
/// file containing `gitdir: <path>` whose admin directory holds a `commondir`
/// file pointing back to the main repository's `.git` directory. Mapping linked
/// worktrees to that main repository root lets every worktree share the main
/// checkout's guardian, daemon and frontend lease instead of spawning an
/// unauthorized runtime per worktree.
///
/// Normal repositories (`.git` directory), non-git directories, bare
/// repositories, and git submodules (which have no `commondir` file) are
/// returned unchanged.
pub fn runtime_project_root(project: &Path) -> PathBuf {
    let start = canonicalize_allowing_missing(project).unwrap_or_else(|_| project.to_path_buf());
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = std::fs::metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return project.to_path_buf();
        }
        if meta.is_file() {
            return linked_worktree_main_root(dir, &dot_git)
                .unwrap_or_else(|| project.to_path_buf());
        }
    }
    project.to_path_buf()
}

fn linked_worktree_main_root(worktree_root: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(dot_git_file).ok()?;
    let first_line = content.lines().next()?.trim();
    let raw_gitdir = first_line.strip_prefix("gitdir:")?.trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree_root.join(gitdir_path)
    };
    let gitdir = canonicalize_allowing_missing(&gitdir).ok()?;

    // Only linked worktrees carry a `commondir` file; submodules do not.
    let commondir_raw = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let commondir_trimmed = commondir_raw.trim();
    if commondir_trimmed.is_empty() {
        return None;
    }
    let commondir_path = Path::new(commondir_trimmed);
    let common_dir = if commondir_path.is_absolute() {
        commondir_path.to_path_buf()
    } else {
        gitdir.join(commondir_path)
    };
    let common_dir = canonicalize_allowing_missing(&common_dir).ok()?;

    if common_dir.file_name() == Some(std::ffi::OsStr::new(".git")) {
        return common_dir.parent().map(Path::to_path_buf);
    }
    None
}
```

2. Update `resolve`:
```rust
pub fn resolve(runtime: &Path, project: &Path, instance_home: &Path) -> io::Result<RuntimeScope> {
    let runtime_dir = canonicalize_allowing_missing(runtime)?;
    let scope_project = runtime_project_root(project);
    let project_key = canonicalize_allowing_missing(&scope_project)?;
    let instance_home = canonicalize_allowing_missing(instance_home)?;

    // The key is the canonical runtime directory. It is a string rather than a
    // hash so a diagnostic can show which directory two clients disagree about.
    let key = runtime_dir.to_string_lossy().into_owned();
    Ok(RuntimeScope {
        key,
        runtime_dir,
        project_key: project_key.to_string_lossy().into_owned(),
        instance_home,
    })
}
```

3. Update `runtime_directory`:
```rust
pub fn runtime_directory(project: &Path) -> PathBuf {
    match std::env::var_os("YI_AGENT_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        Some(override_dir) => PathBuf::from(override_dir),
        None => runtime_project_root(project)
            .join(".yi-agent")
            .join("runtime"),
    }
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo test -p yi-agent-lifecycle
```
Expected: All tests in `yi-agent-lifecycle` PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs
git commit -m "fix(lifecycle): resolve git linked worktrees to main repository runtime scope"
```

---

### Task 2: Delegate `project_runtime_directory` and kanban wake path to `yi_agent_lifecycle::scope::runtime_directory`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs:105-115` and unit tests around `:1274-1290`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs:418-427`

**Interfaces:**
- Consumes: `yi_agent_lifecycle::scope::runtime_directory(&Path) -> PathBuf` (from Task 1)
- Produces: `yi_agent_subagent::attach::project_runtime_directory(&Path) -> PathBuf` delegating directly to `yi_agent_lifecycle::scope::runtime_directory`

- [ ] **Step 1: Write the failing unit test in `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`**

Add a test right after `two_projects_get_distinct_runtime_directories` in `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`:

```rust
    /// A git linked worktree must share the main repository's runtime directory
    /// so managed sessions in worktrees reuse the main checkout's guardian and
    /// frontend lease.
    #[test]
    fn a_git_linked_worktree_shares_its_main_repository_runtime_directory() {
        if std::env::var_os("YI_AGENT_RUNTIME_DIR").is_some() {
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        let main_repo = dir.path().join("repo");
        std::fs::create_dir_all(&main_repo).unwrap();

        let run_git = |cwd: &std::path::Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .expect("git must be installed for worktree test");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&main_repo, &["init", "-q"]);
        run_git(&main_repo, &["config", "user.email", "test@example.com"]);
        run_git(&main_repo, &["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("README.md"), "hello\n").unwrap();
        run_git(&main_repo, &["add", "README.md"]);
        run_git(&main_repo, &["commit", "-q", "-m", "init"]);

        let worktree = main_repo.join(".worktrees/kanban/card-1");
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "kanban/card-1",
                worktree.to_str().unwrap(),
            ],
        );

        let main_rt = std::fs::canonicalize(&main_repo)
            .unwrap()
            .join(".yi-agent/runtime");
        assert_eq!(project_runtime_directory(&worktree), main_rt);
        assert_eq!(
            yi_agent_lifecycle::scope::canonicalize_allowing_missing(
                &project_runtime_directory(&main_repo)
            )
            .unwrap(),
            yi_agent_lifecycle::scope::canonicalize_allowing_missing(
                &project_runtime_directory(&worktree)
            )
            .unwrap()
        );
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo test -p yi-agent-subagent --lib a_git_linked_worktree_shares_its_main_repository_runtime_directory
```
Expected: FAIL because `project_runtime_directory` currently returns `<worktree>/.yi-agent/runtime`.

- [ ] **Step 3: Delegate `project_runtime_directory` and update `kanban.rs`**

1. In `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`:
```rust
/// The project-local runtime directory. The TUI's slash commands, the CLI,
/// the app-server and the desktop shell all resolve through `yi-agent-lifecycle`
/// so they cannot disagree — including for git linked worktrees, which share
/// their main repository's runtime scope.
pub fn project_runtime_directory(workdir: &Path) -> PathBuf {
    yi_agent_lifecycle::scope::runtime_directory(workdir)
}
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`, replace:
```rust
let runtime_dir = project.join(".yi-agent").join("runtime");
```
with:
```rust
let runtime_dir = yi_agent_subagent::attach::project_runtime_directory(project);
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo test -p yi-agent-subagent --lib project_runtime_directory && \
cargo test -p yi-agent-subagent --lib a_git_linked_worktree_shares_its_main_repository_runtime_directory && \
cargo test -p yi-agent-app-server --lib kanban
```
Expected: All PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/attach.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git commit -m "fix(subagent): delegate project_runtime_directory to lifecycle scope resolver"
```

---

### Task 3: Add real-git linked worktree scope agreement integration test and run full verification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs`

**Interfaces:**
- Consumes: `yi_agent_lifecycle::scope::{runtime_directory, resolve}` and `yi_agent_subagent::attach::project_runtime_directory`

- [ ] **Step 1: Add integration test right after `a_symlinked_project_path_resolves_to_the_same_scope`**

In `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs`:

```rust
/// A git linked worktree must resolve to the same runtime scope as its main
/// checkout so a managed session opened inside a worktree reuses the main
/// repository's guardian, daemon and frontend lease instead of spawning an
/// unauthorized runtime and failing with `authority_denied`.
#[test]
fn a_git_linked_worktree_resolves_to_the_same_scope_as_main_repo() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let main_repo = dir.path().join("repo");
    let instance_home = dir.path().join("instance");
    std::fs::create_dir_all(&main_repo)?;
    std::fs::create_dir_all(&instance_home)?;

    let run_git = |cwd: &std::path::Path, args: &[&str]| -> anyhow::Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    run_git(&main_repo, &["init", "-q"])?;
    run_git(&main_repo, &["config", "user.email", "test@example.com"])?;
    run_git(&main_repo, &["config", "user.name", "Test"])?;
    std::fs::write(main_repo.join("file.txt"), "v1\n")?;
    run_git(&main_repo, &["add", "file.txt"])?;
    run_git(&main_repo, &["commit", "-q", "-m", "initial"])?;

    let worktree = main_repo.join(".worktrees/kanban/card-1");
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "kanban/card-1",
            worktree.to_str().unwrap(),
        ],
    )?;

    let main_runtime = yi_agent_lifecycle::scope::runtime_directory(&main_repo);
    let wt_runtime = yi_agent_lifecycle::scope::runtime_directory(&worktree);
    let main_scope =
        yi_agent_lifecycle::scope::resolve(&main_runtime, &main_repo, &instance_home)?;
    let wt_scope = yi_agent_lifecycle::scope::resolve(&wt_runtime, &worktree, &instance_home)?;

    assert_eq!(main_scope.key, wt_scope.key);
    assert_eq!(main_scope.runtime_dir, wt_scope.runtime_dir);
    assert_eq!(main_scope.project_key, wt_scope.project_key);
    assert_eq!(main_scope.conflict_with(&wt_scope), None);
    Ok(())
}
```

- [ ] **Step 2: Run the integration test**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo test -p yi-agent --test managed_production_integration a_git_linked_worktree_resolves_to_the_same_scope_as_main_repo
```
Expected: PASS.

- [ ] **Step 3: Format and run `just test-affected` / `just ci`**

Run (from `.worktrees/worktree-shared-runtime-scope/yi-agent-rs`):
```bash
cargo fmt --all && just ci
```
Expected: All CI gates pass.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs
git commit -m "test(managed): verify git linked worktrees share main repo runtime scope"
```
