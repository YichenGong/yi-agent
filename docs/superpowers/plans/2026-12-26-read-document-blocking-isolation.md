# `read_document` Blocking Isolation, Timeout Guard, and `act_phase` Span Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Move `read_document`'s synchronous file IO and document parsing off Tokio async workers via `spawn_blocking` with a 60-second timeout, and remove the cross-`.await` synchronous `tracing::Span::enter()` guard in `act_phase`.

**Architecture:** Extract `ReadDocumentTool::extract` body into a pure synchronous `extract_sync` function executed through a dedicated `run_blocking_with_timeout` helper using `tokio::task::spawn_blocking` + `tokio::time::timeout` (default 60s, overridable via `YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS` or `ReadDocumentTool::with_timeout`). In `yi-agent-core`, drop the redundant `tool_span.enter()` inside `act_phase`'s `async move` block and rely solely on the outer `.instrument(info_span!("tool", ...))`.

**Tech Stack:** Rust, Tokio (`spawn_blocking`, `time::timeout`), `thiserror`, `tracing`

## Global Constraints

- **No new dependencies:** `yi-agent-tools/Cargo.toml` already enables `tokio` features `["process", "time", "fs", "io-util", "rt"]`; do not add crates or touch `Cargo.toml` / `rust-version`.
- **Default timeout:** 60 seconds (`DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 60`), overridable via `YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS` (positive integer seconds; invalid/zero/missing falls back to 60s).
- **Backward compatibility:** Preserve `ReadDocumentTool::new(ctx)` signature, tool schema, normal output format, `single_page_pdf` fix, and `catch_pdf_extract_panic`.
- **Verification before completion:** Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` and ensure all checks pass.
- **No `Co-Authored-By` trailer** in commit messages; use conventional commits with first line `<= 72` chars.

---

### Task 1: Add `ToolsError::DocumentTimeout` and isolate `read_document` extraction with `spawn_blocking` + 60s timeout

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/error.rs:60-66`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs:30-59`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs:464-496`
- Test: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs:1060-1073`

**Interfaces:**
- Produces:
  - `ToolsError::DocumentTimeout { seconds: u64 }` in `yi-agent-tools/src/error.rs`
  - `ReadDocumentTool::with_timeout(self, timeout: std::time::Duration) -> Self` in `yi-agent-tools/src/fs/read_document.rs`
  - `parse_timeout_secs(raw: Option<&str>) -> std::time::Duration` (private helper)
  - `run_blocking_with_timeout<F>(timeout: std::time::Duration, work: F) -> Result<String, ToolsError>` (private async helper)
  - `extract_sync(path: &Path, pages: Option<(u32, u32)>, sheet: Option<&str>, rows: Option<(u32, u32)>, max_chars: usize) -> Result<String, ToolsError>` (private sync helper)

- [ ] **Step 1: Write failing unit tests in `read_document.rs`**

Append the following tests inside `mod tests` at the end of `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` (right before the closing `}`):

```rust
    #[test]
    fn parse_timeout_secs_uses_default_on_missing_or_invalid_values() {
        assert_eq!(parse_timeout_secs(None), std::time::Duration::from_secs(60));
        assert_eq!(parse_timeout_secs(Some("")), std::time::Duration::from_secs(60));
        assert_eq!(parse_timeout_secs(Some("0")), std::time::Duration::from_secs(60));
        assert_eq!(parse_timeout_secs(Some("abc")), std::time::Duration::from_secs(60));
        assert_eq!(parse_timeout_secs(Some(" 120 ")), std::time::Duration::from_secs(120));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn run_blocking_with_timeout_does_not_block_async_worker() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let other_task_completed = Arc::new(AtomicBool::new(false));
        let flag = other_task_completed.clone();

        let other = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            flag.store(true, Ordering::SeqCst);
        });

        let result = run_blocking_with_timeout(std::time::Duration::from_secs(5), || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            Ok("done".to_string())
        })
        .await;

        other.await.unwrap();
        assert!(
            other_task_completed.load(Ordering::SeqCst),
            "sibling async task must make progress while document extraction blocks"
        );
        assert_eq!(result.unwrap(), "done");
    }

    #[tokio::test]
    async fn run_blocking_with_timeout_returns_document_timeout_error() {
        let err = run_blocking_with_timeout(std::time::Duration::from_millis(50), || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            Ok("too late".to_string())
        })
        .await
        .expect_err("slow extraction must time out");

        match &err {
            ToolsError::DocumentTimeout { seconds } => {
                assert_eq!(*seconds, 1);
            }
            other => panic!("expected DocumentTimeout, got: {other:?}"),
        }
        let tool_res: ToolResult = err.into();
        assert!(tool_res.is_error);
        assert!(
            matches!(
                tool_res.content.first(),
                Some(yi_agent_core::ContentBlock::Text(t)) if t.contains("document parse timed out after 1s")
            ),
            "unexpected tool result content: {:?}",
            tool_res.content
        );
    }

    #[tokio::test]
    async fn run_blocking_with_timeout_turns_join_panic_into_document_parse_error() {
        let err = run_blocking_with_timeout(std::time::Duration::from_secs(5), || -> Result<String, ToolsError> {
            panic!("worker boom");
        })
        .await
        .expect_err("panicking blocking task must become DocumentParse error");

        match err {
            ToolsError::DocumentParse(msg) => {
                assert!(
                    msg.contains("document parse task failed"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected DocumentParse, got: {other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn run_blocking_with_timeout_can_be_cancelled_promptly() {
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            _ = run_blocking_with_timeout(std::time::Duration::from_secs(5), || {
                std::thread::sleep(std::time::Duration::from_millis(500));
                Ok("slow".to_string())
            }) => "completed",
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => "cancelled",
        };
        assert_eq!(outcome, "cancelled");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "cancellation should not wait for blocking extraction; elapsed={:?}",
            started.elapsed()
        );
    }
```

- [ ] **Step 2: Run the new tests to verify they fail to compile**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-tools --lib fs::read_document::tests::parse_timeout_secs_uses_default_on_missing_or_invalid_values
```
Expected: FAIL with compile errors (`parse_timeout_secs`, `run_blocking_with_timeout`, `ToolsError::DocumentTimeout` not found).

- [ ] **Step 3: Add `ToolsError::DocumentTimeout` in `error.rs`**

In `yi-agent-rs/crates/yi-agent-tools/src/error.rs`, right after `DocumentTooLarge`:

```rust
    #[error("document parse timed out after {seconds}s")]
    DocumentTimeout { seconds: u64 },
```

- [ ] **Step 4: Implement `spawn_blocking` isolation and 60s timeout in `read_document.rs`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` around lines 30-58, add timeout constants, `timeout` field on `ReadDocumentTool`, `with_timeout` builder, and `parse_timeout_secs` / `resolve_extract_timeout`:

```rust
/// 返回正文的字符上限，超出则截断并说明。
const DEFAULT_MAX_CHARS: usize = 100_000;
const MAX_CHARS_ENV: &str = "YI_AGENT_READ_DOCUMENT_MAX_CHARS";

/// 单次文档读取与解析的默认超时（秒）。
const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 60;
const TIMEOUT_SECS_ENV: &str = "YI_AGENT_READ_DOCUMENT_TIMEOUT_SECS";

pub struct ReadDocumentTool {
    ctx: Arc<ToolsContext>,
    max_chars: usize,
    timeout: std::time::Duration,
}

impl ReadDocumentTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self {
            ctx,
            max_chars: resolve_max_chars(),
            timeout: resolve_extract_timeout(),
        }
    }

    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

fn parse_timeout_secs(raw: Option<&str>) -> std::time::Duration {
    let secs = raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_EXTRACT_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

fn resolve_extract_timeout() -> std::time::Duration {
    let raw = std::env::var(TIMEOUT_SECS_ENV).ok();
    parse_timeout_secs(raw.as_deref())
}
```

2. Replace `impl ReadDocumentTool { async fn extract(...) ... }` (around lines 464-495) with `extract`, `run_blocking_with_timeout`, and `extract_sync`:

```rust
impl ReadDocumentTool {
    async fn extract(
        &self,
        path: &Path,
        pages: Option<(u32, u32)>,
        sheet: Option<&str>,
        rows: Option<(u32, u32)>,
    ) -> Result<String, ToolsError> {
        let path = path.to_path_buf();
        let sheet = sheet.map(str::to_owned);
        let max_chars = self.max_chars;
        run_blocking_with_timeout(self.timeout, move || {
            extract_sync(&path, pages, sheet.as_deref(), rows, max_chars)
        })
        .await
    }
}

async fn run_blocking_with_timeout<F>(
    timeout: std::time::Duration,
    work: F,
) -> Result<String, ToolsError>
where
    F: FnOnce() -> Result<String, ToolsError> + Send + 'static,
{
    let handle = tokio::task::spawn_blocking(work);
    match tokio::time::timeout(timeout, handle).await {
        Ok(Ok(res)) => res,
        Ok(Err(join_err)) => Err(ToolsError::DocumentParse(format!(
            "document parse task failed: {join_err}"
        ))),
        Err(_elapsed) => Err(ToolsError::DocumentTimeout {
            seconds: timeout.as_secs().max(1),
        }),
    }
}

fn extract_sync(
    path: &Path,
    pages: Option<(u32, u32)>,
    sheet: Option<&str>,
    rows: Option<(u32, u32)>,
    max_chars: usize,
) -> Result<String, ToolsError> {
    let size = std::fs::metadata(path).map_err(ToolsError::Io)?.len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(ToolsError::DocumentTooLarge {
            size,
            max: MAX_DOCUMENT_BYTES,
        });
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = read_bounded(path, MAX_DOCUMENT_BYTES as usize)?;
    read_document_body(
        &bytes,
        &path.display().to_string(),
        &ext,
        pages,
        sheet,
        rows,
        max_chars,
    )
}
```

- [ ] **Step 5: Run `yi-agent-tools` tests to verify all pass**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-tools
```
Expected: PASS (all existing `read_document` tests + 5 new tests pass).

- [ ] **Step 6: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/error.rs yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs
git commit -m "fix(tools): run read_document extraction in spawn_blocking with 60s timeout"
```

---

### Task 2: Remove cross-`.await` synchronous `tool_span.enter()` in `act_phase`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2546-2551`

**Interfaces:**
- Consumes: Outer `.instrument(info_span!("tool", name = %name, id = %id))` at `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2669`.
- Produces: Clean async span lifecycle in `act_phase` without holding `tracing::span::Entered` across `.await`.

- [ ] **Step 1: Verify the exact lines in `agent.rs`**

Inspect `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2540-2560` and confirm lines 2547-2548 are:

```rust
                let tool_span = info_span!("tool_call", tool = %name, id = %id);
                let _enter = tool_span.enter();
```

and line 2669 is:

```rust
            .instrument(info_span!("tool", name = %name, id = %id))
```

- [ ] **Step 2: Remove the redundant cross-`.await` `tool_span.enter()`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, remove those two lines so the block begins directly with:

```rust
            async move {
                info!(input = %input, "tool call start");
```

- [ ] **Step 3: Run `yi-agent-core` tests**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-core
```
Expected: PASS.

- [ ] **Step 4: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "fix(core): remove cross-await tracing span guard in act_phase"
```

---

### Task 3: Format, full CI verification, and project-management sync

**Files:**
- Check/Modify (if applicable): `docs/project-management/` (only if a corresponding tracking entry exists or needs updating per `CLAUDE.md`)

- [ ] **Step 1: Run `cargo fmt --all` and full `just ci`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: Exit 0, zero warnings, all checks green.

- [ ] **Step 2: Verify `git status` and commit any formatting or tracking updates**

If `cargo fmt` or `docs/project-management/` produced changes, commit them with a conventional commit message; otherwise confirm clean working tree ready for merge.
