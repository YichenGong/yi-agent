//! 启动自动续跑（Boot Auto-Resume）端到端集成测试（Task 6）。
//!
//! 走真实 `serve()` 启动路径：在 `serve()` 启动前（Harness 构造期的 `boot_seed`
//! 回调）预置 `<resident_dir>/active-sessions.json` 与隔离 workdir 里的
//! `ThreadStore` 夹具，再用可控的 mock provider 观察续跑提示词、工具广告、
//! 账本清理与 `thread/listAll` 状态。

use super::*;

use crate::active_session_ledger::{ActiveSessionEntry, ActiveSessionLedger, LedgerSessionStatus};
use std::path::Path;

/// 与 `server/auto_resume.rs` 逐字一致的续跑提示词（Spec §3.3.3）。
const NORMAL_RECOVERY_PROMPT: &str = "[系统自动恢复] 上一轮执行因进程意外重启而中断。请先查看当前对话历史与工作区文件状态，核对中断前已完成的步骤（避免重复已生效的修改或副作用），然后直接继续完成未完成的任务。";
const KANBAN_RECOVERY_PROMPT: &str = "[系统自动恢复] 上一轮看板卡片执行因进程意外重启而中断。请先查看对话历史、当前 git/工作区状态以及原任务要求，核对中断前已完成的步骤，继续完成实现与验证，并按原看板契约汇报最终结果。";

/// 一次被记录的 provider 对话调用（标题请求短路、不计入）。
#[derive(Clone, Default, Debug)]
struct RecordedCall {
    user_texts: Vec<String>,
    tool_names: Vec<String>,
    tool_results: Vec<String>,
}

#[derive(Default)]
struct AutoResumeProvider {
    calls: Arc<std::sync::Mutex<Vec<RecordedCall>>>,
    /// 非 `None` 时第一次对话调用在产出事件前先等该 gate 放行：让用例能在
    /// 续跑 turn 收尾清账本之前，观察到 `record_running` 落盘的真实条目。
    hold_first_call: Option<Arc<tokio::sync::Semaphore>>,
    /// 非 `None` 时第一次对话调用改为发一条 `bash` 工具调用（该值为命令），
    /// 第二次调用（看到工具结果后）再以文本收尾。
    first_tool_command: Option<String>,
}

impl AutoResumeProvider {
    fn new() -> Self {
        Self::default()
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn saw_user_text(&self, needle: &str) -> bool {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|c| c.user_texts.iter().any(|t| t.contains(needle)))
    }

    fn saw_exact_user_text(&self, expected: &str) -> bool {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|c| c.user_texts.iter().any(|t| t == expected))
    }

    fn saw_tool(&self, tool: &str) -> bool {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|c| c.tool_names.iter().any(|n| n == tool))
    }

    fn saw_tool_result(&self, needle: &str) -> bool {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|c| c.tool_results.iter().any(|t| t.contains(needle)))
    }
}

