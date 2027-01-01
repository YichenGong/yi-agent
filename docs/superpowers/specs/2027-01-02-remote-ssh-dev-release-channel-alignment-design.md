# Remote SSH Dev/Release Channel Alignment & Local Dev Cross-Build Design

**Date:** 2027-01-02
**Status:** Proposed
**Scope:**
- `desktop/src-tauri/build.rs`
- `desktop/src-tauri/src/remote/profile.rs`
- `desktop/src-tauri/src/remote/probe.rs`
- `desktop/src-tauri/src/remote/cache.rs`
- `desktop/src-tauri/src/remote/dev_build.rs` (new)
- `desktop/src-tauri/src/remote/install.rs`
- `desktop/src-tauri/src/remote/mod.rs`
- `desktop/src-tauri/src/bridge.rs`
- `desktop/src/lib/formatTransfer.ts`
- `desktop/src/hooks/useRemoteEnvironments.ts`
- `desktop/src/components/InstallProgressBar.tsx`
- `desktop/src/RemoteSettings.tsx`
- `desktop/src/components/ThreadSidebar.tsx`
- `desktop/src/lib/i18n/messages/{zh,en}/settings.ts`
- `yi-agent-rs/justfile`

---

## 1. Background & Problem

On 2027-01-02, connecting a `dev` desktop build to remote server `AgenticDev` exposed a structural version-channel mismatch:

- The desktop app was built from `main` as a `dev` build (sidecar reporting `0.1.31-dev+<sha>`), using the newly introduced persistent remote `app-server attach` protocol.
- However, `desktop/src-tauri/src/remote/profile.rs::DEFAULT_BINARY_VERSION` remained pinned to the last published release (`"0.1.31"`), and `ensure_installed` / `install_for_server` unconditionally downloaded release tarballs from GitHub Releases (`v0.1.31`).
- Official GitHub Release `v0.1.31` predates `app-server attach`, so any fresh install or cache hit on a `dev` desktop build installed an incompatible release binary onto the remote host.

The root principle is straightforward: **a `release` desktop build must install a `release` remote binary; a `dev` desktop build must install a `dev` remote binary matching its exact committed git SHA, never silently falling back to a GitHub release.**

---

## 2. Goals & Non-Goals

### Goals
- Separate remote binary resolution into two explicit channels driven by the desktop app's `build_kind`:
  - **`release` channel**: unchanged behavior — targets `DEFAULT_BINARY_VERSION` (`0.1.31`), installs under `$HOME/.yi-agent/bin/0.1.31/yi-agent`, fetches from GitHub Releases, verifies exact `--version` match (`0.1.31`).
  - **`dev` channel**: targets the exact committed git short SHA of the desktop build (`0.1.31-dev+<sha>`), installs under `$HOME/.yi-agent/bin/0.1.31-dev-<sha>/yi-agent`, never downloads from GitHub Releases, and never falls back to a release binary.
- Strictly require **committed, clean git state** for dev alignment: `-dirty` builds and dirty local working trees are never accepted for automatic cross-building or exact commit matching.
- Support automatic local cross-compilation in the `dev` channel (reusing `cargo zigbuild` for Linux targets and `cargo build` for native/Darwin targets) before failing, caching built artifacts locally under `~/.yi-agent/remote-dev/<dir_key>/<target>/yi-agent`.
- Fail fast with a dedicated machine-readable error code (`remote_dev_binary_unavailable`) and actionable remediation message when a `dev` desktop build cannot locate or cross-compile a matching binary.
- Preserve the manual escape hatch: when a server entry explicitly sets `binary_version` in `remote.json`, honor that explicit version as before.
- Provide a matching `just build-remote-dev [target]` recipe in `yi-agent-rs/justfile` for developers who want to pre-build the dev artifact from a terminal.

### Non-Goals
- **No GitHub Releases dev/nightly publishing and no CI workflow changes.** Dev remote artifacts are strictly developer-local.
- Do not change the persistent UDS `app-server attach` transport protocol.
- Do not auto-commit, auto-stash, or build from a dirty working tree.
- Do not duplicate or alter the `attach` capability probe / handshake timeout design (`2027-01-01-remote-attach-compatibility-and-connecting-guard-design.md`); this spec is orthogonal and complementary to it.

