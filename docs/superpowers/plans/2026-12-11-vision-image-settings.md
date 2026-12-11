# Vision Image Settings Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Expose two configurable vision image settings—`vision.max_history_images` (history image count cap, 1–1000) and `vision.max_image_dimension` (max longest edge in pixels, 256–6000, default 2048)—across CLI flags, environment variables, `settings.json` live runtime settings, and the Desktop Runtime Settings UI.

**Architecture:** Configuration flows through the existing precedence chain (`CLI flag > process env > settings.json > default`) via `FrozenRuntimeSources` and `RuntimeSettingsBinding`, hot-applying at the next safe execution point without restarting sessions. History image limits combine as `min(user_cap, model_probed_cap)` in `AgentConfig::effective_request_max_images()`, while pixel caps flow into user image ingestion (`prepare_turn_core`), `ViewImageTool` (`detail: high` only; `detail: original` stays 6000px), and level-2 projection downscaling (`min(1024, max_image_dimension)`).

**Tech Stack:** Rust (`yi-agent-tools`, `yi-agent-core`, `yi-agent-runtime`, `yi-agent`, `yi-agent-app-server`), React/TypeScript (`desktop`), Vitest, `cargo nextest` / `cargo test`.

## Global Constraints

- Precedence order is strictly `CLI flag > process env > settings.json > default`.
- `vision.max_history_images`: optional `u32`, valid range `1..=1000`, default unset (`None`, meaning no extra user cap beyond model limit), CLI `--max-history-images`, env `YI_AGENT_MAX_HISTORY_IMAGES`, apply policy `next_safe_point`.
- `vision.max_image_dimension`: optional `u32`, valid range `256..=6000`, default `2048`, CLI `--max-image-dimension`, env `YI_AGENT_MAX_IMAGE_DIMENSION`, apply policy `next_safe_point`.
- Effective history image cap is always `min(user_cap, model_cap)` when both are present; whichever is present when only one is set; `None` when neither is set.
- `ViewImageTool` `detail: original` always stays capped at `6000px`; only `detail: high` and user image attachments use `vision.max_image_dimension`.
- Single-image budget downscaling in `image_prep::encode_within_budget` must use `MIN_DIMENSION.min(dim_cap)` so a user-configured cap `< 512` never upscales.
- Request-body level-2 downscaling uses `DOWNSCALE_MAX_EDGE.min(max_image_dimension)` so a user cap `< 1024` never upscales.
- All work stays in `.worktrees/feat-vision-image-settings` on branch `feat/vision-image-settings`; run `cargo fmt --all` before commits.

---

### Task 1: `yi-agent-tools` — Configurable Max Image Dimension in `image_prep` and `ViewImageTool`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/image_prep.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`

**Interfaces:**
- Produces in `yi_agent_tools::image_prep`:
  - `pub const DEFAULT_MAX_IMAGE_DIMENSION: u32 = 2048;`
  - `pub const MIN_CONFIGURABLE_IMAGE_DIMENSION: u32 = 256;`
  - `pub const MAX_CONFIGURABLE_IMAGE_DIMENSION: u32 = 6000;`
  - `pub fn prepare_image_bytes_with_max_dim(bytes: &[u8], detail: ImageDetail, budget: usize, high_max_dimension: u32) -> Result<PreparedImage, ToolsError>`
  - `pub fn prepare_image_file_with_max_dim(path: &Path, detail: ImageDetail, budget: usize, high_max_dimension: u32) -> Result<PreparedImage, ToolsError>`
- Produces in `yi_agent_tools::fs::view_image`:
  - `pub type ImageMaxDimResolver = Arc<dyn Fn() -> u32 + Send + Sync>;`
  - `ViewImageTool::with_max_dimension_resolver(ctx: Arc<ToolsContext>, resolver: ImageMaxDimResolver) -> Self`
- Produces in `yi_agent_tools`:
  - `pub fn register_builtin_tools_with_controller_env_and_image_dim(registry: &mut ToolRegistry, roots: Vec<PathBuf>, controller: SandboxController, sandbox_writable_roots: Vec<PathBuf>, session_env: Vec<(String, String)>, image_max_dim: Option<ImageMaxDimResolver>)`

- [ ] **Step 1: Write failing tests in `image_prep.rs` and `fs/view_image.rs`**