#[async_trait]
impl yi_agent_core::Provider for AutoResumeProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        // 标题请求短路，与既有测试 provider 同口径（标题也会走同一个 provider）。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(Box::pin(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])));
        }
        let user_texts = req
            .messages
            .iter()
            .filter(|m| m.role == yi_agent_core::Role::User)
            .flat_map(|m| {
                m.content.iter().filter_map(|b| match b {
                    yi_agent_core::ContentBlock::Text(t) => Some(t.clone()),
                    _ => None,
                })
            })
            .collect();
        let tool_names = req.tools.iter().map(|t| t.name.clone()).collect();
        let tool_results = req
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                yi_agent_core::ContentBlock::ToolResult { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|c| match c {
                            yi_agent_core::ContentBlock::Text(t) => Some(t.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .collect();
        let call_index = {
            let mut calls = self.calls.lock().unwrap_or_else(|p| p.into_inner());
            calls.push(RecordedCall {
                user_texts,
                tool_names,
                tool_results,
            });
            calls.len()
        };
        if call_index == 1
            && let Some(gate) = &self.hold_first_call
        {
            let _permit = gate.acquire().await;
        }
        if call_index == 1
            && let Some(command) = &self.first_tool_command
        {
            return Ok(Box::pin(futures::stream::iter(vec![
                E::ToolUseStart {
                    id: "bash-env-1".into(),
                    name: "bash".into(),
                },
                E::ToolUseDelta {
                    id: "bash-env-1".into(),
                    partial_json: serde_json::json!({ "command": command }).to_string(),
                },
                E::ToolUseEnd {
                    id: "bash-env-1".into(),
                },
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])))
    }
}

fn provider_factory(
    provider: Arc<AutoResumeProvider>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &std::path::Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    let provider: Arc<dyn yi_agent_core::Provider> = provider;
    move |session, cwd, mode, ctx| {
        build_test_agent_with_provider(Arc::clone(&provider), session, cwd, mode, ctx)
    }
}

fn auto_resume_cfg(workdir: &Path) -> RuntimeConfig {
    let mut cfg = test_config();
    cfg.workdir = workdir.to_path_buf();
    cfg
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn ledger_entries(resident_dir: &Path) -> Vec<ActiveSessionEntry> {
    ActiveSessionLedger::new(resident_dir).load_from_disk()
}

fn seed_thread_meta(
    workdir: &Path,
    tid: &str,
    driver_project: Option<&str>,
    driver_ref: Option<&str>,
) {
    let meta = crate::thread_store::ThreadMeta {
        thread_id: tid.into(),
        cwd: workdir.to_string_lossy().into(),
        model: "m".into(),
        created_at: 1,
        updated_at: 1,
        title: Some("seeded".into()),
        permission_mode: crate::thread_store::ThreadMode::Normal,
        pin_seq: None,
        driver_project: driver_project.map(str::to_string),
        driver_ref: driver_ref.map(str::to_string),
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        preserve_thinking: true,
        avatar: None,
        content_epoch: 0,
        last_item_id: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        sandbox_baseline: None,
        forked_from: None,
        extra_roots: Vec::new(),
        role: None,
    };
    crate::thread_store::ThreadStore::new(workdir)
        .create(&meta)
        .unwrap();
}

/// 预置一段崩溃残留的 `.partial.json`，满足 `restore_for_driver` 的严格读取要求。
fn seed_interrupted_partial(workdir: &Path, tid: &str) {
    crate::thread_store::ThreadStore::new(workdir)
        .write_partial(
            tid,
            &crate::thread_store::PartialTurn {
                turn_id: format!("turn-{tid}-orig"),
                items: vec![crate::protocol::Item::UserMessage {
                    id: format!("user-turn-{tid}-orig"),
                    text: "interrupted task".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links: Vec::new(),
                    quotes: Vec::new(),
                }],
                messages: vec![yi_agent_core::Message::user("interrupted task")],
                usage: None,
                usage_total: None,
                started_at: None,
            },
        )
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn seed_ledger_entry(
    ledger: &ActiveSessionLedger,
    tid: &str,
    cwd: &Path,
    recovery_attempts: u32,
    status: LedgerSessionStatus,
    updated_at: i64,
    driver_project: Option<&str>,
    driver_ref: Option<&str>,
    persistent_mode: bool,
) {
    seed_ledger_entry_with(
        ledger,
        tid,
        cwd,
        &format!("turn-{tid}-orig"),
        recovery_attempts,
        status,
        updated_at,
        driver_project,
        driver_ref,
        Vec::new(),
        persistent_mode,
    );
}

/// [`seed_ledger_entry`] 的完整版：可指定 `root_turn_id` 与 `extra_session_env`，
/// 供边界用例观察恢复链路的延续与看板环境变量注入。
#[allow(clippy::too_many_arguments)]
fn seed_ledger_entry_with(
    ledger: &ActiveSessionLedger,
    tid: &str,
    cwd: &Path,
    root_turn_id: &str,
    recovery_attempts: u32,
    status: LedgerSessionStatus,
    updated_at: i64,
    driver_project: Option<&str>,
    driver_ref: Option<&str>,
    extra_session_env: Vec<(String, String)>,
    persistent_mode: bool,
) {
    ledger.record_running(ActiveSessionEntry {
        thread_id: tid.to_string(),
        cwd: cwd.to_string_lossy().into(),
        turn_id: format!("turn-{tid}-orig"),
        root_turn_id: root_turn_id.to_string(),
        recovery_attempts,
        status,
        started_at: updated_at,
        updated_at,
        driver_project: driver_project.map(str::to_string),
        driver_ref: driver_ref.map(str::to_string),
        extra_session_env,
        persistent_mode,
    });
}

async fn initialize_response(h: &mut Harness) -> serde_json::Value {
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    h.read_matching(64, |v| v.get("id") == Some(&json!(1)))
        .await
}

async fn wait_until(mut cond: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        if cond() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn transcript_has(workdir: &Path, tid: &str, needle: &str) -> bool {
    crate::thread_store::ThreadStore::new(workdir)
        .load(tid)
        .ok()
        .flatten()
        .is_some_and(|loaded| {
            loaded.messages.iter().any(|m| {
                m.content.iter().any(|b| match b {
                    yi_agent_core::ContentBlock::Text(t) => t.contains(needle),
                    _ => false,
                })
            })
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_resumes_interrupted_normal_session_and_clears_ledger() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-normal";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                None,
                None,
                false,
            );
        },
    )
    .await;
    // `initialize` 响应只在 `run_boot_auto_resume` 返回之后才可能到达：它同时是
    // 「启动续跑已开始投递」的同步栅栏。
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    let workdir = h.workdir.clone();
    wait_until(
        || {
            provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workdir, tid, "ok")
        },
        "normal-session recovery to run, persist and clear the ledger",
    )
    .await;

    assert!(
        provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "mock provider must receive the exact normal recovery prompt; calls={:?}",
        provider.calls()
    );
    assert!(
        !provider.saw_user_text(KANBAN_RECOVERY_PROMPT),
        "a plain session must not receive the kanban recovery prompt"
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared after the recovered turn completes"
    );
    assert!(
        transcript_has(&workdir, tid, "ok"),
        "the recovered turn's assistant output must be persisted"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_resumes_kanban_card_with_driver_prompt() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-kanban";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, Some("demo-project"), Some("kanban/card-1"));
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                Some("demo-project"),
                Some("kanban/card-1"),
                false,
            );
        },
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    let workdir = h.workdir.clone();
    wait_until(
        || {
            provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workdir, tid, "ok")
        },
        "kanban-card recovery to run, persist and clear the ledger",
    )
    .await;

    assert!(
        provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT),
        "mock provider must receive the exact kanban recovery prompt; calls={:?}",
        provider.calls()
    );
    assert!(
        !provider.saw_user_text(NORMAL_RECOVERY_PROMPT),
        "a kanban card must not receive the plain-session recovery prompt"
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared after the kanban recovery turn completes"
    );
    assert!(
        transcript_has(&workdir, tid, "ok"),
        "the kanban recovery turn must be persisted after cold assembly"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_skips_awaiting_approval_and_clears_entry() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-approval";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::AwaitingApproval,
                now_secs(),
                None,
                None,
                false,
            );
        },
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    // 等 initialize 回来 = run_boot_auto_resume 已返回：AwaitingApproval 必须已被
    // 过滤并清理，且从未调用 provider。
    assert!(
        ledger_entries(h.resident_dir.path()).is_empty(),
        "an AwaitingApproval entry must be dropped and removed from the ledger"
    );
    assert_eq!(
        provider.call_count(),
        0,
        "an AwaitingApproval session must not be resumed: calls={:?}",
        provider.calls()
    );

    let ws = h.workdir.to_string_lossy().into_owned();
    add_workspace(&mut h, 2, &ws).await;
    let list = list_all(&mut h).await;
    assert_ne!(
        find_listed(&list, tid)["status"],
        json!("running"),
        "the skipped session must not be reported as running: {list}"
    );
    assert_eq!(
        find_listed(&list, tid)["status"],
        json!("idle"),
        "the skipped session stays cold/idle: {list}"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_enforces_crash_loop_limit_and_stale_ttl() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid_loop = "thread-boot-crashloop";
    let tid_stale = "thread-boot-stale";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid_loop, None, None);
            seed_interrupted_partial(workdir, tid_loop);
            seed_thread_meta(workdir, tid_stale, None, None);
            seed_interrupted_partial(workdir, tid_stale);

            let ledger = ActiveSessionLedger::new(resident_dir);
            let now = now_secs();
            seed_ledger_entry(
                &ledger,
                tid_loop,
                workdir,
                3,
                LedgerSessionStatus::Running,
                now,
                None,
                None,
                false,
            );
            seed_ledger_entry(
                &ledger,
                tid_stale,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now - 90_000,
                None,
                None,
                false,
            );
        },
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    assert!(
        ledger_entries(h.resident_dir.path()).is_empty(),
        "crash-loop and stale entries must both be dropped and removed"
    );
    assert_eq!(
        provider.call_count(),
        0,
        "neither guard-skipped session may be resumed: calls={:?}",
        provider.calls()
    );

    let ws = h.workdir.to_string_lossy().into_owned();
    add_workspace(&mut h, 2, &ws).await;
    let list = list_all(&mut h).await;
    for tid in [tid_loop, tid_stale] {
        assert_eq!(
            find_listed(&list, tid)["status"],
            json!("idle"),
            "guarded session {tid} must stay idle: {list}"
        );
    }

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_is_noop_when_flag_disabled() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-disabled";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(false),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                None,
                None,
                false,
            );
        },
    )
    .await;

    let init = initialize_response(&mut h).await;
    assert_eq!(
        init["result"]["capabilities"]["auto_resume_on_restart"],
        json!(false),
        "initialize must report the flag off: {init}"
    );
    // initialize 已返回 = 启动续跑早已返回；开关关时必须零副作用。
    let entries = ledger_entries(h.resident_dir.path());
    assert_eq!(
        entries.len(),
        1,
        "gate off must leave the pre-existing ledger untouched: {entries:?}"
    );
    assert_eq!(entries[0].thread_id, tid);
    assert_eq!(
        provider.call_count(),
        0,
        "gate off must not trigger any provider recovery call: calls={:?}",
        provider.calls()
    );

    // 普通 turn 照常可用（证明关闭的只是自动恢复，不是服务本身）。
    let start = rpc(&mut h, 2, "thread/start", json!({})).await;
    let new_tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h,
        3,
        "turn/start",
        json!({
            "threadId": new_tid,
            "input": [{ "type": "text", "text": "hello world" }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let workdir = h.workdir.clone();
    wait_until(
        || {
            provider.saw_user_text("hello world")
                && crate::thread_store::ThreadStore::new(&workdir)
                    .persisted_item_count_for_test(&new_tid)
                    .is_ok_and(|n| n > 0)
        },
        "the normal turn to reach the provider and persist",
    )
    .await;

    assert!(
        !provider.saw_user_text(NORMAL_RECOVERY_PROMPT)
            && !provider.saw_user_text(KANBAN_RECOVERY_PROMPT),
        "gate off must never send a recovery prompt: calls={:?}",
        provider.calls()
    );
    // 普通 turn 的收尾不得凭空删掉那条预置账本（它不是本轮会话）。账本写入
    // 不再受 auto_resume 开关门控，因此这里只断言预置条目仍在。
    let entries = ledger_entries(h.resident_dir.path());
    assert!(
        entries.iter().any(|e| e.thread_id == tid),
        "the seeded ledger entry must still be there after a normal turn: {entries:?}"
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_restores_persistent_mode_when_both_flags_enabled() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-persistent";
    let provider = Arc::new(AutoResumeProvider::new());
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        true,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                None,
                None,
                true,
            );
        },
    )
    .await;

    let init = initialize_response(&mut h).await;
    assert_eq!(
        init["result"]["capabilities"]["auto_resume_on_restart"],
        json!(true),
        "auto-resume capability must be on: {init}"
    );
    assert_eq!(
        init["result"]["capabilities"]["persistent_mode"],
        json!(true),
        "persistent-mode capability must be on: {init}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    let workdir = h.workdir.clone();
    wait_until(
        || {
            provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workdir, tid, "ok")
        },
        "persistent-mode recovery turn to run and clear the ledger",
    )
    .await;

    // 持久模式的观察口径：provider 看到 `sleep` 工具被广告出来（工具过滤按
    // controller.is_enabled() 实时判定，见 yi-agent-core 的 visible_tool_schemas）。
    assert!(
        provider.saw_tool(yi_agent_core::SLEEP_TOOL_NAME),
        "the recovered turn must advertise the sleep tool when persistent mode is restored; calls={:?}",
        provider.calls()
    );
    assert!(
        provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "the recovered turn must still receive the recovery prompt"
    );

    h.shutdown().await;
}