---

## 3. Detailed Design

### 3.1 Build-Time Dev Metadata (`desktop/src-tauri/build.rs`)

Extend `desktop/src-tauri/build.rs` to inject git metadata alongside `YI_AGENT_BUILD_KIND` and `YI_AGENT_WRAPPER_VERSION`:

- Watch the same git paths as `yi-agent-rs/crates/yi-agent/build.rs` (handling worktrees via `git rev-parse --absolute-git-dir` for `HEAD`/`index`, only emitting `cargo:rerun-if-changed` for existing paths).
- Emit three compile-time env vars (empty strings when `kind != "dev"` or when git metadata is unavailable):
  - `YI_AGENT_DEV_GIT_SHA`: output of `git rev-parse --short HEAD` (matching `yi-agent-rs/crates/yi-agent/build.rs` so the short SHA length is identical in the same repo).
  - `YI_AGENT_DEV_GIT_DIRTY`: `"1"` if `git status --porcelain --untracked-files=no` is non-empty, otherwise `"0"`.
  - `YI_AGENT_DEV_REPO_ROOT`: canonicalized repository root (`CARGO_MANIFEST_DIR/../..`).
- In `release` builds (`kind == "release"`), all three are emitted as empty strings so release binaries carry no developer filesystem paths.

### 3.2 Remote Version Specification (`desktop/src-tauri/src/remote/profile.rs`)