Add unit tests in `yi-agent-rs/crates/yi-agent-tools/src/image_prep.rs`:

```rust
#[test]
fn prepare_image_bytes_with_max_dim_respects_custom_high_cap() {
    let img = image::RgbImage::from_fn(1200, 600, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 64]));
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    match prepare_image_bytes_with_max_dim(&buf, ImageDetail::High, DEFAULT_BASE64_BUDGET, 512).unwrap() {
        PreparedImage::Ready { width, height, .. } => {
            assert_eq!(width.max(height), 512);
        }
        PreparedImage::Omitted { message } => panic!("unexpected omit: {message}"),
    }
}

#[test]
fn prepare_image_bytes_with_max_dim_below_512_does_not_upscale_under_tight_budget() {
    let img = image::RgbImage::from_fn(800, 800, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8]));
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    // Cap is 300 (< 512), budget forces JPEG compression; resulting edge must stay <= 300.
    match prepare_image_bytes_with_max_dim(&buf, ImageDetail::High, 50_000, 300).unwrap() {
        PreparedImage::Ready { width, height, .. } => {
            assert!(width.max(height) <= 300, "got {width}x{height}");
        }
        PreparedImage::Omitted { message } => panic!("unexpected omit: {message}"),
    }
}

#[test]
fn prepare_image_bytes_with_max_dim_keeps_original_detail_at_6000() {
    let img = image::RgbImage::from_fn(1200, 600, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 64]));
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    match prepare_image_bytes_with_max_dim(&buf, ImageDetail::Original, DEFAULT_BASE64_BUDGET, 512).unwrap() {
        PreparedImage::Ready { width, height, .. } => {
            assert_eq!((width, height), (1200, 600));
        }
        PreparedImage::Omitted { message } => panic!("unexpected omit: {message}"),
    }
}
```