/// Crash-loop 边界：`recovery_attempts == 2`（未达 `MAX_RECOVERY_ATTEMPTS == 3`）
/// 的条目仍可续跑；续跑期间账本该条目必须是推进后的 `recovery_attempts == 3`，
/// 且 `root_turn_id` 原样保留（`RecoveryContext { root_turn_id, attempt: 2 + 1 }`
/// 路径），续跑 turn 完成后账本清空。
#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_resumes_at_attempt_two_and_advances_to_three() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-attempt-boundary";
    const ROOT_TURN_ID: &str = "turn-root-attempt-two";
    // 语义为「0 张许可证」：首次 provider 调用停在此处，让用例能在续跑 turn
    // 收尾清账本之前观察到 driver `record_running` 落盘的真实条目。
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&gate)),
        ..Default::default()
    });
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry_with(
                &ledger,
                tid,
                workdir,
                ROOT_TURN_ID,
                2,
                LedgerSessionStatus::Running,
                now_secs(),
                None,
                None,
                Vec::new(),
                false,
            );
        },
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    let workdir = h.workdir.clone();
    wait_until(
        || {
            ledger_entries(&resident).iter().any(|entry| {
                entry.thread_id == tid
                    && entry.recovery_attempts == 3
                    && entry.root_turn_id == ROOT_TURN_ID
            })
        },
        "the in-flight attempt-2 recovery turn to persist attempt 3 with the root turn id preserved",
    )
    .await;
    // 放行首次 provider 调用，让续跑 turn 走完并清账本。
    gate.add_permits(1);

    wait_until(
        || {
            provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workdir, tid, "ok")
        },
        "the attempt-2 recovery turn to complete and clear the ledger",
    )
    .await;

    assert!(
        provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "an entry at recovery_attempts == 2 must still be resumed; calls={:?}",
        provider.calls()
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared after the recovery turn completes"
    );
    assert!(
        transcript_has(&workdir, tid, "ok"),
        "the recovered turn's assistant output must be persisted"
    );

    h.shutdown().await;
}