Introduce a structured channel representation instead of passing a single ambiguous `version: &str` everywhere:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteChannel {
    /// Official release (or explicit user-configured `binary_version` override).
    Release {
        version: String,
    },
    /// Developer build pinned to a committed git SHA (never fetches GitHub Releases).
    Dev {
        /// Safe directory segment, e.g. `"0.1.31-dev-797f59856"` (no `+` character).
        dir_key: String,
        /// Exact `--version` string reported by `yi-agent`, e.g. `"0.1.31-dev+797f59856"`.
        expected_version: String,
        /// Short git SHA from build time, e.g. `"797f59856"`.
        git_sha: Option<String>,
        /// Whether the desktop binary itself was built from a dirty working tree.
        desktop_dirty: bool,
    },
}
```

Resolution rules in `resolve_remote_channel(configured, build_kind, wrapper_version, git_sha, desktop_dirty)`:

1. If `configured` (`server.binary_version`) is `Some` and non-blank → `RemoteChannel::Release { version: trimmed }` (explicit user override escape hatch).
2. Else if `build_kind != "dev"` → `RemoteChannel::Release { version: DEFAULT_BINARY_VERSION.to_string() }`.
3. Else (`build_kind == "dev"`):
   - If `git_sha` is `Some(sha)` (non-empty):
     - `dir_key = format!("{wrapper_version}-dev-{sha}")`
     - `expected_version = format!("{wrapper_version}-dev+{sha}")`
     - `RemoteChannel::Dev { dir_key, expected_version, git_sha: Some(sha), desktop_dirty }`
   - If `git_sha` is `None` (no git metadata at build time):
     - `dir_key = format!("{wrapper_version}-dev-nogit")`
     - `expected_version = format!("{wrapper_version}+nogit")`
     - `RemoteChannel::Dev { dir_key, expected_version, git_sha: None, desktop_dirty }`

Helper methods on `RemoteChannel`:
- `dir_key(&self) -> &str`: used for remote path `$HOME/.yi-agent/bin/<dir_key>/yi-agent`, install lock key, and local dev cache directory. `dir_key` always satisfies `version_is_safe` (contains only `[A-Za-z0-9._-]`, no `+` and no `..`).
- `expected_version(&self) -> &str`: used for exact `--version` comparison in `probe.rs`.
- `is_dev(&self) -> bool`.

### 3.3 Remote Probe & Old-Version Pruning (`probe.rs` & `transfer.rs`)

- `probe_command(dir_key)` remains structurally identical: it checks `$HOME/.yi-agent/bin/<dir_key>/yi-agent --version`.
- `parse_probe(output, expected_version)` passes `channel.expected_version()` instead of `dir_key`:
  - In `Release` mode: `version_matches("yi-agent 0.1.31", "0.1.31") == true`, while `"yi-agent 0.1.31-dev+797f59856"` returns `false`.
  - In `Dev` mode: `version_matches("yi-agent 0.1.31-dev+797f59856", "0.1.31-dev+797f59856") == true`, while:
    - `"yi-agent 0.1.31"` (release) returns `false`;
    - `"yi-agent 0.1.31-dev+aaaaaaaaa"` (different commit) returns `false`;
    - `"yi-agent 0.1.31-dev+797f59856-dirty"` (dirty remote binary) returns `false`.
- `remote_prune_old_versions_cmd(dir_key)` already matches directories starting with `[0-9]*` and preserves `KEEP`, `RUNNING` (from `remote-app-server.meta.json`), plus 1 most-recent previous version. Because `0.1.31-dev-<sha>` starts with a digit, old dev directories are automatically pruned without accumulating unboundedly on the server.

### 3.4 Dev Artifact Resolution & Automatic Local Cross-Build (`desktop/src-tauri/src/remote/dev_build.rs`)

When `channel` is `RemoteChannel::Release`, `ensure_installed` keeps its existing parallel probe + GitHub download pipeline unchanged.

When `channel` is `RemoteChannel::Dev`, **no HTTP download is ever initiated and `remote-cache` release tarballs are never consulted**. After probing the remote host (which returns `target` and `version_installed`), if installation is needed (`!probe.version_installed || force_reinstall || from.is_some()`), the desktop app resolves the raw binary in strict priority order:

1. **Explicit `--from` path** (user chose a local file in UI/command): use directly.
2. **Environment override `YI_AGENT_REMOTE_DEV_BIN`**: if set and points to an existing file, use directly.
3. **Same-arch local sidecar**: if `target == current_host_target()` and `!desktop_dirty` and the bundled `yi-agent` sidecar exists, reuse it directly (zero build, zero download).
4. **Local dev artifact cache**: check `<home>/remote-dev/<dir_key>/<target>/yi-agent`. If the file exists (and `!desktop_dirty`), reuse it directly.
5. **Automatic local cross-compilation** (runs only if steps 1–4 did not produce a binary):
   - **Pre-flight guards (fail fast before invoking cargo)**:
     1. If `desktop_dirty == true`: refuse with `DevBuildError::DesktopBuiltDirty` ("current dev desktop app was built from uncommitted changes; commit your changes and rebuild the desktop app, or install a local binary manually").
     2. If `git_sha` is `None`: refuse with `DevBuildError::MissingGitSha`.
     3. Locate repository root: `YI_AGENT_DEV_REPO_ROOT` runtime env override → compile-time `YI_AGENT_DEV_REPO_ROOT`. Verify `<repo>/yi-agent-rs/Cargo.toml` exists; otherwise fail with `DevBuildError::RepoNotFound`.
     4. Verify repository git state:
        - `git rev-parse --short HEAD` must equal `git_sha`; if not, fail with `DevBuildError::CommitMismatch { expected, actual }` ("local repo is on `<actual>`, but running dev app is `<expected>`").
        - `git status --porcelain --untracked-files=no` must be empty; if not, fail with `DevBuildError::DirtyWorkingTree` ("local repo has uncommitted tracked changes; dev remote builds only allow clean commits").
     5. Assemble augmented `PATH` for GUI processes (macOS `.app` bundles launch with minimal `/usr/bin:/bin` PATH): prepend `$HOME/.cargo/bin`, `$HOME/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` (deduplicated) ahead of inherited `PATH`.
     6. Verify toolchain availability before compiling:
        - `cargo` present in augmented `PATH`;
        - `rustup target list --installed` contains `<target>` (if `rustup` is available);
        - For Linux targets (`target.contains("linux")`) on non-Linux hosts: verify both `cargo-zigbuild` and `zig` are executable in augmented `PATH`. If missing, fail with `DevBuildError::ToolchainMissing` naming the exact missing tool and install hint (`brew install zig && cargo install cargo-zigbuild --locked && rustup target add <target>`).
   - **Serialized build execution & real-time progress reporting**:
     - Acquire a process-wide mutex keyed by `(dir_key, target)` (same pattern as `prep_download_lock`) so concurrent connections to two Linux hosts do not run duplicate builds. Re-check the local dev cache after acquiring the lock.
     - Emit `InstallEvent::Stage("building")` to the bridge so the UI enters the build stage immediately.
     - Invoke in `<repo>/yi-agent-rs` with `stderr` piped (and `CARGO_TERM_PROGRESS_WHEN=never` so lines remain plain text):
       - If cross-compiling to Linux (`target.contains("linux")` and host OS is not Linux):
         `cargo zigbuild --release --target <target> -p yi-agent --bin yi-agent`
       - Otherwise:
         `cargo build --release --target <target> -p yi-agent --bin yi-agent`
       - Note: intentionally omits `--features yi-agent/embed-web-ui` so remote CLI builds do not require `npm run build` and compile faster.
     - Stream `stderr` line-by-line while keeping a rolling tail buffer (last 12 lines) for failure diagnostics:
       - Parse `Compiling <crate> v<ver>` lines to track `compiled_count` and the current crate name; detect `Finished` / final `yi-agent` crate to report linking/finishing.
       - Emit `InstallEvent::Progress` frames carrying `mode = Some("zigbuild" | "cargo")`, `total_bytes = None`, and `detail = Some("<crate> (<count>, <elapsed>s)")` (e.g. `"yi-agent-app-server (18, 12s)"`).
       - Run a lightweight 1-second heartbeat while cargo is still alive so long silent phases (such as linking or LTO) continue updating `<elapsed>s` in the UI instead of appearing frozen.
     - Locate the built binary at `<target_dir>/<target>/release/yi-agent` (respecting `CARGO_TARGET_DIR` if set, otherwise `<repo>/yi-agent-rs/target`).
     - Atomically copy into `<home>/remote-dev/<dir_key>/<target>/yi-agent` (write to `.tmp-<uuid>`, set `0755`, rename) and prune `<home>/remote-dev/` to keep at most the **3 most recent** `<dir_key>` directories.
     - On non-zero exit, fail with `DevBuildError::BuildFailed` including the last 12 lines of stderr.
6. **Upload & atomic remote install**: pass the resolved raw binary path to `install_for_server(..., local_sidecar = Some(&path), ...)` so it reuses the entire existing smart-transfer pipeline (`zstd` / `delta-zstd` / `rsync` / resumable SSH + atomic remote `mv`).

### 3.5 Error Code, Build Progress & UI Integration (`bridge.rs`, `InstallProgressBar.tsx`, `RemoteSettings.tsx`, `ThreadSidebar.tsx`, i18n)

- **Extending `InstallProgress` (backward-compatible)**:
  - Add optional `detail: Option<String>` (`#[serde(skip_serializing_if = "Option::is_none")]`) to `InstallProgress` (Rust) and `TransferProgress` / `RemoteInstallProgress` (TS).
  - Existing download/upload stages leave `detail: None` with zero behavior change.
  - `ProgressThrottle` continues throttling at 150ms (always emitting the first progress frame of a stage and any stage transition), and allows updates when `detail` changes after the throttle interval.