Add a test in `yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs` verifying `ViewImageTool::with_max_dimension_resolver` dynamically reads an `AtomicU32` on each call for `detail: high` while leaving `detail: original` uncapped by the resolver.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-tools image_prep view_image`
Expected: FAIL because `prepare_image_bytes_with_max_dim` and `with_max_dimension_resolver` do not exist yet.

- [ ] **Step 3: Implement `image_prep.rs`, `fs/view_image.rs`, and `lib.rs`**

In `yi-agent-rs/crates/yi-agent-tools/src/image_prep.rs`:
- Export `DEFAULT_MAX_IMAGE_DIMENSION: u32 = 2048`, `MIN_CONFIGURABLE_IMAGE_DIMENSION: u32 = 256`, `MAX_CONFIGURABLE_IMAGE_DIMENSION: u32 = 6000`.
- Keep `HIGH_MAX_DIMENSION = DEFAULT_MAX_IMAGE_DIMENSION`.
- In `encode_within_budget`, set `let min_dim = MIN_DIMENSION.min(dim_cap);` and use `min_dim` in the loop exit (`if cap <= min_dim { break; }`), step (`cap = (cap * 3 / 4).max(min_dim);`), and omitted message.
- Implement `prepare_image_bytes_with_max_dim` and `prepare_image_file_with_max_dim`, clamping `high_max_dimension` via `.clamp(MIN_CONFIGURABLE_IMAGE_DIMENSION, MAX_CONFIGURABLE_IMAGE_DIMENSION)` when `detail == ImageDetail::High` and using `ORIGINAL_MAX_DIMENSION` for `ImageDetail::Original`.
- Delegate `prepare_image_bytes` and `prepare_image_file` to the `*_with_max_dim` variants with `DEFAULT_MAX_IMAGE_DIMENSION`.

In `yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs`:
- Define `pub type ImageMaxDimResolver = Arc<dyn Fn() -> u32 + Send + Sync>;`.
- Add `max_dimension_resolver: ImageMaxDimResolver` to `ViewImageTool`.
- `ViewImageTool::new` delegates to `with_max_dimension_resolver(ctx, Arc::new(|| image_prep::DEFAULT_MAX_IMAGE_DIMENSION))`.
- In `call()`, invoke `image_prep::prepare_image_file_with_max_dim(&resolved, detail, self.budget, (self.max_dimension_resolver)())`.

In `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`:
- Re-export `fs::view_image::ImageMaxDimResolver`.
- Add `register_builtin_tools_with_controller_env_and_image_dim`, and delegate `register_builtin_tools_with_controller_and_env` to it with `None`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-tools --lib image_prep view_image`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/feat-vision-image-settings
cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all
git add yi-agent-rs/crates/yi-agent-tools/src/image_prep.rs yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs yi-agent-rs/crates/yi-agent-tools/src/lib.rs
git commit -m "feat(tools): support configurable max image dimension in image_prep and view_image"
```

---

### Task 2: `yi-agent-core` — Projection Downscale Cap, User/Model Max-Image Min Semantics, and `LiveAgentSnapshot`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/live_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: any test fixtures in `yi-agent-core` constructing `LiveAgentSnapshot` or `ProjectionLimits`

**Interfaces:**
- Produces in `yi_agent_core::image_projection`:
  - `ProjectionLimits.downscale_max_edge: u32` (default `DOWNSCALE_MAX_EDGE = 1024`)
- Produces in `yi_agent_core::live_settings`:
  - `LiveAgentSnapshot.max_history_images: Option<u32>`
  - `LiveAgentSnapshot.max_image_dimension: u32`
- Produces in `yi_agent_core::agent`:
  - `pub fn effective_max_images(user: Option<usize>, model: Option<usize>) -> Option<usize>`
  - `AgentConfig.user_max_history_images: Option<usize>` (default `None`)
  - `AgentConfig.max_image_dimension: u32` (default `2048`)
  - `AgentConfig::effective_request_max_images(&self) -> Option<usize>`

- [ ] **Step 1: Write failing tests in `image_projection.rs` and `agent.rs`**

In `image_projection.rs`, add a test verifying `project_with` passes `limits.downscale_max_edge` (e.g., `512`) to `ImageDownscaler::downscale` instead of always `1024`.

In `agent.rs`, add unit tests for:
1. `effective_max_images(user, model)` covering all 4 combinations: `(Some(10), Some(5)) => Some(5)`, `(Some(2), Some(5)) => Some(2)`, `(Some(4), None) => Some(4)`, `(None, Some(6)) => Some(6)`, `(None, None) => None`.
2. `merge_static_and_live` updating `user_max_history_images` and `max_image_dimension` from `LiveAgentSnapshot` without clobbering `request_max_images` (model cap).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-core --lib image_projection merge_static_and_live`
Expected: FAIL because new fields/functions do not exist yet.

- [ ] **Step 3: Implement `image_projection.rs`, `live_settings.rs`, and `agent.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs`:
- Add `pub downscale_max_edge: u32` to `ProjectionLimits` with default `DOWNSCALE_MAX_EDGE`.
- Pass `limits.downscale_max_edge` to `downscale_at` and `downscaler.downscale(data, media_type, max_edge)`.
- Update struct literals in `image_projection.rs` tests to include `..ProjectionLimits::default()` or `downscale_max_edge: DOWNSCALE_MAX_EDGE`.

In `yi-agent-rs/crates/yi-agent-core/src/live_settings.rs`:
- Add to `LiveAgentSnapshot`:
  ```rust
  /// User-configured history image cap; `None` = no user cap (model cap still applies).
  pub max_history_images: Option<u32>,
  /// Effective max longest edge in pixels for vision images (256..=6000, default 2048).
  pub max_image_dimension: u32,
  ```

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
- Add `pub const DEFAULT_MAX_IMAGE_DIMENSION: u32 = 2048;` and:
  ```rust
  pub fn effective_max_images(user: Option<usize>, model: Option<usize>) -> Option<usize> {
      match (user, model) {
          (Some(u), Some(m)) => Some(u.min(m)),
          (Some(u), None) => Some(u),
          (None, Some(m)) => Some(m),
          (None, None) => None,
      }
  }
  ```
- Add to `AgentConfig`:
  - `pub user_max_history_images: Option<usize>` (default `None`)
  - `pub max_image_dimension: u32` (default `DEFAULT_MAX_IMAGE_DIMENSION`)
- Add `AgentConfig::effective_request_max_images(&self) -> Option<usize>`:
  ```rust
  pub fn effective_request_max_images(&self) -> Option<usize> {
      effective_max_images(self.user_max_history_images, self.request_max_images)
  }
  ```