/// 看板驱动会话的 `extra_session_env` 必须在冷恢复后真正进入恢复会话的 shell：
/// provider 先发一次真实 `bash` 工具调用 `echo "[$KANBAN_HANDLE]"`，第二次调用
/// 收到的工具结果必须含 `[h-1]`。断言打在真跑起来的子进程上，而不是「参数传过
/// 去了」（否则只证明账本往返，不证明 shell 看得见句柄）。
#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_propagates_extra_session_env_to_restored_shell() {
    let dir = tempfile::TempDir::new().unwrap();
    let tid = "thread-boot-kanban-env";
    let provider = Arc::new(AutoResumeProvider {
        first_tool_command: Some(r#"echo "[$KANBAN_HANDLE]""#.to_string()),
        ..Default::default()
    });
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(dir.path()),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, Some("demo-project"), Some("kanban/card-env"));
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry_with(
                &ledger,
                tid,
                workdir,
                &format!("turn-{tid}-orig"),
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                Some("demo-project"),
                Some("kanban/card-env"),
                vec![("KANBAN_HANDLE".to_string(), "h-1".to_string())],
                false,
            );
        },
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    let workdir = h.workdir.clone();
    wait_until(
        || {
            provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT)
                && provider.saw_tool_result("[h-1]")
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workdir, tid, "ok")
        },
        "the restored kanban shell to observe extra_session_env and finish",
    )
    .await;

    assert!(
        provider.saw_tool("bash"),
        "the restored session must carry the real bash tool; calls={:?}",
        provider.calls()
    );
    assert!(
        provider.saw_tool_result("[h-1]"),
        "the restored shell must receive the seeded KANBAN_HANDLE env; calls={:?}",
        provider.calls()
    );
    assert!(
        provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT),
        "the recovered kanban turn must still receive the kanban recovery prompt"
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared after the kanban recovery turn completes"
    );

    h.shutdown().await;
}

/// Task 1: a genuinely first turn (brand-new thread, empty history) interrupted
/// before its very first `ItemCompleted` must still leave the current turn's
/// `User` message inside `<tid>.partial.json`, so `restore_for_driver` does not
/// reject it with "has items but no restorable messages" and boot auto-resume
/// recovers the session.
#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_recovers_first_turn_before_first_item_completes() {
    const USER_TEXT: &str = "first turn before any item completes";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    // Server 1: a brand-new thread whose first turn blocks inside the provider
    // before producing any ItemCompleted. Only the turn-start checkpoint exists.
    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider1 = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h1 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider1)),
        crate::auto_resume_gate::constant(true),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h1).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let start = rpc(&mut h1, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h1,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let partial_path = workdir
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    let resident1 = h1.resident_dir.path().to_path_buf();
    wait_until(
        || {
            partial_path.exists()
                && provider1.call_count() >= 1
                && ledger_entries(&resident1)
                    .iter()
                    .any(|e| e.thread_id == tid)
        },
        "the first turn's initial checkpoint, provider arrival and ledger entry",
    )
    .await;

    // Invariant under test: the turn-start checkpoint carries the current turn's
    // User message in `messages` (no ItemCompleted has triggered a flushed rewrite).
    let partial: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&partial_path).unwrap()).unwrap();
    let messages = partial["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("checkpoint must carry a messages array: {partial}"));
    let has_user_text = messages.iter().any(|m| {
        m["role"] == json!("User")
            && m["content"].as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b["Text"].as_str().is_some_and(|t| t.contains(USER_TEXT)))
            })
    });
    assert!(
        has_user_text,
        "turn-start checkpoint must include the current turn's User message; messages={messages:?}"
    );

    // Snapshot the ledger before h1 (and its TempDir resident_dir) is torn down,
    // then simulate a crash: shut down server 1 without any ItemCompleted ever
    // having been produced (the provider stays blocked forever).
    let ledger_bytes =
        std::fs::read(resident1.join(crate::active_session_ledger::LEDGER_FILE_NAME))
            .expect("server 1 must have persisted an active-session ledger entry");
    h1.shutdown().await;

    // Server 2: boots against the same workdir + ledger with auto-resume on.
    let provider2 = Arc::new(AutoResumeProvider::new());
    let mut h2 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider2)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, _workdir| {
            std::fs::write(
                resident_dir.join(crate::active_session_ledger::LEDGER_FILE_NAME),
                &ledger_bytes,
            )
            .unwrap();
        },
    )
    .await;
    let init = initialize_response(&mut h2).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident2 = h2.resident_dir.path().to_path_buf();
    let recovery_workdir = h2.workdir.clone();
    wait_until(
        || {
            provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident2).is_empty()
                && transcript_has(&recovery_workdir, &tid, "ok")
        },
        "boot auto-resume to restore the first-turn checkpoint and finish the recovery turn",
    )
    .await;

    assert!(
        provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "the recovered turn must receive the exact normal recovery prompt; calls={:?}",
        provider2.calls()
    );
    assert!(
        provider2.saw_user_text(USER_TEXT),
        "the recovered history must preserve the original user message; calls={:?}",
        provider2.calls()
    );
    assert!(
        transcript_has(&recovery_workdir, &tid, USER_TEXT),
        "the persisted recovered transcript must contain the original user message"
    );
    assert!(
        ledger_entries(&resident2).is_empty(),
        "the ledger entry must be cleared after the recovered turn completes"
    );

    // Once server 2 restored the checkpoint and finished the recovery turn, the
    // persisted history must also pass the strict restore path used by the driver.
    let loaded = crate::thread_store::ThreadStore::new(&recovery_workdir)
        .restore_for_driver(&tid, &recovery_workdir)
        .expect("strict restore must succeed after the recovered turn persisted")
        .expect("the thread must have persisted history");
    assert!(
        loaded.messages.iter().any(|m| {
            m.content.iter().any(|b| match b {
                yi_agent_core::ContentBlock::Text(t) => t.contains(USER_TEXT),
                _ => false,
            })
        }),
        "strict restore must surface the original user message in history"
    );

    h2.shutdown().await;
}

