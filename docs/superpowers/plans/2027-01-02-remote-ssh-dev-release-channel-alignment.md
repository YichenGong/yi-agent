# Remote SSH Dev/Release Channel Alignment & Local Dev Cross-Build Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enforce strict `dev` vs `release` remote binary channel isolation so `dev` desktop builds never fall back to GitHub Release tarballs, automatically cross-compile clean committed local dev binaries with real-time UI build progress, and fail fast with `remote_dev_binary_unavailable` when local cross-building is impossible.

**Architecture:** `desktop/src-tauri/build.rs` injects compile-time git metadata (`YI_AGENT_DEV_GIT_SHA`, `YI_AGENT_DEV_GIT_DIRTY`, `YI_AGENT_DEV_REPO_ROOT`) only for `dev` builds. `remote::profile::RemoteChannel` separates `Release` from `Dev` (distinguishing safe remote directory segment `dir_key` from exact `--version` string `expected_version`). A new `remote::dev_build` module handles local dev binary resolution, clean-commit pre-flight guards, local dev cache (`~/.yi-agent/remote-dev/`), and `cargo zigbuild` / `cargo build` execution with streaming stderr progress + 1-second heartbeat emitted via `InstallEvent::BuildProgress` → `InstallProgress.detail` to `InstallProgressBar`, `RemoteSettings`, and `ThreadSidebar`.

**Tech Stack:** Rust (`desktop/src-tauri`), Tauri v2, TypeScript / React / Vitest (`desktop/src`), `just` (`yi-agent-rs/justfile`), `cargo-zigbuild` + `zig`.

## Global Constraints

- **Strict channel isolation:** `release` desktop builds install `release` remote binaries from GitHub Releases; `dev` desktop builds install `dev` remote binaries matching their exact committed short git SHA and **never** initiate HTTP downloads or touch `~/.yi-agent/remote-cache`.
- **No GitHub dev publishing & no CI workflow changes:** Dev remote binaries are strictly developer-local.
- **Clean commits only (no `-dirty`):** Refuse automatic cross-building and same-arch sidecar reuse if the running desktop app was built dirty (`YI_AGENT_DEV_GIT_DIRTY == "1"`) or if the local repository has uncommitted tracked changes or a different `HEAD` SHA.
- **Manual override escape hatch:** If `server.binary_version` is explicitly configured in `remote.json`, resolve it as `RemoteChannel::Release { version }` (existing behavior).
- **Safe remote path segment:** `dir_key` must satisfy `version_is_safe` (only `[A-Za-z0-9._-]`, no `+`, no `..`, digit-prefixed so remote old-version pruning works): `<wrapper_version>-dev-<sha>`. Exact `--version` comparison uses `expected_version`: `<wrapper_version>-dev+<sha>`.
- **Dedicated error code:** Map dev binary resolution/build failures to `errorCode = "remote_dev_binary_unavailable"` while preserving `host_key_untrusted` priority when SSH probing fails.
- **Local dev cache retention:** Store built dev binaries at `<home>/remote-dev/<dir_key>/<target>/yi-agent` atomically (`0755` + rename) and retain at most the **3 most recent** `<dir_key>` directories.
- **Real-time UI build progress:** Stream cargo stderr `Compiling <crate> v<ver>` lines + 1s elapsed heartbeat via `InstallProgress.detail`; render indeterminate pulsing bar + `detail` text in both `RemoteSettings` and `ThreadSidebar` without displaying `"0 B"`.
- **Verification gates:** Run `just desktop-rust-check` and `just desktop-check` from `yi-agent-rs/` (and `just ci-fast` if workspace Rust files changed).

---

### Task 1: Build-Time Dev Git Metadata & `RemoteChannel` Model

**Files:**
- Modify: `desktop/src-tauri/build.rs:59-109`
- Modify: `desktop/src-tauri/src/remote/profile.rs:85-115, 250-293`
- Modify: `desktop/src-tauri/src/remote/probe.rs:260-292`

**Interfaces:**
- Consumes: `desktop/src-tauri/build.rs` compile-time env vars `YI_AGENT_BUILD_KIND`, `YI_AGENT_WRAPPER_VERSION`, `YI_AGENT_DEV_GIT_SHA`, `YI_AGENT_DEV_GIT_DIRTY`, `YI_AGENT_DEV_REPO_ROOT`.
- Produces:
  - `pub enum RemoteChannel { Release { version: String }, Dev { dir_key: String, expected_version: String, git_sha: Option<String>, desktop_dirty: bool } }` in `crate::remote::profile`
  - `impl RemoteChannel { pub fn dir_key(&self) -> &str; pub fn expected_version(&self) -> &str; pub fn is_dev(&self) -> bool; }`
  - `pub fn resolve_remote_channel(configured: Option<&str>, build_kind: &str, wrapper_version: &str, git_sha: Option<&str>, desktop_dirty: bool) -> RemoteChannel`
  - `pub fn resolve_server_channel(configured: Option<&str>) -> RemoteChannel` (reads compile-time env vars)

- [ ] **Step 1: Write failing unit tests for `RemoteChannel` and dev `--version` matching**

Add the following tests to the `#[cfg(test)] mod tests` block in `desktop/src-tauri/src/remote/profile.rs`:

```rust
    #[test]
    fn resolve_remote_channel_release_uses_default_version() {
        let ch = resolve_remote_channel(None, "release", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Release {
                version: DEFAULT_BINARY_VERSION.to_string(),
            }
        );
        assert!(!ch.is_dev());
        assert_eq!(ch.dir_key(), DEFAULT_BINARY_VERSION);
        assert_eq!(ch.expected_version(), DEFAULT_BINARY_VERSION);
        assert!(version_is_safe(ch.dir_key()));
    }

    #[test]
    fn resolve_remote_channel_dev_with_sha_builds_safe_dir_key_and_expected_version() {
        let ch = resolve_remote_channel(None, "dev", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Dev {
                dir_key: "0.1.31-dev-797f59856".to_string(),
                expected_version: "0.1.31-dev+797f59856".to_string(),
                git_sha: Some("797f59856".to_string()),
                desktop_dirty: false,
            }
        );
        assert!(ch.is_dev());
        assert!(version_is_safe(ch.dir_key()));
        assert!(ch.dir_key().starts_with(|c: char| c.is_ascii_digit()));
    }

    #[test]
    fn resolve_remote_channel_dev_without_sha_uses_nogit() {
        let ch = resolve_remote_channel(None, "dev", "0.1.31", None, true);
        assert_eq!(
            ch,
            RemoteChannel::Dev {
                dir_key: "0.1.31-dev-nogit".to_string(),
                expected_version: "0.1.31+nogit".to_string(),
                git_sha: None,
                desktop_dirty: true,
            }
        );
        assert!(version_is_safe(ch.dir_key()));
    }

    #[test]
    fn resolve_remote_channel_explicit_override_beats_dev_mode() {
        let ch = resolve_remote_channel(Some(" 0.1.30 "), "dev", "0.1.31", Some("797f59856"), false);
        assert_eq!(
            ch,
            RemoteChannel::Release {
                version: "0.1.30".to_string(),
            }
        );
        assert!(!ch.is_dev());
    }
```

And add this test to `#[cfg(test)] mod tests` in `desktop/src-tauri/src/remote/probe.rs`:

```rust
    #[test]
    fn dev_expected_version_matches_only_exact_clean_commit() {
        let expected = "0.1.31-dev+797f59856";
        assert!(version_matches("yi-agent 0.1.31-dev+797f59856", expected));
        assert!(!version_matches("yi-agent 0.1.31", expected));
        assert!(!version_matches("yi-agent 0.1.31-dev+aaaaaaaaa", expected));
        assert!(!version_matches("yi-agent 0.1.31-dev+797f59856-dirty", expected));

        let output = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31-dev+797f59856-dirty\n";
        let probe = parse_probe(output, expected).unwrap();
        assert!(!probe.version_installed);
        assert_eq!(
            probe.reported_version.as_deref(),
            Some("0.1.31-dev+797f59856-dirty")
        );
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::profile::tests::resolve_remote_channel`
Expected: FAIL with compile error (`cannot find function resolve_remote_channel` / `RemoteChannel`).

- [ ] **Step 3: Implement `build.rs` dev git metadata and `RemoteChannel` in `profile.rs`**

In `desktop/src-tauri/build.rs`, add helper `git_output(repo_root: &Path, args: &[&str]) -> Option<String>` and emit the 3 compile-time env vars right after `YI_AGENT_WRAPPER_VERSION`:

```rust
    if kind == "dev" {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let repo_root = Path::new(&manifest_dir).join("../..");
        if let Some(git_dir) = git_output(&repo_root, &["rev-parse", "--absolute-git-dir"]) {
            for rel in ["HEAD", "index"] {
                let p = Path::new(&git_dir).join(rel);
                if p.exists() {
                    println!("cargo:rerun-if-changed={}", p.display());
                }
            }
        }
        let sha = git_output(&repo_root, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
        let dirty = git_output(
            &repo_root,
            &["status", "--porcelain", "--untracked-files=no"],
        )
        .is_some_and(|s| !s.trim().is_empty());
        let canonical_root = std::fs::canonicalize(&repo_root)
            .unwrap_or(repo_root)
            .to_string_lossy()
            .into_owned();
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_SHA={sha}");
        println!(
            "cargo:rustc-env=YI_AGENT_DEV_GIT_DIRTY={}",
            if dirty { "1" } else { "0" }
        );
        println!("cargo:rustc-env=YI_AGENT_DEV_REPO_ROOT={canonical_root}");
    } else {
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_SHA=");
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_DIRTY=0");
        println!("cargo:rustc-env=YI_AGENT_DEV_REPO_ROOT=");
    }
```

With helper:

```rust
fn git_output(repo_root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
```

In `desktop/src-tauri/src/remote/profile.rs`, add `RemoteChannel`, `resolve_remote_channel`, and `resolve_server_channel`:

```rust
/// 远端二进制的通道与版本描述：严格区分 `release` 与 `dev`，防止 dev 桌面端
/// 静默回退去下载不兼容的 GitHub Release。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteChannel {
    /// 正式版（或用户在 `remote.json` 里显式覆盖的 `binary_version`）。
    Release { version: String },
    /// 开发版：锁定当前桌面端编译时的已提交 commit SHA，绝不走 GitHub Release 下载。
    Dev {
        /// 安全的目录段（不含 `+`），如 `0.1.31-dev-797f59856`。
        dir_key: String,
        /// 远端 `yi-agent --version` 必须精确匹配的字符串，如 `0.1.31-dev+797f59856`。
        expected_version: String,
        /// 编译时短 commit SHA。
        git_sha: Option<String>,
        /// 当前桌面端二进制自身是否构建自脏工作区。
        desktop_dirty: bool,
    },
}

impl RemoteChannel {
    pub fn dir_key(&self) -> &str {
        match self {
            RemoteChannel::Release { version } => version,
            RemoteChannel::Dev { dir_key, .. } => dir_key,
        }
    }

    pub fn expected_version(&self) -> &str {
        match self {
            RemoteChannel::Release { version } => version,
            RemoteChannel::Dev {
                expected_version, ..
            } => expected_version,
        }
    }

    pub fn is_dev(&self) -> bool {
        matches!(self, RemoteChannel::Dev { .. })
    }
}

pub fn resolve_remote_channel(
    configured: Option<&str>,
    build_kind: &str,
    wrapper_version: &str,
    git_sha: Option<&str>,
    desktop_dirty: bool,
) -> RemoteChannel {
    if let Some(explicit) = configured.map(str::trim).filter(|v| !v.is_empty()) {
        return RemoteChannel::Release {
            version: explicit.to_string(),
        };
    }
    if build_kind != "dev" {
        return RemoteChannel::Release {
            version: DEFAULT_BINARY_VERSION.to_string(),
        };
    }
    match git_sha.map(str::trim).filter(|v| !v.is_empty()) {
        Some(sha) => RemoteChannel::Dev {
            dir_key: format!("{wrapper_version}-dev-{sha}"),
            expected_version: format!("{wrapper_version}-dev+{sha}"),
            git_sha: Some(sha.to_string()),
            desktop_dirty,
        },
        None => RemoteChannel::Dev {
            dir_key: format!("{wrapper_version}-dev-nogit"),
            expected_version: format!("{wrapper_version}+nogit"),
            git_sha: None,
            desktop_dirty,
        },
    }
}

pub fn resolve_server_channel(configured: Option<&str>) -> RemoteChannel {
    let sha = option_env!("YI_AGENT_DEV_GIT_SHA").filter(|v| !v.is_empty());
    let dirty = option_env!("YI_AGENT_DEV_GIT_DIRTY") == Some("1");
    resolve_remote_channel(
        configured,
        env!("YI_AGENT_BUILD_KIND"),
        env!("YI_AGENT_WRAPPER_VERSION"),
        sha,
        dirty,
    )
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::profile remote::probe`
Expected: PASS (all profile and probe tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/build.rs desktop/src-tauri/src/remote/profile.rs desktop/src-tauri/src/remote/probe.rs
git commit -m "feat(remote): add build-time dev git metadata and RemoteChannel model"
```

---

### Task 2: Local Dev Artifact Cache & Automatic Cross-Build Engine (`remote/dev_build.rs`)

**Files:**
- Create: `desktop/src-tauri/src/remote/dev_build.rs`
- Modify: `desktop/src-tauri/src/remote/mod.rs:6-17`

**Interfaces:**
- Consumes: `crate::remote::profile::RemoteChannel`, `crate::remote::install::InstallEvent` (via callback `&dyn Fn(&'static str, String)` or `&dyn Fn(DevBuildProgress)` so `dev_build` stays decoupled from `install.rs` or consumes `InstallEvent` directly).
- Produces:
  - `pub enum DevBuildError { DesktopBuiltDirty, MissingGitSha, RepoNotFound(PathBuf), CommitMismatch { expected: String, actual: String }, DirtyWorkingTree(PathBuf), ToolchainMissing { tool: String, hint: String }, BuildFailed { target: String, stderr_tail: String }, Io(String) }`
  - `pub struct DevBuildSpec<'a> { pub dir_key: &'a str, pub git_sha: Option<&'a str>, pub desktop_dirty: bool }`
  - `pub struct DevBuildProgress { pub mode: &'static str, pub detail: String }`
  - `pub fn dev_cache_path(home: &Path, dir_key: &str, target: &str) -> PathBuf`
  - `pub fn prune_dev_cache(home: &Path, keep_dir_key: &str, keep_count: usize) -> std::io::Result<Vec<PathBuf>>`
  - `pub fn augmented_path(inherited: Option<&str>, user_home: Option<&Path>) -> String`
  - `pub struct CargoProgressParser` with `feed_line(&mut self, line: &str) -> Option<String>`, `current_detail(&self, elapsed_secs: u64) -> String`, `stderr_tail(&self) -> String`
  - `pub fn resolve_dev_binary(home: &Path, spec: &DevBuildSpec<'_>, target: &str, from: Option<&Path>, sidecar: Option<&Path>, on_stage: &dyn Fn(&'static str), on_progress: &dyn Fn(DevBuildProgress)) -> Result<PathBuf, DevBuildError>`

- [ ] **Step 1: Write `desktop/src-tauri/src/remote/dev_build.rs` with failing-first unit tests**

Create `desktop/src-tauri/src/remote/dev_build.rs` containing the types, pure helpers, build orchestration, and unit tests. Register `pub mod dev_build;` in `desktop/src-tauri/src/remote/mod.rs`.

Key implementation details required in `dev_build.rs`:
1. **Cache & pruning**:
   - `dev_cache_path(home, dir_key, target)` → `home.join("remote-dev").join(dir_key).join(target).join("yi-agent")`
   - `prune_dev_cache(home, keep_dir_key, keep_count)` → mirrors `cache::prune_keeping_recent` over `home.join("remote-dev")`, keeping `keep_dir_key` + `keep_count.saturating_sub(1)` newest digit-prefixed directories (caller passes `keep_count = 3`).
   - Atomic install into cache: create parent dirs, write to `.yi-agent.tmp-<uuid>`, set Unix mode `0o755`, `std::fs::rename`.
2. **Augmented `PATH` for macOS GUI `.app` bundles**:
   - `augmented_path(inherited, user_home)`: prepend `[user_home/.cargo/bin, user_home/.local/bin, /opt/homebrew/bin, /usr/local/bin]` (skipping duplicates and empty entries) ahead of inherited `PATH` segments, joined with platform separator (`:` on Unix, `;` on Windows).
   - `find_in_path(bin_name, path_env)` checks each segment for an existing file (`bin_name` / `bin_name.exe` on Windows).
3. **Cargo stderr parser (`CargoProgressParser`)**:
   - Retains a `VecDeque<String>` capped at 12 non-empty lines for `stderr_tail()`.
   - Parses trimmed lines starting with `"Compiling "` (extracts crate name as 2nd whitespace token, increments `compiled_count`, sets `current_crate = Some(name)`).
   - Detects `"Finished "` (sets `finishing = true`).
   - `current_detail(elapsed_secs)`:
     - If `finishing`: `format!("finishing ({} crates, {elapsed_secs}s)", self.compiled_count)`
     - Else if `let Some(crate_name) = &self.current_crate`: `format!("{crate_name} ({}, {elapsed_secs}s)", self.compiled_count)`
     - Else: `format!("preparing ({elapsed_secs}s)")`
4. **Pre-flight validation & priority order (`resolve_dev_binary_with_runner`)**:
   - Keep an injectable internal function `resolve_dev_binary_with<F>(...)` so unit tests can verify exact priority order (`from` > `YI_AGENT_REMOTE_DEV_BIN` > clean same-arch `sidecar` > `remote-dev` cache > cross-build) and every pre-flight guard without invoking real `cargo`.
   - Pre-flight guards before cross-build:
     1. `spec.desktop_dirty` → `Err(DevBuildError::DesktopBuiltDirty)`
     2. `spec.git_sha` is `None` or empty → `Err(DevBuildError::MissingGitSha)`
     3. Repo root (`std::env::var("YI_AGENT_DEV_REPO_ROOT")` fallback to `option_env!("YI_AGENT_DEV_REPO_ROOT")`): verify `<repo>/yi-agent-rs/Cargo.toml` exists → else `Err(DevBuildError::RepoNotFound)`
     4. `git rev-parse --short HEAD` == `expected_sha` → else `Err(DevBuildError::CommitMismatch { expected, actual })`
     5. `git status --porcelain --untracked-files=no` is empty → else `Err(DevBuildError::DirtyWorkingTree(repo_root))`
     6. Toolchain checks in augmented `PATH`:
        - `cargo` present → else `ToolchainMissing { tool: "cargo", ... }`
        - If `rustup` present: `rustup target list --installed` contains `target` → else `ToolchainMissing { tool: format!("rustup target {target}"), hint: format!("rustup target add {target}") }`
        - If `needs_zigbuild(target)` (`target.contains("linux") && !cfg!(target_os = "linux")`): verify `cargo-zigbuild` and `zig` exist in augmented `PATH` → else `ToolchainMissing` with hint `format!("brew install zig && cargo install cargo-zigbuild --locked && rustup target add {target}")`
5. **Serialized build execution + live stderr streaming + 1s heartbeat**:
   - Process-wide mutex map keyed by `(dir_key.to_string(), target.to_string())`; re-check `dev_cache_path` after acquiring lock.
   - Emit `on_stage("building")`.
   - Spawn `cargo` in `<repo>/yi-agent-rs` with augmented `PATH`, `CARGO_TERM_PROGRESS_WHEN=never`, `Stdio::null()` for stdin/stdout, `Stdio::piped()` for stderr:
     - Args if `needs_zigbuild(target)`: `["zigbuild", "--release", "--target", target, "-p", "yi-agent", "--bin", "yi-agent"]`, `mode = "zigbuild"`
     - Args otherwise: `["build", "--release", "--target", target, "-p", "yi-agent", "--bin", "yi-agent"]`, `mode = "cargo"`
   - Spawn a reader thread over `BufReader::new(stderr)` sending lines into an `mpsc::channel::<String>()`.
   - Main thread loops with `rx.recv_timeout(Duration::from_secs(1))`:
     - On `Ok(line)`: feed `parser.feed_line(&line)` and emit `on_progress(DevBuildProgress { mode, detail: parser.current_detail(started.elapsed().as_secs()) })`.
     - On `Err(RecvTimeoutError::Timeout)`: emit heartbeat `on_progress(DevBuildProgress { mode, detail: parser.current_detail(started.elapsed().as_secs()) })`.
     - On `Err(RecvTimeoutError::Disconnected)`: break and `child.wait()`.
   - Verify exit status success → else `Err(DevBuildError::BuildFailed { target, stderr_tail: parser.stderr_tail() })`.
   - Locate built binary at `<target_dir>/<target>/release/yi-agent` (`CARGO_TARGET_DIR` if set, else `<repo>/yi-agent-rs/target`), copy atomically into `dev_cache_path(home, dir_key, target)`, call `let _ = prune_dev_cache(home, dir_key, 3);`, return `Ok(cached_path)`.

Unit tests to include in `desktop/src-tauri/src/remote/dev_build.rs`:
- `priority_prefers_explicit_from_over_env_sidecar_cache_and_build`
- `priority_uses_env_override_before_sidecar_and_cache`
- `priority_uses_clean_sidecar_before_cache_but_skips_when_desktop_dirty`
- `priority_uses_dev_cache_before_invoking_build`
- `preflight_rejects_dirty_desktop_and_missing_sha`
- `preflight_rejects_commit_mismatch_and_dirty_working_tree` (using a real temporary `git init` repo with `tempfile::TempDir`)
- `augmented_path_prepends_standard_dirs_without_duplicates`
- `cargo_progress_parser_counts_crates_tracks_finishing_and_caps_tail_at_12_lines`
- `prune_dev_cache_keeps_three_most_recent_dirs`

- [ ] **Step 2: Run unit tests for `remote::dev_build`**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::dev_build`
Expected: PASS (all `dev_build` unit tests green).

- [ ] **Step 3: Commit**

```bash
git add desktop/src-tauri/src/remote/dev_build.rs desktop/src-tauri/src/remote/mod.rs
git commit -m "feat(remote): add local dev binary cache and cross-build engine"
```

---

### Task 3: Wire `RemoteChannel`, `InstallProgress.detail`, and `remote_dev_binary_unavailable` into `install.rs` & `bridge.rs`

**Files:**
- Modify: `desktop/src-tauri/src/remote/install.rs:402-408`
- Modify: `desktop/src-tauri/src/bridge.rs:14, 56-165, 985-1015, 1770-1920, 2020-2150, 2205-2215, 2384-2400, 2610-2640, 3089-3120`

**Interfaces:**
- Consumes: `RemoteChannel`, `resolve_server_channel` (Task 1), `dev_build::{resolve_dev_binary, DevBuildError, DevBuildProgress, DevBuildSpec}` (Task 2).
- Produces:
  - `InstallEvent::BuildProgress { mode: &'static str, detail: String }` in `crate::remote::install`
  - `InstallProgress { ..., pub detail: Option<String> }` (serialized as camelCase `detail`, omitted when `None`)
  - Error code `"remote_dev_binary_unavailable"` on `SlotState::Disconnected` status payloads
  - `remote_list` returning `"defaultBinaryVersion": resolve_server_channel(None).expected_version()`

- [ ] **Step 1: Write failing tests in `desktop/src-tauri/src/bridge.rs`**

Add unit tests to `#[cfg(test)] mod tests` in `desktop/src-tauri/src/bridge.rs`:

```rust
    #[test]
    fn install_progress_serializes_detail_only_when_present() {
        let with_detail = InstallProgress {
            transferred_bytes: 0,
            total_bytes: None,
            bytes_per_sec: None,
            resumed: None,
            mode: Some("zigbuild".to_string()),
            detail: Some("yi-agent-app-server (18, 12s)".to_string()),
        };
        let v = serde_json::to_value(&with_detail).unwrap();
        assert_eq!(v["detail"], "yi-agent-app-server (18, 12s)");
        assert_eq!(v["mode"], "zigbuild");

        let without_detail = InstallProgress {
            transferred_bytes: 100,
            total_bytes: Some(200),
            bytes_per_sec: None,
            resumed: None,
            mode: None,
            detail: None,
        };
        let v2 = serde_json::to_value(&without_detail).unwrap();
        assert!(v2.get("detail").is_none(), "{v2}");
    }

    #[test]
    fn progress_throttle_emits_building_detail_after_interval() {
        let mut throttle = ProgressThrottle::starting_at("probing");
        let t0 = Instant::now();
        assert!(throttle.should_emit_at(t0, "building", None));

        let p1 = InstallProgress {
            transferred_bytes: 0,
            total_bytes: None,
            bytes_per_sec: None,
            resumed: None,
            mode: Some("zigbuild".to_string()),
            detail: Some("serde (1, 1s)".to_string()),
        };
        // First progress frame of stage always emits.
        assert!(throttle.should_emit_at(t0 + Duration::from_millis(10), "building", Some(&p1)));

        let p2 = InstallProgress {
            detail: Some("tokio (2, 1s)".to_string()),
            ..p1.clone()
        };
        // Within 150ms throttle window: suppressed.
        assert!(!throttle.should_emit_at(t0 + Duration::from_millis(50), "building", Some(&p2)));
        // After 150ms throttle window: emitted.
        assert!(throttle.should_emit_at(t0 + Duration::from_millis(200), "building", Some(&p2)));
    }

    #[test]
    fn ensure_installed_error_code_prioritizes_host_key_then_dev_unavailable() {
        assert_eq!(
            install_error_code(&EnsureInstallError::Other(
                "Host key verification failed.".to_string()
            )),
            Some("host_key_untrusted".to_string())
        );
        assert_eq!(
            install_error_code(&EnsureInstallError::DevUnavailable(
                "dirty working tree".to_string()
            )),
            Some("remote_dev_binary_unavailable".to_string())
        );
        assert_eq!(
            install_error_code(&EnsureInstallError::Other("network timeout".to_string())),
            None
        );
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml bridge::tests::install_progress_serializes_detail_only_when_present`
Expected: FAIL with compile error (`struct InstallProgress has no field named detail`, `EnsureInstallError` not found).

- [ ] **Step 3: Update `install.rs` and `bridge.rs`**

1. In `desktop/src-tauri/src/remote/install.rs`, add `BuildProgress` variant to `InstallEvent`:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    Stage(&'static str),
    Progress(crate::remote::transfer::TransferProgress),
    BuildProgress {
        mode: &'static str,
        detail: String,
    },
}
```
2. In `desktop/src-tauri/src/bridge.rs`:
   - Add `#[serde(skip_serializing_if = "Option::is_none")] pub detail: Option<String>` to `InstallProgress`.
   - In `install_progress_reporter`:
     - For `InstallEvent::Progress(transfer)`: set `detail: None`.
     - For `InstallEvent::BuildProgress { mode, detail }`: build `InstallProgress { transferred_bytes: 0, total_bytes: None, bytes_per_sec: None, resumed: None, mode: Some(mode.to_string()), detail: Some(detail) }`, pass through `throttle.should_emit(&stage, Some(&progress))`, and emit `SlotState::Installing { stage, progress: Some(progress) }`.
   - Introduce internal `EnsureInstallError`:
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq)]
     enum EnsureInstallError {
         DevUnavailable(String),
         Other(String),
     }
     impl EnsureInstallError {
         fn message(&self) -> &str {
             match self {
                 Self::DevUnavailable(m) | Self::Other(m) => m,
             }
         }
     }
     fn install_error_code(err: &EnsureInstallError) -> Option<String> {
         if is_host_key_error(err.message()) {
             Some("host_key_untrusted".to_string())
         } else if matches!(err, EnsureInstallError::DevUnavailable(_)) {
             Some("remote_dev_binary_unavailable".to_string())
         } else {
             None
         }
     }
     ```
   - Refactor `ensure_installed` to take `channel: &RemoteChannel` and return `Result<Option<String>, EnsureInstallError>`:
     - When `channel` is `RemoteChannel::Release { version }`: run existing parallel probe + `prep_download_lock` + `download_verified_with_progress` + `install_for_server` pipeline unchanged, wrapping `Err(e)` in `EnsureInstallError::Other(e)`.
     - When `channel` is `RemoteChannel::Dev { dir_key, expected_version, git_sha, desktop_dirty }`:
       1. Probe remote host with `run_probe_command(server, dir_key, mux.as_deref()).map_err(EnsureInstallError::Other)?` (no parallel GitHub download thread).
       2. Parse with `parse_probe(&output, expected_version).map_err(EnsureInstallError::Other)?`.
       3. If `from.is_none() && !force_reinstall && probe.version_installed`: return `Ok(Some(probe.target.to_string()))`.
       4. Resolve same-arch clean sidecar candidate: if `!*desktop_dirty && current_host_target() == Some(probe.target)` then `resolve_sidecar_path("yi-agent").ok().filter(|p| p.is_file())` else `None`.
       5. Call `crate::remote::dev_build::resolve_dev_binary(home, &DevBuildSpec { dir_key, git_sha: git_sha.as_deref(), desktop_dirty: *desktop_dirty }, probe.target, from, sidecar.as_deref(), &|stage| progress(InstallEvent::Stage(stage)), &|bp| progress(InstallEvent::BuildProgress { mode: bp.mode, detail: bp.detail })).map_err(|e| EnsureInstallError::DevUnavailable(e.to_string()))?`.
       6. Upload & install via `install_for_server(&NoopDevFetcher, home, server, dir_key, probe.target, None, mux.as_deref(), Some(&probe), Some(&resolved_bin), Some(progress)).map_err(EnsureInstallError::Other)?` (passing a `NoopDevFetcher` that panics/errors if `get`/`download_to_file` is ever called — enforcing zero HTTP downloads structurally!).
   - Update call sites in `bridge.rs`:
     - `remote_connect`: resolve `let channel = resolve_server_channel(server.binary_version.as_deref());`, pass `&channel` to `ensure_installed`, and map `Err(err)` using `install_error_code(&err)` + `err.message().to_string()`.
     - Self-heal loop (~line 990): resolve `let channel = resolve_server_channel(server.binary_version.as_deref());`, pass `&channel` to `ensure_installed`.
     - `remote_stop_server` (~line 2208): `let version = resolve_server_channel(server.binary_version.as_deref()).dir_key().to_string();`.
     - `spawn_remote_once` (~line 3094): `let channel = resolve_server_channel(server.binary_version.as_deref());`, pass `channel.dir_key()` to `remote_argv_with_options`, and record `channel.expected_version().to_string()` in `set_running_version` so Settings UI matches `defaultBinaryVersion` accurately.
     - `remote_list` (~line 2384): set `"defaultBinaryVersion": resolve_server_channel(None).expected_version()`.

- [ ] **Step 4: Run Rust tests & desktop-rust-check**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote:: bridge::tests`
Expected: PASS (all unit tests green, zero clippy/compile errors).

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/install.rs desktop/src-tauri/src/bridge.rs
git commit -m "feat(remote): wire RemoteChannel dev build pipeline and progress detail in bridge"
```

---

### Task 4: Frontend Build Progress UI, i18n, and `remote_dev_binary_unavailable` Banner

**Files:**
- Modify: `desktop/src/lib/formatTransfer.ts:9-16`
- Modify: `desktop/src/hooks/useRemoteEnvironments.ts:90-139`
- Modify: `desktop/src/components/InstallProgressBar.tsx:68-124`
- Modify: `desktop/src/RemoteSettings.tsx:215-228, 593-665`
- Modify: `desktop/src/components/ThreadSidebar.tsx:86-99`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts:210-235`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts:210-235`
- Test: `desktop/src/components/InstallProgressBar.test.tsx`, `desktop/src/hooks/useRemoteEnvironments.test.tsx`, `desktop/src/RemoteSettings.test.tsx`, `desktop/src/components/ThreadSidebar.remote.test.tsx`

**Interfaces:**
- Consumes: backend `InstallProgress.detail` (camelCase `detail?: string`), `stage: "building"`, and `errorCode: "remote_dev_binary_unavailable"`.
- Produces:
  - `RemoteInstallProgress.detail?: string`
  - Localized `"building"` stage label and `remote_dev_binary_unavailable` remediation banner in `RemoteSettings`
  - Indeterminate pulsing bar + live `detail` text in `InstallProgressBar` (both full and compact modes)

- [ ] **Step 1: Write failing frontend tests**

1. In `desktop/src/components/InstallProgressBar.test.tsx`, add tests:
```tsx
  it("renders indeterminate pulsing bar with live detail text and no '0 B'", () => {
    render(
      <InstallProgressBar
        label="正在本地编译开发版…"
        progress={{
          transferredBytes: 0,
          mode: "zigbuild",
          detail: "yi-agent-app-server (18, 12s)",
        }}
      />,
    );
    const bar = screen.getByRole("progressbar");
    expect(bar).not.toHaveAttribute("aria-valuenow");
    expect(screen.getByText("正在本地编译开发版…")).toBeInTheDocument();
    expect(screen.getByText("yi-agent-app-server (18, 12s)")).toBeInTheDocument();
    expect(screen.queryByText(/0 B/)).not.toBeInTheDocument();
  });

  it("renders compact indeterminate bar with live detail text", () => {
    render(
      <InstallProgressBar
        compact
        label="正在本地编译开发版…"
        progress={{
          transferredBytes: 0,
          mode: "zigbuild",
          detail: "serde (4, 3s)",
        }}
      />,
    );
    expect(screen.getByText("正在本地编译开发版…")).toBeInTheDocument();
    expect(screen.getByText("serde (4, 3s)")).toBeInTheDocument();
  });
```

2. In `desktop/src/hooks/useRemoteEnvironments.test.tsx`, add test verifying `normalizeInstallProgress` preserves trimmed non-empty `detail` and ignores empty/non-string `detail`.

3. In `desktop/src/RemoteSettings.test.tsx`, add tests verifying:
   - `stage: "building"` with `progress: { transferredBytes: 0, mode: "zigbuild", detail: "yi-agent (42, 25s)" }` renders `"正在本地编译开发版…"` (or English equivalent under active locale) and `"yi-agent (42, 25s)"`.
   - `errorCode: "remote_dev_binary_unavailable"` with `reason: "local repo has uncommitted tracked changes"` renders the error reason and remediation banner with local binary upload action.

4. In `desktop/src/components/ThreadSidebar.remote.test.tsx`, add test verifying `stage: "building"` renders the localized building stage label and live `detail` in the compact sidebar row.

- [ ] **Step 2: Run Vitest to verify tests fail**

Run: `cd desktop && npx vitest run src/components/InstallProgressBar.test.tsx src/hooks/useRemoteEnvironments.test.tsx src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx`
Expected: FAIL (missing `detail` rendering, missing `"building"` stage mapping, missing `remote_dev_binary_unavailable` banner).

- [ ] **Step 3: Implement frontend changes**

1. `desktop/src/lib/formatTransfer.ts`: add `detail?: string;` to `RemoteInstallProgress`.
2. `desktop/src/hooks/useRemoteEnvironments.ts`:
   - In `normalizeInstallProgress`:
     ```ts
     if (typeof progress.detail === "string" && progress.detail.trim().length > 0) {
       normalized.detail = progress.detail.trim();
     }
     ```
   - In `sameProgress`: add `&& (x.detail ?? null) === (y.detail ?? null)`.
3. `desktop/src/components/InstallProgressBar.tsx`:
   - Compute `const customDetail = !determinate && typeof progress?.detail === "string" && progress.detail.trim().length > 0 ? progress.detail.trim() : null;`.
   - In `compact` indeterminate branch:
     ```tsx
     if (!determinate) {
       return (
         <div className="flex min-w-0 flex-col gap-1">
           {track}
           {customDetail !== null ? (
             <div className="flex min-w-0 items-center gap-1 text-[11px] leading-tight text-fg-subtle tabular-nums">
               <span className="shrink-0">{label}</span>
               <span className="min-w-0 flex-1 truncate">{customDetail}</span>
             </div>
           ) : (
             <div className="min-w-0 truncate text-[11px] leading-tight text-fg-subtle tabular-nums">
               {label}
             </div>
           )}
         </div>
       );
     }
     ```
   - In non-compact branch:
     ```tsx
     const detail = determinate
       ? [
           `${percent}%`,
           `${formatBytes(progress?.transferredBytes ?? 0)} / ${formatBytes(total ?? 0)}`,
           ...(speed ? [speed] : []),
         ].join(" · ")
       : customDetail;
     ```
4. `desktop/src/lib/i18n/messages/zh/settings.ts` & `en/settings.ts`:
   - Add `"settings.remoteServer.stage.building"`: zh `"正在本地编译开发版…"`, en `"Building local dev binary…"`.
   - Add `"settings.remoteServer.devBinaryUnavailableHint"`: zh `"当前开发版未能自动编译匹配远端的二进制（见上方原因）。提交代码或补齐工具链后可重试，也可以直接手动选择本地二进制上传。"`, en `"Could not automatically build a matching dev binary for the remote host (see reason above). Commit your changes or install the missing toolchain and retry, or upload a local binary manually."`.
   - Add `"settings.remoteServer.chooseLocalBinary"`: zh `"选择本地二进制"`, en `"Choose local binary"`.
5. `desktop/src/RemoteSettings.tsx` & `desktop/src/components/ThreadSidebar.tsx`:
   - Add `case "building":` to `stageLabel` (`RemoteSettings.tsx`) and `remoteStageLabel` (`ThreadSidebar.tsx`).
   - In `ServerRow` (`RemoteSettings.tsx`), add `const devBinaryUnavailable = slot?.errorCode === "remote_dev_binary_unavailable";` and render a `RowWarningBanner` when `devBinaryUnavailable` is true, whose action invokes `pickLocalBinary()` + `onPickFrom(picked)`.

- [ ] **Step 4: Run frontend checks and Vitest**

Run: `cd yi-agent-rs && just desktop-check`
Expected: PASS (TypeScript typecheck, Vitest, lint/build all green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/formatTransfer.ts desktop/src/hooks/useRemoteEnvironments.ts desktop/src/components/InstallProgressBar.tsx desktop/src/RemoteSettings.tsx desktop/src/components/ThreadSidebar.tsx desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts desktop/src/components/InstallProgressBar.test.tsx desktop/src/hooks/useRemoteEnvironments.test.tsx desktop/src/RemoteSettings.test.tsx desktop/src/components/ThreadSidebar.remote.test.tsx
git commit -m "feat(desktop): show live local dev build progress and remediation banner"
```

---

### Task 5: Developer CLI Helper (`yi-agent-rs/justfile`) & Project Management Docs

**Files:**
- Modify: `yi-agent-rs/justfile` (near `build-target` around line 585)
- Modify: `docs/project-management/remote-ssh.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Produces: `just build-remote-dev [target]` recipe in `yi-agent-rs/justfile` writing atomically to `$HOME/.yi-agent/remote-dev/<cargo_version>-dev-<short_sha>/<target>/yi-agent` and pruning older dev cache dirs keeping the 3 most recent.

- [ ] **Step 1: Add `build-remote-dev` recipe to `yi-agent-rs/justfile`**

Add immediately after `build-target`:

```just
# 为远程 SSH 开发通道本地交叉编译干净 commit 的 yi-agent 并写入 ~/.yi-agent/remote-dev/
build-remote-dev target="x86_64-unknown-linux-gnu":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
        echo "error: working tree has uncommitted tracked changes; dev remote builds only allow clean commits" >&2
        exit 1
    fi
    sha="$(git rev-parse --short HEAD)"
    cargo_ver="$(awk -F'"' '/^version =/{print $2; exit}' crates/yi-agent/Cargo.toml)"
    dir_key="${cargo_ver}-dev-${sha}"
    echo "Building remote dev binary: dir_key=${dir_key} target={{ target }}"
    if echo "{{ target }}" | grep -q "linux" && [ "$(uname -s)" != "Linux" ]; then
        cargo zigbuild --release --target "{{ target }}" -p yi-agent --bin yi-agent
    else
        cargo build --release --target "{{ target }}" -p yi-agent --bin yi-agent
    fi
    src="${CARGO_TARGET_DIR:-target}/{{ target }}/release/yi-agent"
    dest_dir="${YI_AGENT_HOME:-$HOME/.yi-agent}/remote-dev/${dir_key}/{{ target }}"
    mkdir -p "$dest_dir"
    tmp="${dest_dir}/.yi-agent.tmp.$$"
    cp "$src" "$tmp"
    chmod 0755 "$tmp"
    mv -f "$tmp" "${dest_dir}/yi-agent"
    echo "Installed dev artifact: ${dest_dir}/yi-agent"
    # Prune older dev cache dirs, keeping keep_dir_key + 2 newest others (total 3)
    cache_root="${YI_AGENT_HOME:-$HOME/.yi-agent}/remote-dev"
    ls -1t "$cache_root" 2>/dev/null | grep -E '^[0-9]' | grep -vxF "$dir_key" | tail -n +3 | while IFS= read -r old; do
        rm -rf "${cache_root:?}/${old}"
    done
```

- [ ] **Step 2: Verify `just --list` parses cleanly**

Run: `cd yi-agent-rs && just --list | grep build-remote-dev`
Expected: prints `build-remote-dev target="x86_64-unknown-linux-gnu"`.

- [ ] **Step 3: Update `docs/project-management/remote-ssh.md` and `docs/project-management/README.md`**

Record the completed items with verifiable evidence (file paths and commands) and update the summary counts in `docs/project-management/README.md` (using only `[x]` / `[ ]` / `[-]`, never `[~]`).

- [ ] **Step 4: Run final verification gates**

Run:
```bash
cd yi-agent-rs && just desktop-rust-check && just desktop-check && just ci-fast
```
Expected: All checks PASS with zero warnings/errors.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/justfile docs/project-management/remote-ssh.md docs/project-management/README.md
git commit -m "chore(remote): add build-remote-dev just recipe and update project progress"
```