- Update `merge_static_and_live`:
  ```rust
  effective.user_max_history_images = live.max_history_images.map(|n| n as usize);
  effective.max_image_dimension = live.max_image_dimension;
  ```
- In `think_once` (around line 1561):
  - Compute `let effective_max_images = effective.effective_request_max_images();`
  - Pass `max_images: effective_max_images` and `downscale_max_edge: crate::image_projection::DOWNSCALE_MAX_EDGE.min(effective.max_image_dimension)` into `ProjectionLimits`.
  - Update the `Trimmed` notice string to display `effective_max_images` (note: if capped by user vs model, display `（单请求最多 {cap} 张图片）` or preserve existing format when model-capped—check existing test assertions on the notice text first!).
- Update `LiveAgentSnapshot` literals in `yi-agent-core` tests.

- [ ] **Step 4: Run `yi-agent-core` tests**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-core --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/feat-vision-image-settings
cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all
git add yi-agent-rs/crates/yi-agent-core/
git commit -m "feat(core): add user history image cap and max image dimension to AgentConfig and live settings"
```

---

### Task 3: `yi-agent-runtime` — `vision` Settings Group, `RuntimeConfig`, `FrozenRuntimeSources`, `RuntimeSettingsBinding`, and `bootstrap`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings/document.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

**Interfaces:**
- Consumes: Task 1 (`register_builtin_tools_with_controller_env_and_image_dim`, `ImageMaxDimResolver`) and Task 2 (`LiveAgentSnapshot.{max_history_images, max_image_dimension}`, `AgentConfig.{user_max_history_images, max_image_dimension}`).
- Produces in `yi_agent_runtime::config`:
  - `pub const MAX_HISTORY_IMAGES_MIN: u32 = 1;`
  - `pub const MAX_HISTORY_IMAGES_MAX: u32 = 1000;`
  - `pub const MAX_IMAGE_DIMENSION_DEFAULT: u32 = 2048;`
  - `pub const MAX_IMAGE_DIMENSION_MIN: u32 = 256;`
  - `pub const MAX_IMAGE_DIMENSION_MAX: u32 = 6000;`
  - `pub fn combine_max_images(user: Option<u32>, model: Option<u32>) -> Option<u32>`
  - `ConfigOverrides.{max_history_images: Option<u32>, max_image_dimension: Option<u32>}`
  - `RuntimeConfig.{max_history_images: Option<u32>, max_image_dimension: u32}`
  - `RuntimeConfig::effective_max_images(&self) -> Option<u32>`
- Produces in `yi_agent_runtime::settings`:
  - `pub struct VisionSettings { pub max_history_images: Option<u32>, pub max_image_dimension: Option<u32> }`
  - `Settings.vision: VisionSettings`
  - `FIELDS` entries `"vision.max_history_images"` and `"vision.max_image_dimension"`
- Produces in `yi_agent_runtime::live_settings::binding`:
  - `RuntimeSettingsBinding::max_image_dimension(&self) -> u32`
  - `RuntimeSettingsBinding::max_history_images(&self) -> Option<u32>`

- [ ] **Step 1: Write failing tests in `settings.rs`, `settings/document.rs`, `config.rs`, `live_settings/sources.rs`, `live_settings/binding.rs`, and `bootstrap.rs`**

Cover:
1. `settings.rs`: roundtrip read/write of `vision.max_history_images` and `vision.max_image_dimension`, out-of-range rejection (`0`, `1001`, `255`, `6001`), clearing to `null` restores default.
2. `settings/document.rs`: `validate_document` accepts valid `vision` group, rejects non-object `vision` or out-of-range fields, `apply_policy` returns `NextSafePoint` for both keys.
3. `config.rs` & `live_settings/sources.rs`: precedence `CLI override > env (YI_AGENT_MAX_HISTORY_IMAGES / YI_AGENT_MAX_IMAGE_DIMENSION) > settings.json > default` and `RuntimeConfig::effective_max_images()`.
4. `live_settings/binding.rs`: `agent_source().snapshot()` carries updated `max_history_images` and `max_image_dimension` after committing a patch; `binding.max_image_dimension()` and `binding.max_history_images()` reflect live edits.
5. `bootstrap.rs`: `build_agent_config` wires `user_max_history_images` and `max_image_dimension`; `bootstrap_agent_with_binding` wires `ViewImageTool` with a live `max_image_dimension` resolver.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-runtime --lib vision`
Expected: FAIL (compile error / missing fields).