/// Task 3: `active-sessions.json` is an always-on runtime index. A turn that was
/// already running while `auto_resume_on_restart` was still off must leave a
/// ledger entry behind, so that booting the next server with the flag enabled
/// still recovers it.
#[tokio::test(flavor = "multi_thread")]
async fn boot_auto_resume_recovers_session_started_before_flag_was_enabled() {
    const USER_TEXT: &str = "turn started while auto-resume flag was off";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    // Server 1: flag OFF, turn parks inside the provider so no ItemCompleted is
    // produced and the ledger entry is never removed by a turn completion.
    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider1 = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h1 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider1)),
        crate::auto_resume_gate::constant(false),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h1).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );
    assert_eq!(
        init["result"]["capabilities"]["auto_resume_on_restart"],
        json!(false),
        "server 1 must report the flag off: {init}"
    );

    let start = rpc(&mut h1, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h1,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let partial_path = workdir
        .join(".yi-agent/threads")
        .join(format!("{tid}.partial.json"));
    let resident1 = h1.resident_dir.path().to_path_buf();
    wait_until(
        || {
            partial_path.exists()
                && provider1.call_count() >= 1
                && ledger_entries(&resident1)
                    .iter()
                    .any(|e| e.thread_id == tid)
        },
        "the turn's checkpoint, provider arrival and ledger entry written while the flag was off",
    )
    .await;

    // Snapshot the ledger before h1 and its resident_dir are torn down, then
    // simulate a crash: shut down server 1 with the provider still parked.
    let ledger_bytes =
        std::fs::read(resident1.join(crate::active_session_ledger::LEDGER_FILE_NAME))
            .expect("server 1 must persist an active-session ledger entry even with the flag off");
    h1.shutdown().await;

    // Server 2: same workdir + the ledger snapshot, now with the flag ON.
    let provider2 = Arc::new(AutoResumeProvider::new());
    let mut h2 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider2)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, _workdir| {
            std::fs::write(
                resident_dir.join(crate::active_session_ledger::LEDGER_FILE_NAME),
                &ledger_bytes,
            )
            .unwrap();
        },
    )
    .await;
    let init = initialize_response(&mut h2).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident2 = h2.resident_dir.path().to_path_buf();
    let recovery_workdir = h2.workdir.clone();
    wait_until(
        || {
            provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident2).is_empty()
                && transcript_has(&recovery_workdir, &tid, "ok")
        },
        "boot auto-resume to recover the session that started while the flag was off",
    )
    .await;

    assert!(
        provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "the recovered turn must receive the exact normal recovery prompt; calls={:?}",
        provider2.calls()
    );
    assert!(
        provider2.saw_user_text(USER_TEXT),
        "the recovered history must preserve the original user message; calls={:?}",
        provider2.calls()
    );
    assert!(
        !provider2.saw_user_text(KANBAN_RECOVERY_PROMPT),
        "a plain session must not receive the kanban recovery prompt"
    );
    assert!(
        transcript_has(&recovery_workdir, &tid, USER_TEXT),
        "the persisted recovered transcript must contain the original user message"
    );
    assert!(
        ledger_entries(&resident2).is_empty(),
        "the ledger entry must be cleared after the recovered turn completes"
    );

    h2.shutdown().await;
}

/// 持锁子进程的守门人：无论测试正常结束还是断言 panic，都 kill + reap，避免
/// 留下一个睡 30s 的子进程。
#[cfg(unix)]
struct ChildGuard(std::process::Child);

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 起既有的 `child_holds_thread_lock` libtest 子进程（它用 `LOCK_EX|LOCK_NB`
/// flock 住 `YI_LOCK_PATH`、打印 `LOCK_HELD` 后沉睡），并等到它报告已持锁。
#[cfg(unix)]
fn spawn_thread_lock_holder(lock_path: &Path) -> ChildGuard {
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args([
            "--exact",
            "server::tests::child_holds_thread_lock",
            "--nocapture",
            "--ignored",
        ])
        .env("YI_LOCK_PATH", lock_path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // libtest prints its banner first, so read line-by-line until LOCK_HELD.
    {
        use std::io::{BufRead, BufReader};
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut seen = String::new();
        let mut got = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            seen.push_str(&line);
            if line.contains("LOCK_HELD") {
                got = true;
                break;
            }
        }
        assert!(got, "lock-holder child must report LOCK_HELD, got: {seen}");
    }
    ChildGuard(child)
}

/// 启动续跑遇到跨进程 `thread.lock` 瞬时竞争（旧 sidecar 尚未完全退出）时，
/// `run_boot_auto_resume` 必须有界退避重试，而不是立刻把条目当作失败丢弃。
#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn boot_auto_resume_retries_transient_busy_thread_lock() {
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();
    let tid = "thread-boot-busy-lock";
    let provider = Arc::new(AutoResumeProvider::new());

    // Hold a REAL cross-process lock on the thread before the server boots:
    // in-process `acquire_thread_lock` is process-idempotent (same Arc), so the
    // flock only manifests from a separate process.
    let lock_path = crate::thread_store::thread_lock_path(&workdir.join(".yi-agent/threads"), tid);
    let mut holder = spawn_thread_lock_holder(&lock_path);

    // 持锁到「首次 restore 一定已撞上 Busy」之后，再在重试预算（100+200+400+800
    // = 1500ms）之内释放：600ms 既覆盖 harness 构造 + serve 启动这段前置耗时，
    // 又落在第 4 次尝试（700ms）之前。
    let release_after = Duration::from_millis(600);
    let holder_pid = holder.0.id();
    let killer = tokio::spawn(async move {
        tokio::time::sleep(release_after).await;
        // SAFETY: 对已知子进程 pid 调 kill(2)；ESRCH（已退出）忽略。
        unsafe {
            libc::kill(holder_pid as libc::pid_t, libc::SIGKILL);
        }
    });

    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, None, None);
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                None,
                None,
                false,
            );
        },
    )
    .await;

    let _ = killer.await;
    let _ = holder.0.try_wait();

    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let workspace = h.workdir.clone();
    let resident = h.resident_dir.path().to_path_buf();
    wait_until(
        || {
            provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workspace, tid, "ok")
        },
        "transient busy lock to be retried and the recovery turn to complete",
    )
    .await;

    assert!(
        provider.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "the recovered turn must receive the exact normal recovery prompt; calls={:?}",
        provider.calls()
    );
    assert!(
        provider.saw_user_text("interrupted task"),
        "the original interrupted user message must be preserved; calls={:?}",
        provider.calls()
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared after the recovered turn completes"
    );
    assert!(
        transcript_has(&workspace, tid, "ok"),
        "the recovered turn's assistant output must be persisted"
    );

    h.shutdown().await;
}