- **UI rendering for `stage === "building"`**:
  - Add `"building"` to localized stage labels in `desktop/src/lib/i18n/messages/{zh,en}/settings.ts` (zh: `"正在本地编译开发版…"`, en: `"Building local dev binary…"`).
  - Update `normalizeInstallProgress` and `sameProgress` in `useRemoteEnvironments.ts` to preserve `detail?: string`.
  - Update `InstallProgressBar.tsx`: when `progress.detail` is present and `totalBytes` is absent (the `building` stage), render the existing indeterminate pulsing progress bar together with `progress.detail` instead of formatting `transferredBytes` as `"0 B"`.
    - In `RemoteSettings.tsx` (full bar): displays stage label + live `detail` text (current crate, count, elapsed seconds) + pulsing bar.
    - In `ThreadSidebar.tsx` (compact row): displays localized stage label + live `detail` (single-line truncated) + 2px pulsing bar.
- **Error code**: `remote_dev_binary_unavailable`
  - Emitted by `bridge.rs` whenever `ensure_installed` fails with a dev-channel resolution/cross-build error (preserving existing `host_key_untrusted` priority if SSH probing failed first).
  - Status payload carries `state: "disconnected"`, `errorCode: "remote_dev_binary_unavailable"`, and `reason: <detailed message>`.