- [ ] **Step 3: Implement across `yi-agent-runtime`**

1. `settings.rs`:
   - Add `VisionSettings` struct and `pub vision: VisionSettings` on `Settings`.
   - Add `FieldSpec` entries for `"vision.max_history_images"` (`min: Some(1)`, `max: Some(1000)`, `default_display: ""`) and `"vision.max_image_dimension"` (`min: Some(256)`, `max: Some(6000)`, `default_display: "2048"`).
   - Add `clamp!` rules in `Settings::normalized()` for both fields.
2. `settings/document.rs`:
   - Add `"vision"` to `GROUPS`.
3. `config.rs`:
   - Add constants `MAX_HISTORY_IMAGES_MIN/MAX`, `MAX_IMAGE_DIMENSION_DEFAULT/MIN/MAX`, and `combine_max_images(user, model)`.
   - Add `max_history_images: Option<u32>` and `max_image_dimension: Option<u32>` to `ConfigOverrides`.
   - Add `max_history_images: Option<u32>` and `max_image_dimension: u32` to `RuntimeConfig`, plus `effective_max_images(&self) -> Option<u32>`.
   - Populate both fields in `RuntimeConfig::load_inner` from `effective` (`FrozenRuntimeSources::resolve`), keeping `defaults` consistent.
4. `live_settings/sources.rs`:
   - In `FrozenRuntimeSources::capture`: capture `overrides.max_history_images`, `overrides.max_image_dimension`, and env vars `YI_AGENT_MAX_HISTORY_IMAGES` / `YI_AGENT_MAX_IMAGE_DIMENSION` (validating range, ignoring invalid env values with warn, matching existing numeric env handling).
   - In `FrozenRuntimeSources::resolve`: resolve `"vision.max_history_images"` (default `Value::Null`) and `"vision.max_image_dimension"` (default `Value::from(MAX_IMAGE_DIMENSION_DEFAULT)`).
5. `live_settings/binding.rs`:
   - Add `max_history_images: Option<u32>` and `max_image_dimension: u32` to `ResolvedOperation` and `LiveAgentSnapshot`.
   - Add `pub fn max_image_dimension(&self) -> u32` and `pub fn max_history_images(&self) -> Option<u32>` on `RuntimeSettingsBinding`.
6. `bootstrap.rs`:
   - In `build_agent_config`: set `user_max_history_images: cfg.max_history_images.map(|n| n as usize)` and `max_image_dimension: cfg.max_image_dimension`.
   - When registering builtin tools, pass a resolver closure: if `binding` is `Some(b)`, `Arc::new(move || b.max_image_dimension())`, else `let dim = cfg.max_image_dimension; Arc::new(move || dim)`.

- [ ] **Step 4: Run `yi-agent-runtime` tests**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-runtime --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/feat-vision-image-settings
cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all
git add yi-agent-rs/crates/yi-agent-runtime/
git commit -m "feat(runtime): add vision settings group, live binding, and bootstrap wiring"
```

---

### Task 4: `yi-agent` CLI — `--max-history-images` and `--max-image-dimension` Flags

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`

**Interfaces:**
- Consumes: Task 3 (`ConfigOverrides.{max_history_images, max_image_dimension}`, `MAX_HISTORY_IMAGES_MIN/MAX`, `MAX_IMAGE_DIMENSION_MIN/MAX`).
- Produces: CLI flags `--max-history-images <N>` and `--max-image-dimension <PX>`.

- [ ] **Step 1: Write failing CLI parsing tests in `yi-agent/src/config.rs`**

Add tests verifying:
1. `yi-agent --max-history-images 8 --max-image-dimension 1024` parses and populates `ConfigOverrides { max_history_images: Some(8), max_image_dimension: Some(1024), .. }`.
2. Out-of-range values (`--max-history-images 0`, `--max-history-images 1001`, `--max-image-dimension 255`, `--max-image-dimension 6001`) fail `Cli::try_parse_from`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent --lib config::tests`
Expected: FAIL because flags do not exist.

- [ ] **Step 3: Add flags and forward to `ConfigOverrides`**

In `yi-agent-rs/crates/yi-agent/src/config.rs`:
```rust
/// Maximum number of history images retained per model request (1-1000)
#[arg(long, value_parser = clap::value_parser!(u32).range(1..=1000))]
pub max_history_images: Option<u32>,