/// 客户端输入流关闭（桌面壳被杀 / 崩溃）触发的 `serve()` EOF 关停会走真实的
/// `teardown_threads` 路径中断在途 turn。账本必须在收尾前冻结，使
/// `persist_and_finish_turn` 的移除成为 no-op：该会话仍留在 `active-sessions.json`
/// 中，重启后照常被自动续跑。
#[tokio::test(flavor = "multi_thread")]
async fn eof_teardown_preserves_running_session_for_restart_resume() {
    const USER_TEXT: &str = "turn still running when the client pipe closes";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    // Server 1: 首次 provider 调用被 0 许可信号量挡住，让 turn 在客户端断开时
    // 仍处于运行中（账本条目是 Running）。
    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider1 = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h1 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider1)),
        crate::auto_resume_gate::constant(true),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h1).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let start = rpc(&mut h1, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h1,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let resident1 = h1.resident_dir.path().to_path_buf();
    wait_until(
        || {
            provider1.call_count() >= 1
                && ledger_entries(&resident1)
                    .iter()
                    .any(|e| e.thread_id == tid && e.status == LedgerSessionStatus::Running)
        },
        "the held first turn to record a Running ledger entry",
    )
    .await;

    // 关闭客户端写入端 = 真实 stdio EOF：主循环退出 → 冻结账本 → `teardown_threads`
    // 取消在途 turn 并等它发出 `TurnEvent::Finished`。
    let Harness {
        client_w,
        handle,
        resident_dir,
        ..
    } = h1;
    drop(client_w);
    let res = tokio::time::timeout(EVENT_WAIT, handle)
        .await
        .expect("server must shut down within the timeout")
        .expect("server task must not panic");
    assert!(res.is_ok(), "serve() must return Ok on client EOF: {res:?}");

    // TempDir 仍活着：直接在盘上读 `serve()` 返回后的账本。
    let resident1 = resident_dir.path().to_path_buf();
    let entries = ledger_entries(&resident1);
    assert!(
        entries.iter().any(|e| e.thread_id == tid),
        "teardown must preserve the running session's ledger entry for restart auto-resume: {entries:?}"
    );
    let ledger_bytes =
        std::fs::read(resident1.join(crate::active_session_ledger::LEDGER_FILE_NAME))
            .expect("server 1 must still have the active-session ledger on disk");
    drop(resident_dir);

    // Server 2: 同一个 workdir + 关停后留下的账本字节，重启自动续跑必须找回该会话。
    let provider2 = Arc::new(AutoResumeProvider::new());
    let mut h2 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider2)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, _workdir| {
            std::fs::write(
                resident_dir.join(crate::active_session_ledger::LEDGER_FILE_NAME),
                &ledger_bytes,
            )
            .unwrap();
        },
    )
    .await;
    let init = initialize_response(&mut h2).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let resident2 = h2.resident_dir.path().to_path_buf();
    let recovery_workdir = h2.workdir.clone();
    wait_until(
        || {
            provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT)
                && ledger_entries(&resident2).is_empty()
                && transcript_has(&recovery_workdir, &tid, "ok")
        },
        "boot auto-resume to recover the session preserved by the EOF teardown",
    )
    .await;

    assert!(
        provider2.saw_exact_user_text(NORMAL_RECOVERY_PROMPT),
        "the recovered turn must receive the exact normal recovery prompt; calls={:?}",
        provider2.calls()
    );
    assert!(
        ledger_entries(&resident2).is_empty(),
        "the ledger entry must be cleared after the recovered turn completes"
    );
    assert!(
        transcript_has(&recovery_workdir, &tid, "ok"),
        "the recovered turn's assistant output must be persisted"
    );

    h2.shutdown().await;
}

/// 关停 teardown 主动取消在途 turn 时，`persist_and_finish_turn` 绝不能推进
/// `.meta.json` 的 `last_completed_at`；否则重启后所有在跑会话都会满足
/// `last_completed_at > last_read_at`，在侧栏亮小蓝点并在灵动岛误报「跑完了」。
#[tokio::test(flavor = "multi_thread")]
async fn eof_teardown_does_not_advance_last_completed_at() {
    const USER_TEXT: &str = "turn cancelled by server teardown must not stamp completion";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider1 = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h1 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider1)),
        crate::auto_resume_gate::constant(true),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h1).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let start = rpc(&mut h1, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h1,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let resident1 = h1.resident_dir.path().to_path_buf();
    wait_until(
        || {
            provider1.call_count() >= 1
                && ledger_entries(&resident1)
                    .iter()
                    .any(|e| e.thread_id == tid && e.status == LedgerSessionStatus::Running)
        },
        "the held turn to enter Running state",
    )
    .await;

    let Harness {
        client_w,
        handle,
        resident_dir: _resident_dir,
        ..
    } = h1;
    drop(client_w);
    let res = tokio::time::timeout(EVENT_WAIT, handle)
        .await
        .expect("server must shut down within timeout")
        .expect("server task must not panic");
    assert!(res.is_ok(), "serve() must return Ok on EOF: {res:?}");

    // 直接读取磁盘 `.meta.json`：teardown 取消绝不能推进 `last_completed_at`。
    let store = crate::thread_store::ThreadStore::new(&workdir);
    let meta = store
        .read_meta(&tid)
        .expect("thread meta must be readable after teardown")
        .expect("thread meta must exist on disk after teardown");
    assert_eq!(
        meta.last_completed_at, 0,
        "teardown cancellation must not advance last_completed_at: {meta:?}"
    );
    assert!(
        !meta.is_unread(),
        "teardown-interrupted session must not be marked unread: {meta:?}"
    );
}

/// 反向保证：正常运行时用户主动发起的 `turn/interrupt` 仍须移除账本条目——冻结
/// 只发生在进程关停收尾，不能让「用户取消的 turn」变成重启续跑目标。
#[tokio::test(flavor = "multi_thread")]
async fn explicit_turn_interrupt_still_removes_ledger_entry() {
    const USER_TEXT: &str = "turn cancelled by an explicit turn/interrupt";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    // 首次 provider 调用被 0 许可信号量挡住，让 turn 停在运行中以便在取消前
    // 观察到账本条目。
    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h).await;
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );

    let start = rpc(&mut h, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(
        turn.get("error").is_none(),
        "turn/start must succeed: {turn}"
    );

    let resident = h.resident_dir.path().to_path_buf();
    wait_until(
        || {
            provider.call_count() >= 1
                && ledger_entries(&resident).iter().any(|e| e.thread_id == tid)
        },
        "the blocked turn to record its ledger entry",
    )
    .await;

    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"turn/interrupt","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    let completed = h.read_until_turn_completed().await;
    assert_eq!(
        completed["params"]["status"],
        json!("interrupted"),
        "turn/interrupt must end the turn as interrupted: {completed}"
    );

    // `turn/completed` 广播早于 `persist_and_finish_turn` 的账本移除，故轮询等它落定。
    wait_until(
        || !ledger_entries(&resident).iter().any(|e| e.thread_id == tid),
        "the interrupted turn to remove its ledger entry",
    )
    .await;
    assert!(
        !ledger_entries(&resident).iter().any(|e| e.thread_id == tid),
        "an explicit turn/interrupt must remove the ledger entry: {:?}",
        ledger_entries(&resident)
    );

    // 反向契约：正常运行时显式 `turn/interrupt` 仍须推进 `last_completed_at`
    // （`is_frozen` 只在进程关停收尾为真，不得影响用户主动取消）。
    let meta = crate::thread_store::ThreadStore::new(&workdir)
        .read_meta(&tid)
        .expect("thread meta must be readable after explicit interrupt")
        .expect("thread meta must exist after explicit interrupt");
    assert!(
        meta.last_completed_at > 0,
        "an explicit turn/interrupt must still advance last_completed_at: {meta:?}"
    );
    // `is_unread()` 派生自 `last_completed_at > last_read_at`，而本测试从未发过
    // `thread/markRead`（已读水位恒为 0），故用户主动取消后会话照常算「有新内容」。
    assert!(
        meta.is_unread(),
        "an explicit turn/interrupt must still leave the session unread: {meta:?}"
    );

    // 随后的 EOF 收尾也不得让已移除的条目复活（账本条目已不存在，与冻结无关）。
    let Harness {
        client_w,
        handle,
        resident_dir,
        ..
    } = h;
    drop(client_w);
    let res = tokio::time::timeout(EVENT_WAIT, handle)
        .await
        .expect("server must shut down within the timeout")
        .expect("server task must not panic");
    assert!(res.is_ok(), "serve() must return Ok on client EOF: {res:?}");
    assert!(
        !ledger_entries(resident_dir.path())
            .iter()
            .any(|e| e.thread_id == tid),
        "the removed entry must not come back after serve() teardown: {:?}",
        ledger_entries(resident_dir.path())
    );
}