- **Remediation banner in `RemoteSettings.tsx`**: when `errorCode === "remote_dev_binary_unavailable"`, render an error banner displaying the backend `reason` (which pinpoints dirty repo / commit mismatch / missing `zig` / build stderr) alongside an action button to trigger manual local-file install if desired.
- **`remote_list` metadata**: `defaultBinaryVersion` continues to report the effective default version string (`channel.expected_version()`) so the Settings UI accurately shows which version the desktop app expects on remote servers.

### 3.6 Developer CLI Helper (`yi-agent-rs/justfile`)

Add recipe `build-remote-dev target="x86_64-unknown-linux-gnu"`:
- Verifies the working tree is clean (`git status --porcelain --untracked-files=no` is empty); fails immediately if dirty.
- Derives `dir_key = "<cargo_version>-dev-<short_sha>"`.
- Runs the same `cargo zigbuild --release --target <target> -p yi-agent --bin yi-agent` (or `cargo build` for non-Linux targets).
- Installs the binary atomically into `$HOME/.yi-agent/remote-dev/<dir_key>/<target>/yi-agent` and prunes older dev cache entries keeping the 3 most recent.

---

## 4. Verification & Testing Strategy

1. **Unit tests (`desktop/src-tauri`)**:
   - `remote::profile`: matrix tests for `resolve_remote_channel` covering `release`, `dev` (clean SHA, dirty flag, nogit), and explicit `binary_version` override; assert `version_is_safe(channel.dir_key())` for all variants.
   - `remote::probe`: exact match tests verifying `0.1.31-dev+<sha>` matches only itself and rejects release `0.1.31`, different SHA, and `-dirty` suffix.
   - `remote::dev_build`:
     - Priority order tests (`from` > `YI_AGENT_REMOTE_DEV_BIN` > local sidecar > `remote-dev` cache > cross-build);
     - Pre-flight guard tests (desktop dirty, missing SHA, repo not found, commit mismatch, dirty working tree, missing `zig`/`cargo-zigbuild`);
     - Cargo stderr progress parser tests (`Compiling <crate> v<ver>` counting, linking/finishing detection, 12-line stderr tail retention);
     - Augmented `PATH` assembly test (dedup + ordering);
     - Cache pruning test (keeps 3 most recent `dir_key` dirs).
   - `bridge`: assert that in `RemoteChannel::Dev`, `install_for_server` / `ensure_installed` makes **0 calls** to `Fetcher::get` / `Fetcher::download_to_file` even when the local artifact is missing, and maps the failure to `errorCode = "remote_dev_binary_unavailable"`.
2. **Frontend tests (`desktop`)**:
   - `InstallProgressBar.test.tsx`: renders indeterminate pulsing bar + `detail` text (without `"0 B"`) when `detail` is provided and `totalBytes` is absent.
   - `useRemoteEnvironments.test.tsx`: `normalizeInstallProgress` and `sameProgress` handle `detail` cleanly.
   - `RemoteSettings.test.tsx`: renders the `"building"` stage label with live `detail` progress, and the `remote_dev_binary_unavailable` remediation banner with detailed reason.
   - `ThreadSidebar.remote.test.tsx`: renders localized `"building"` stage + live `detail` in the sidebar row.
3. **Manual E2E verification**:
   - On a clean commit with `YI_AGENT_BUILD_KIND=dev`, click connect to `AgenticDev` with empty remote `~/.yi-agent/bin` and empty `~/.yi-agent/remote-dev`: verify UI transitions `probing → building → uploading → connected`, remote installs under `~/.yi-agent/bin/0.1.31-dev-<sha>/yi-agent`, and `yi-agent --version` matches the desktop build's commit SHA.
   - Modify a tracked file without committing, clear cache, reconnect: verify immediate failure with `remote_dev_binary_unavailable` explaining the dirty working tree, with zero GitHub download attempts.