/// Maximum longest edge in pixels for vision images (256-6000, default: 2048)
#[arg(long, value_parser = clap::value_parser!(u32).range(256..=6000))]
pub max_image_dimension: Option<u32>,
```
Forward both into `ConfigOverrides` in `Cli::to_overrides` / `load_config`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent --lib config::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/feat-vision-image-settings
cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all
git add yi-agent-rs/crates/yi-agent/src/config.rs
git commit -m "feat(cli): add --max-history-images and --max-image-dimension flags"
```

---

### Task 5: `yi-agent-app-server` — Settings RPC, User Image Resize, and `min(user, model)` Consistency

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_rpc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: any callers of `prepare_turn_core` (`server/driver/launcher.rs`, `server/driver/lead_actions.rs`, `server/turn/mod.rs`, tests) and struct literals of `RuntimeConfig` in `yi-agent-app-server` / `yi-agent-subagent`

**Interfaces:**
- Consumes: Task 1 (`prepare_image_file_with_max_dim`), Task 2 (`AgentConfig::effective_request_max_images`), Task 3 (`RuntimeSettingsBinding::{max_image_dimension, max_history_images}`, `combine_max_images`, `RuntimeConfig::effective_max_images`).
- Produces:
  - `settings/read` & `settings/write` exposing `vision.max_history_images` and `vision.max_image_dimension`.
  - User image ingestion respecting live `max_image_dimension`.
  - `SetModel`, `HotApplyImageLimit`, and `thread/context/read` preserving `min(user, model)` semantics.

- [ ] **Step 1: Write failing tests in `settings_rpc.rs` and `server/tests/`**

Add tests verifying:
1. `settings/read` and `settings/write` roundtrip `vision.max_history_images` and `vision.max_image_dimension` (and reject out-of-range values).
2. `prepare_turn_core` resizes an attached image according to the supplied/live `max_image_dimension` (e.g., 1200x600 image resized to max edge 512 when configured to 512).
3. `HotApplyImageLimit` and `SetModel` update `next_config.request_max_images` (model cap) while keeping `next_config.user_max_history_images` intact, and update `inspector` metadata `request_max_images` to `min(user, model)`.
4. `thread/context/read` (cold & warm) reports `min(user, model)` as `request_max_images`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo test -p yi-agent-app-server settings_rpc`
Expected: FAIL.

- [ ] **Step 3: Implement changes in `yi-agent-app-server` (and fix any `RuntimeConfig` literal in `yi-agent-subagent` / `yi-agent-web` if needed)**

1. `settings_rpc.rs`:
   - In `current_value`: add arms for `"vision.max_history_images"` and `"vision.max_image_dimension"`.
2. `server/turn/mod.rs`:
   - Pass `max_image_dimension: u32` into `prepare_turn_core` (derived at callers from `runtime_settings.map(|b| b.max_image_dimension()).unwrap_or(cfg.max_image_dimension)` or `DEFAULT_MAX_IMAGE_DIMENSION`).
   - Replace `prepare_image_file(&stored_abs, ImageDetail::High, resolve_budget())` with `prepare_image_file_with_max_dim(&stored_abs, ImageDetail::High, resolve_budget(), max_image_dimension)`.
3. `server/turn/command.rs`:
   - `metadata_from_agent` / `sync_model_metadata` / `HotApplyImageLimit`: use `agent_cfg.effective_request_max_images()` or `combine_max_images(user_cap, model_cap)` so `inspector` metadata always reflects `min(user, model)` and never overwrites `user_max_history_images`.
4. `rpc/thread/content/context_read.rs`:
   - Cold path: `request_max_images: combine_max_images(live_user_cap, effective.model_max_images)` (where `live_user_cap` comes from `runtime_settings.as_ref().map(|b| b.max_history_images()).unwrap_or(effective.max_history_images)`).
   - Warm path: also refresh `request_max_images` if `runtime_settings` has a newer `max_history_images` or combine with session's model limit.

- [ ] **Step 4: Run `yi-agent-app-server` and workspace check**

Run: `cd .worktrees/feat-vision-image-settings/yi-agent-rs && cargo check --workspace --all-targets --all-features && cargo test -p yi-agent-app-server --lib settings_rpc`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/feat-vision-image-settings
cargo fmt --manifest-path yi-agent-rs/Cargo.toml --all
git add yi-agent-rs/
git commit -m "feat(app-server): wire vision settings into RPC, image ingest, and context limits"
```