/// 写帧失败（本地输出通道断开：桌面壳被杀 / 崩溃）路径上的账本保留。
///
/// `turn_driver` 的两处 `write_notification(...).is_err()` 分支只说明**本地
/// 通道**没了，不是用户主动取消，因此不得再 `ledger.remove(thread_id)`：条目要
/// 留在 `active-sessions.json` 上供重启自动续跑。两处共用
/// `abandon_turn_on_write_failure`；该分支目前无法经 hub 触发
/// （`write_notification` 只在序列化失败时返回 `Err`，本地出口泵死掉只是注销
/// 客户端），故直接对共用收尾函数做判别性测试。
#[tokio::test]
async fn write_frame_failure_preserves_ledger_entry() {
    const THREAD_ID: &str = "thread-write-fail";
    const TURN_ID: &str = "turn-write-fail";

    let resident = tempfile::TempDir::new().unwrap();
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());

    // 写帧失败前盘上的状态：该 thread 有一条 Running 条目。
    let ledger = ActiveSessionLedger::new(resident.path());
    let now_secs = crate::thread_store::now_millis() / 1000;
    ledger.record_running(ActiveSessionEntry {
        thread_id: THREAD_ID.into(),
        cwd: store_dir.path().to_string_lossy().into_owned(),
        turn_id: TURN_ID.into(),
        root_turn_id: TURN_ID.into(),
        recovery_attempts: 0,
        status: LedgerSessionStatus::Running,
        started_at: now_secs,
        updated_at: now_secs,
        driver_project: None,
        driver_ref: None,
        extra_session_env: Vec::new(),
        persistent_mode: false,
    });

    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    crate::server::driver::turn_driver::abandon_turn_on_write_failure(
        &store,
        THREAD_ID,
        TURN_ID,
        &turn_tx,
        Some(&ledger),
    )
    .await;

    // 既有语义不变：仍先上报 Finished（避免 active_turn_id 永久卡住）。
    let ev = turn_rx
        .try_recv()
        .expect("the write-failure teardown must report TurnEvent::Finished");
    assert!(
        matches!(ev, TurnEvent::Finished { ref turn_id, .. } if turn_id == TURN_ID),
        "expected a TurnEvent::Finished for {TURN_ID}"
    );

    // 写帧失败不是用户取消：盘上的账本条目必须原样保留。
    let entries = ActiveSessionLedger::new(resident.path()).load_from_disk();
    assert!(
        entries.iter().any(|e| e.thread_id == THREAD_ID),
        "a write-frame failure must preserve the ledger entry for restart auto-resume: {entries:?}"
    );
}

/// Busy `thread.lock` held beyond the boot backoff budget (e.g. `kanban-host`
/// draining the previous owner of the session) must not block `serve()` startup
/// and must never drop the ledger entry: boot defers the entry, `initialize`
/// and ordinary RPCs still answer while the lock is held, and once the lock is
/// released the main-loop deferred retry tick resumes the kanban session.
#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn busy_thread_lock_beyond_boot_backoff_retries_in_main_loop_and_resumes() {
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();
    let tid = "thread-boot-busy-deferred";
    let provider = Arc::new(AutoResumeProvider::new());

    // Hold a REAL cross-process lock on the thread before the server boots (the
    // in-process lock table is process-idempotent, so only another process makes
    // `flock` conflict), and keep it held past the 1.5s boot backoff budget.
    let lock_path = crate::thread_store::thread_lock_path(&workdir.join(".yi-agent/threads"), tid);
    let mut holder = spawn_thread_lock_holder(&lock_path);

    let mut h = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider)),
        crate::auto_resume_gate::constant(true),
        false,
        move |resident_dir, workdir| {
            seed_thread_meta(workdir, tid, Some("demo-project"), Some("kanban/card-busy"));
            seed_interrupted_partial(workdir, tid);
            let ledger = ActiveSessionLedger::new(resident_dir);
            seed_ledger_entry(
                &ledger,
                tid,
                workdir,
                0,
                LedgerSessionStatus::Running,
                now_secs(),
                Some("demo-project"),
                Some("kanban/card-busy"),
                false,
            );
        },
    )
    .await;

    // Boot only waits out its bounded backoff and then returns: `initialize`
    // must answer while the lock is STILL held (the lock holder is still alive).
    let init = tokio::time::timeout(EVENT_WAIT, initialize_response(&mut h))
        .await
        .expect("initialize must respond without waiting for the busy lock");
    assert!(
        init.get("result").is_some(),
        "initialize must succeed: {init}"
    );
    assert!(
        holder.0.try_wait().unwrap().is_none(),
        "the lock holder must still be alive (lock held) when initialize returns"
    );

    // Main loop stays responsive while the entry is deferred: an ordinary RPC
    // must answer before the lock is released.
    let ws = h.workdir.to_string_lossy().into_owned();
    tokio::time::timeout(Duration::from_secs(5), add_workspace(&mut h, 2, &ws))
        .await
        .expect("main loop must not block on the deferred auto-resume entry");

    // Busy must never delete the ledger entry: it is deferred for the main loop.
    let resident = h.resident_dir.path().to_path_buf();
    let entries = ledger_entries(&resident);
    assert!(
        entries.iter().any(|e| e.thread_id == tid),
        "a busy thread must defer its ledger entry, not delete it: {entries:?}"
    );
    assert_eq!(
        provider.call_count(),
        0,
        "no recovery may start while the lock is still held: calls={:?}",
        provider.calls()
    );

    // Release the lock: the deferred retry tick in the main loop must resume the
    // kanban session and deliver the kanban recovery prompt.
    holder.0.kill().unwrap();
    let _ = holder.0.wait();

    let workspace = h.workdir.clone();
    wait_until(
        || {
            provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT)
                && ledger_entries(&resident).is_empty()
                && transcript_has(&workspace, tid, "ok")
        },
        "the deferred main-loop retry to resume the kanban session after the lock is released",
    )
    .await;

    assert!(
        provider.saw_exact_user_text(KANBAN_RECOVERY_PROMPT),
        "the deferred retry must deliver the kanban recovery prompt; calls={:?}",
        provider.calls()
    );
    assert!(
        transcript_has(&workspace, tid, "ok"),
        "the deferred recovery turn's assistant output must be persisted"
    );
    assert!(
        ledger_entries(&resident).is_empty(),
        "the ledger entry must be cleared once the deferred recovery turn completes"
    );

    h.shutdown().await;
}