---

### Task 6: `desktop` UI & i18n + Project Docs + Full Verification

**Files:**
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/components/SettingsRuntimeTab.test.tsx`
- Modify: `docs/project-management/` (relevant module doc + `README.md` if applicable)

**Interfaces:**
- Consumes: Task 5 (`settings/read` returning group `"vision"` with keys `"vision.max_history_images"` and `"vision.max_image_dimension"`).
- Produces: Desktop Runtime Settings tab rendering the "视觉图片 / Vision images" group with localized labels, descriptions, draft editing, save, and reset-to-default.

- [ ] **Step 1: Write failing frontend test in `SettingsRuntimeTab.test.tsx`**

Add a test case rendering `SettingsRuntimeTab` with `vision.max_history_images` (`value: null`, `default: ""`, `min: 1`, `max: 1000`) and `vision.max_image_dimension` (`value: null`, `default: "2048"`, `min: 256`, `max: 6000`), asserting:
- The `视觉图片` group heading and hint render;
- Both field labels and descriptions render in zh/en;
- Editing `vision.max_history_images` to `12` and `vision.max_image_dimension` to `1024` and clicking Save sends the expected patch `{ vision: { max_history_images: 12, max_image_dimension: 1024 } }` (or dotted keys matching existing `SettingsRuntimeTab` contract).

- [ ] **Step 2: Run frontend tests to verify failure**

Run: `cd .worktrees/feat-vision-image-settings/desktop && npm test -- SettingsRuntimeTab.test.tsx`
Expected: FAIL (missing group/field labels).

- [ ] **Step 3: Update `SettingsRuntimeTab.tsx` and zh/en i18n dictionaries**

1. `desktop/src/components/SettingsRuntimeTab.tsx`:
   - Update `GROUP_ORDER = ["agent", "compact", "vision", "tui", "startup", "power"]`.
   - Add `vision` to `GROUP_LABEL_KEYS` and `GROUP_HINT_KEYS`.
   - Add `vision.max_history_images` and `vision.max_image_dimension` arms in `fieldLabel` and `fieldDescription`.
2. `desktop/src/lib/i18n/messages/zh/settings.ts`:
   - `"settings.runtime.group.vision": "视觉图片"`
   - `"settings.runtime.group.vision.hint": "历史图片保留数量与发送/查看时的分辨率缩放上限"`
   - `"settings.runtime.field.vision.max_history_images.label": "历史图片数量上限"`
   - `"settings.runtime.field.vision.max_history_images.description": "单次请求最多保留的最近历史图片张数（留空表示仅受模型上限约束；与模型上限冲突时取较小值）"`
   - `"settings.runtime.field.vision.max_image_dimension.label": "图片最大长边（像素）"`
   - `"settings.runtime.field.vision.max_image_dimension.description": "发送图片及默认高清看图时的长边像素上限（256–6000，默认 2048）"`
3. `desktop/src/lib/i18n/messages/en/settings.ts`:
   - Add matching English translations for all 6 keys.

- [ ] **Step 4: Run frontend tests + i18n coverage**

Run: `cd .worktrees/feat-vision-image-settings/desktop && npm test -- SettingsRuntimeTab.test.tsx i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit frontend changes**

```bash
cd .worktrees/feat-vision-image-settings
git add desktop/src/components/SettingsRuntimeTab.tsx desktop/src/components/SettingsRuntimeTab.test.tsx desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "feat(desktop): add vision image settings group to runtime settings UI"
```

- [ ] **Step 6: Final Verification (`just ci` + desktop test/build)**

Run:
- `cd .worktrees/feat-vision-image-settings/yi-agent-rs && just ci`
- `cd .worktrees/feat-vision-image-settings/desktop && npm test && npm run build`
Expected: All checks green.