/// A `thread.lock` held by another writer for the whole deferred retry budget
/// must end with the entry removed from `deferred` (gave up retrying) while the
/// ledger entry stays on disk: the other process is still the owner of that
/// session, so this process must never delete its ledger entry.
#[tokio::test]
#[cfg(unix)]
async fn persistently_busy_thread_lock_does_not_delete_ledger_entry() {
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;
    use tokio::sync::{Mutex, mpsc};

    const TID: &str = "thread-busy-forever";

    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();
    let resident = tempfile::TempDir::new().unwrap();
    let index_dir = tempfile::TempDir::new().unwrap();
    let provider = Arc::new(AutoResumeProvider::new());

    let now = now_secs();
    let entry = ActiveSessionEntry {
        thread_id: TID.to_string(),
        cwd: workdir.to_string_lossy().into_owned(),
        turn_id: format!("turn-{TID}-orig"),
        root_turn_id: format!("turn-{TID}-orig"),
        recovery_attempts: 0,
        status: LedgerSessionStatus::Running,
        started_at: now,
        updated_at: now,
        driver_project: Some("demo-project".to_string()),
        driver_ref: Some("kanban/card-busy".to_string()),
        extra_session_env: Vec::new(),
        persistent_mode: false,
    };
    let active_ledger = Arc::new(ActiveSessionLedger::new(resident.path()));
    active_ledger.record_running(entry.clone());

    // Hold a REAL cross-process lock for the whole test.
    let lock_path = crate::thread_store::thread_lock_path(&workdir.join(".yi-agent/threads"), TID);
    let _holder = spawn_thread_lock_holder(&lock_path);

    let mut threads: HashMap<String, crate::session::ThreadSession> = HashMap::new();
    let mut pending_activation: HashMap<
        String,
        Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    > = HashMap::new();
    let mut process_watches: HashMap<String, crate::server::ProcessWatch> = HashMap::new();
    let mut children_watches: HashMap<String, crate::server::ChildrenWatch> = HashMap::new();
    let mut uploads = crate::image_upload::UploadRegistry::new();
    let runtimes: crate::server::ProjectRuntimes = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let thread_roots: crate::server::ThreadRoots = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let models_path = std::path::PathBuf::new();
    let cfg = auto_resume_cfg(&workdir);
    let hub = Arc::new(crate::broadcast::Broadcaster::new());
    let (turn_tx, _turn_rx) = mpsc::channel::<crate::server::TurnEvent>(8);
    let pending: crate::server::PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    let perm_seq = Arc::new(AtomicU64::new(0));
    let theme = crate::theme_tool::ThemeHandle::new(workdir.clone());
    let workspaces = Arc::new(crate::workspace_index::WorkspaceIndex::new(
        index_dir.path().join("workspaces.json"),
    ));
    let build_agent = provider_factory(Arc::clone(&provider));
    let lead_inbox = crate::lead::LeadInbox::new();
    let lead_action_inbox = crate::lead::LeadActionInbox::new();
    let lead_gate = crate::feature_gates::constant(false);
    let peer_inbox = crate::peer_messaging::PeerInbox::new();
    let peer_gate = crate::feature_gates::constant(false);
    let persistent_gate = crate::feature_gates::constant(false);
    let auto_resume_gate = crate::auto_resume_gate::constant(true);
    let mut ctx = crate::server::auto_resume::BootAutoResumeCtx {
        threads: &mut threads,
        pending_activation: &mut pending_activation,
        process_watches: &mut process_watches,
        children_watches: &mut children_watches,
        uploads: &mut uploads,
        runtimes: &runtimes,
        thread_roots: &thread_roots,
        models_path: &models_path,
        live_settings: None,
        cfg: &cfg,
        hub: &hub,
        turn_tx: &turn_tx,
        pending: &pending,
        permission_timeout: Duration::from_secs(30),
        approval_policy: crate::server::ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout,
        perm_seq: &perm_seq,
        theme: &theme,
        workspaces: &workspaces,
        live_side_parents: None,
        live_sessions: None,
        // 本用例只验证续跑重试与退避：不接桌面端中继。
        peer_relay: None,
        build_agent: &build_agent,
        lead_inbox: &lead_inbox,
        lead_action_inbox: &lead_action_inbox,
        lead_gate: &lead_gate,
        peer_inbox: &peer_inbox,
        peer_gate: &peer_gate,
        persistent_gate: &persistent_gate,
        active_ledger: &active_ledger,
        auto_resume_gate: &auto_resume_gate,
    };

    let mut deferred = vec![crate::server::auto_resume::DeferredAutoResume { entry, attempts: 0 }];
    let max_attempts = crate::server::auto_resume::DEFERRED_RESUME_MAX_ATTEMPTS;
    let mut last_report = None;
    for attempt in 1..=max_attempts {
        let report =
            crate::server::auto_resume::retry_deferred_auto_resume(&mut ctx, &mut deferred).await;
        if attempt < max_attempts {
            assert_eq!(
                deferred.len(),
                1,
                "the entry must stay deferred before the retry budget is exhausted"
            );
            assert_eq!(deferred[0].attempts, attempt);
            assert_eq!(report.resumed, 0);
            assert_eq!(report.failed, 0);
        }
        last_report = Some(report);
    }
    assert!(
        deferred.is_empty(),
        "the retry budget is exhausted: deferred must be emptied, got {deferred:?}"
    );
    let report = last_report.expect("at least one retry attempt ran");
    assert_eq!(report.resumed, 0);
    assert_eq!(report.skipped, 0);
    assert_eq!(
        report.failed, 1,
        "giving up on a busy lock counts as failed while preserving the ledger"
    );

    let entries = ActiveSessionLedger::new(resident.path()).load_from_disk();
    assert!(
        entries.iter().any(|e| e.thread_id == TID),
        "a persistently busy thread must NOT delete its ledger entry: {entries:?}"
    );
}
