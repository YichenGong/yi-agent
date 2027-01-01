//! 冷装配共享内核：把一条已落盘的 thread 恢复成「可登记进 `threads` 的 agent」。
//!
//! 此前 `server/driver_resume.rs`（驱动侧冷恢复）与
//! `rpc/thread/lifecycle/resume.rs`（`thread/resume`）各写一遍同一段装配逻辑：
//! Session 消息/用量恢复、`SessionAssembleContext`、`build_agent`、沙箱基线解析与
//! 落盘、`attach_delegation_async`、`attach_persistent_mode`。两处一旦漂移，同一个
//! 落盘会话经不同入口恢复会得到不同的工具集/沙箱/上下文，且没人能发现。
//!
//! 本模块把这六步收敛为 [`assemble_cold_agent`]。两条调用路径的真实差异（env、
//! 是否要求 env 注入、store 来源、cwd 兜底、错误映射）由 [`ColdActivationInput`]
//! 参数化；完全一致的部分只在下面写一次。

use std::path::{Path, PathBuf};

use super::{
    BuiltAgent, ProjectRuntimes, SessionAssembleContext, ThreadRoots, attach_delegation_async,
    attach_persistent_mode,
};

/// 冷装配的输入：一条已从落盘存储严格读出的会话 + 宿主侧装配句柄。
///
/// 字段与设计 §3.5 一一对应，类型取 `server.rs` 中实际存在的别名
/// （`ProjectRuntimes` / `ThreadRoots` / `RuntimeConfig` / `ThemeHandle` 等）。
pub(crate) struct ColdActivationInput<'a, F: ?Sized> {
    pub(crate) thread_id: &'a str,
    /// 本会话的权威 cwd（调用方决定：驱动侧取 `meta.cwd`，RPC 侧带 `cfg.workdir` 兜底）。
    pub(crate) cwd: &'a str,
    /// 已严格读出的 meta（身份、model_ref、sandbox_baseline 等的唯一来源）。
    pub(crate) meta: &'a crate::thread_store::ThreadMeta,
    /// 已读出的历史消息。kernel 负责搬进 Session，调用方在传入前可先用它判空
    /// （`has_history` 也由 kernel 从本字段自己判）。
    pub(crate) messages: Vec<yi_agent_core::Message>,
    /// 上次轮次的用量；恢复后供 auto-compact 首轮立即生效。
    pub(crate) usage: Option<&'a crate::thread_store::TurnUsage>,
    /// 本会话的关联根（主根之外），已过滤为本机仍存在的目录。
    pub(crate) extra_roots: Vec<PathBuf>,
    /// 本次装配要注入 shell 的 env（驱动侧带看板句柄；RPC 侧恒空）。
    pub(crate) env: Vec<(String, String)>,
    /// 是否要求 env 必须真正注入：为 `true` 且 `env` 非空时，委派装配一旦降级
    /// （`tooling_error` 有值）就硬失败，而不是接受「无 env 的 agent」。
    pub(crate) require_env_injection: bool,
    /// 本会话实际落盘的 store（其 `root()` 用于持久化解析出的沙箱基线）。
    pub(crate) store: &'a crate::thread_store::ThreadStore,
    /// 会话工厂（`serve` 的 `build_agent` 参数）。
    pub(crate) build_agent: &'a F,
    pub(crate) runtimes: &'a ProjectRuntimes,
    pub(crate) thread_roots: &'a ThreadRoots,
    pub(crate) models_path: &'a Path,
    pub(crate) cfg: &'a yi_agent_runtime::config::RuntimeConfig,
    pub(crate) theme: &'a crate::theme_tool::ThemeHandle,
    pub(crate) lead_inbox: &'a crate::lead::LeadInbox,
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) workspaces: &'a std::sync::Arc<crate::workspace_index::WorkspaceIndex>,
    pub(crate) live_settings:
        Option<&'a yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    pub(crate) peer_inbox: &'a crate::peer_messaging::PeerInbox,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) live_sessions: Option<&'a std::sync::Arc<crate::live_sessions::LiveSessions>>,
    /// 桌面端中继：转交 `attach_delegation_async`，使冷恢复的会话互聊工具能发
    /// 反向请求（spec §4.2）。
    pub(crate) peer_relay: Option<&'a std::sync::Arc<crate::peer_messaging::PeerRelayClient>>,
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
}

/// 冷装配的产物：可直接交给登记与 driver 生成。
pub(crate) struct ColdActivationOutput {
    /// 已挂上 persistent_mode controller + SleepTool 的 agent。
    pub(crate) built: BuiltAgent,
    /// 实际建出的 agent 的生效 model 串（RPC 侧据此上报，而不是照抄 meta）。
    pub(crate) model: String,
    /// persistent_mode controller（同一句柄也被 driver 持有）。
    pub(crate) persistent_mode: yi_agent_core::PersistentModeController,
    /// 待激活的委派 root；`None` 表示装配已降级为「无委派」。
    pub(crate) runtime: Option<std::sync::Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    /// 降级装配的真实原因（`runtime: None` 时才有值）。
    pub(crate) delegation_error: Option<String>,
    /// 本次装配解析出的沙箱基线（driver 的 reattacher 随后要用同一份重试）。
    pub(crate) sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
}

/// 冷装配的失败分类：调用方按自己的协议映射（驱动侧 → `RestoreFailed`，RPC → internal）。
#[derive(Debug)]
pub(crate) enum ColdActivationError {
    /// 会话工厂建 agent 失败。
    BuildAgent(anyhow::Error),
    /// `attach_delegation_async` 本身返回错误（root 未能 attach 等）。
    AttachDelegation(String),
    /// 调用方要求注入 env，但委派装配降级，调用方必须硬拒绝。
    EnvInjectionUnavailable(String),
}

impl ColdActivationError {
    /// `driver_resume` 的错误文本格式（调用方拼进 `DriverActionFailure`）。
    pub(crate) fn message(&self, thread_id: &str) -> String {
        match self {
            Self::BuildAgent(error) => {
                format!("could not rebuild the agent for thread {thread_id}: {error}")
            }
            Self::AttachDelegation(error) => error.clone(),
            Self::EnvInjectionUnavailable(reason) => format!(
                "thread {thread_id} cannot receive its session environment: {reason}; \
                 refusing to merge in a shell without it"
            ),
        }
    }
}

/// 仅负责把落盘的消息与用量装进一个 `Session`。
///
/// 拆成独立的纯函数是刻意的：这是两条冷恢复路径里唯一与 `build_agent` 无关、
/// 可以脱离宿主夹具直接断言的一段（见本文件底部测试）。
pub(crate) fn restore_session(
    messages: Vec<yi_agent_core::Message>,
    usage: Option<&crate::thread_store::TurnUsage>,
) -> yi_agent_core::Session {
    let mut session = yi_agent_core::Session::new();
    // 恢复上次用量，使 auto-compact 在恢复后的首轮即生效。
    if let Some(usage) = usage {
        session.set_last_input_tokens(Some(
            usage.prompt_total_tokens.unwrap_or(usage.input_tokens),
        ));
        session.set_last_output_tokens(Some(usage.output_tokens));
    }
    session.replace_messages(messages);
    session
}

/// 统一的冷装配内核：恢复 Session → 建 agent → 解析沙箱基线 → attach 委派 →
/// attach persistent_mode。
///
/// 调用方保留各自的协议差异（RPC 侧的 historyFirst 早回放、missing_model_error、
/// 写锁时机与错误映射），只把完全一致的装配序列交给这里。
pub(crate) async fn assemble_cold_agent<F>(
    input: ColdActivationInput<'_, F>,
) -> Result<ColdActivationOutput, ColdActivationError>
where
    F: ?Sized
        + Fn(
            Option<yi_agent_core::Session>,
            &Path,
            crate::thread_store::ThreadMode,
            &SessionAssembleContext,
        ) -> anyhow::Result<BuiltAgent>,
{
    let ColdActivationInput {
        thread_id,
        cwd,
        meta,
        messages,
        usage,
        extra_roots,
        env,
        require_env_injection,
        store,
        build_agent,
        runtimes,
        thread_roots,
        models_path,
        cfg,
        theme,
        lead_inbox,
        lead_action_inbox,
        lead_gate,
        workspaces,
        live_settings,
        peer_inbox,
        peer_gate,
        live_sessions,
        peer_relay,
        persistent_gate,
    } = input;

    // Captured before the messages move into the session: this decides whether a
    // missing baseline is "never ran" (safe to adopt today's default) or "ran under
    // unrecorded values" (must fall back to read-only).
    let has_history = !messages.is_empty();
    let session = restore_session(messages, usage);

    let is_lead_meta = crate::thread_store::is_lead_meta(meta);
    // 与 `attach_delegation_async` 的 defer 判据一致：只有工厂会延迟（持有运行期
    // 设置绑定）且没有必须保住的注入 env 时才延迟；带 env 的冷装配失败必须硬
    // 拒绝，不值得先延迟再回退。
    let defer_tool_setup = live_settings.is_some() && env.is_empty();
    let ctx = SessionAssembleContext::default()
        .with_model_ref(meta.model_ref.clone())
        .with_extra_roots(extra_roots.clone())
        .with_reasoning_effort(meta.reasoning_effort.clone())
        .with_preserve_thinking(Some(meta.preserve_thinking))
        .with_is_lead(crate::feature_gates::is_enabled(Some(lead_gate)) && is_lead_meta)
        .with_defer_tool_setup(defer_tool_setup);
    let built = build_agent(Some(session), Path::new(cwd), meta.permission_mode, &ctx)
        .map_err(ColdActivationError::BuildAgent)?;
    let model = built.agent.config().model.clone();

    let runtime_dir = yi_agent_subagent::attach::project_runtime_directory(Path::new(cwd));
    // Resolve the sandbox from this conversation's own record, never from
    // `cfg.sandbox` (today's default for new conversations).
    let resolved_baseline = crate::session_sandbox::resolve_activation_baseline_for_role(
        meta.sandbox_baseline,
        None,
        None,
        crate::session_sandbox::SandboxBaseline::from_parts(cfg.sandbox, cfg.sandbox_promotable),
        has_history,
        is_lead_meta,
    );
    if let Some(warning) = resolved_baseline.warning {
        tracing::warn!(
            thread_id,
            ?warning,
            "sandbox baseline resolved without full evidence"
        );
    }
    // Record the decision, but never fail the restore because recording it failed.
    if resolved_baseline.should_persist()
        && let Err(error) = store.set_sandbox_baseline(thread_id, resolved_baseline.baseline)
    {
        tracing::warn!(thread_id, %error, "could not persist the resolved sandbox baseline");
    }
    let sandbox_baseline = Some(resolved_baseline.baseline);
    // Captured before `env` moves into the attach: the env guard below is about
    // whether the caller supplied an environment at all.
    let env_was_injected = !env.is_empty();
    let activation = attach_delegation_async(
        runtimes,
        thread_roots,
        &runtime_dir,
        models_path,
        cfg,
        cwd,
        thread_id,
        theme,
        extra_roots,
        lead_inbox,
        lead_action_inbox,
        Some(lead_gate),
        env,
        workspaces,
        live_settings,
        sandbox_baseline,
        peer_inbox,
        peer_gate,
        live_sessions,
        peer_relay,
        defer_tool_setup,
        built,
    )
    .await
    .map_err(ColdActivationError::AttachDelegation)?;

    // spec §5.1: 冷装配必须在**实际构造 bash 工具**时应用 env；装配失败就不得
    // 降级成「遗漏 env 的 BuiltAgent」再宣称成功。调用方带了 env（并要求注入）时，
    // 降级等于让合并命令落在一个拿不到卡片句柄的 shell 里，必须报错。
    if require_env_injection
        && env_was_injected
        && let Some(reason) = &activation.tooling_error
    {
        return Err(ColdActivationError::EnvInjectionUnavailable(reason.clone()));
    }

    // Whatever survives the env guard above is a degradation this host can accept.
    let delegation_error = activation.tooling_error;
    // 根会话专属：挂 persistent_mode controller + SleepTool；subagent 与 side 不挂。
    let (built, persistent_mode) = attach_persistent_mode(activation.built, persistent_gate);
    Ok(ColdActivationOutput {
        built,
        model,
        persistent_mode,
        runtime: activation.runtime,
        delegation_error,
        sandbox_baseline,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_usage(
        input_tokens: u32,
        output_tokens: u32,
        prompt_total: Option<u32>,
    ) -> crate::thread_store::TurnUsage {
        crate::thread_store::TurnUsage {
            model: crate::test_support::TEST_MODEL.to_string(),
            input_tokens,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: prompt_total,
        }
    }

    #[test]
    fn restore_session_carries_messages_and_usage() {
        let messages = vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::message::ContentBlock::Text(
                "second".into(),
            )]),
        ];
        // `prompt_total_tokens` wins over `input_tokens` (full prompt semantics).
        let usage = test_usage(10, 5, Some(42));
        let session = restore_session(messages.clone(), Some(&usage));
        assert_eq!(session.messages(), messages.as_slice());
        assert_eq!(session.last_input_tokens(), Some(42));
        assert_eq!(session.last_output_tokens(), Some(5));

        // Legacy usage without prompt total falls back to input_tokens.
        let legacy = test_usage(10, 5, None);
        let session = restore_session(Vec::new(), Some(&legacy));
        assert!(session.messages().is_empty());
        assert_eq!(session.last_input_tokens(), Some(10));
        assert_eq!(session.last_output_tokens(), Some(5));

        // No usage at all leaves both counters unset.
        let session = restore_session(Vec::new(), None);
        assert_eq!(session.last_input_tokens(), None);
        assert_eq!(session.last_output_tokens(), None);
    }

    fn meta_for(workdir: &Path, thread_id: &str) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: thread_id.to_string(),
            cwd: workdir.to_string_lossy().to_string(),
            model: crate::test_support::TEST_MODEL.to_string(),
            created_at: 1,
            updated_at: 2,
            title: Some("cold activation test".into()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    type TestAgentFactory = fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>;

    struct KernelFixture {
        _workdir: tempfile::TempDir,
        _theme_dir: tempfile::TempDir,
        store: crate::thread_store::ThreadStore,
        meta: crate::thread_store::ThreadMeta,
        cfg: yi_agent_runtime::config::RuntimeConfig,
        runtimes: ProjectRuntimes,
        thread_roots: ThreadRoots,
        models_path: PathBuf,
        theme: crate::theme_tool::ThemeHandle,
        workspaces: Arc<crate::workspace_index::WorkspaceIndex>,
        lead_inbox: crate::lead::LeadInbox,
        lead_action_inbox: crate::lead::LeadActionInbox,
        peer_inbox: crate::peer_messaging::PeerInbox,
        peer_gate: crate::feature_gates::FeatureGate,
        lead_gate: crate::feature_gates::FeatureGate,
        persistent_gate: crate::feature_gates::FeatureGate,
        thread_id: String,
        build_agent: TestAgentFactory,
    }

    impl KernelFixture {
        fn new() -> Self {
            let workdir_dir = tempfile::TempDir::new().unwrap();
            let workdir = workdir_dir.path().to_path_buf();
            let theme_dir = tempfile::TempDir::new().unwrap();
            let thread_id = "thread-cold-kernel".to_string();
            let store = crate::thread_store::ThreadStore::new(&workdir);
            let meta = meta_for(&workdir, &thread_id);
            store.create(&meta).unwrap();
            let mut cfg = crate::test_support::test_config();
            cfg.workdir = workdir.clone();
            // Force the delegation attach to degrade deterministically: a cached
            // non-retryable project-runtime failure is exactly how the server
            // itself represents "this project's runtime cannot come up".
            let runtimes: ProjectRuntimes =
                Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
            runtimes.lock().unwrap().insert(
                crate::server::project_key(&workdir),
                Err(yi_agent_subagent::attach::AttachFailure::new(
                    "fixture",
                    "the test forces the degraded assembly",
                )),
            );
            Self {
                _workdir: workdir_dir,
                _theme_dir: theme_dir,
                store,
                meta,
                cfg,
                runtimes,
                thread_roots: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                models_path: crate::test_support::isolated_models_path(&workdir),
                theme: crate::theme_tool::ThemeHandle::new(workdir.clone()),
                workspaces: crate::test_support::empty_workspace_index(),
                lead_inbox: crate::lead::LeadInbox::new(),
                lead_action_inbox: crate::lead::LeadActionInbox::new(),
                peer_inbox: crate::peer_messaging::PeerInbox::new(),
                peer_gate: crate::feature_gates::constant(false),
                lead_gate: crate::feature_gates::constant(false),
                persistent_gate: crate::feature_gates::constant(false),
                thread_id,
                build_agent: crate::server::tests::build_test_agent,
            }
        }

        fn input<'a>(
            &'a self,
            messages: Vec<yi_agent_core::Message>,
            usage: Option<&'a crate::thread_store::TurnUsage>,
            env: Vec<(String, String)>,
            require_env_injection: bool,
        ) -> ColdActivationInput<'a, TestAgentFactory> {
            ColdActivationInput {
                thread_id: &self.thread_id,
                cwd: self.meta.cwd.as_str(),
                meta: &self.meta,
                messages,
                usage,
                extra_roots: Vec::new(),
                env,
                require_env_injection,
                store: &self.store,
                build_agent: &self.build_agent,
                runtimes: &self.runtimes,
                thread_roots: &self.thread_roots,
                models_path: &self.models_path,
                cfg: &self.cfg,
                theme: &self.theme,
                lead_inbox: &self.lead_inbox,
                lead_action_inbox: &self.lead_action_inbox,
                lead_gate: &self.lead_gate,
                workspaces: &self.workspaces,
                live_settings: None,
                peer_inbox: &self.peer_inbox,
                peer_gate: &self.peer_gate,
                live_sessions: None,
                peer_relay: None,
                persistent_gate: &self.persistent_gate,
            }
        }
    }

    /// `require_env_injection = true` + non-empty env + degraded delegation must
    /// surface `EnvInjectionUnavailable`, never a silently env-less agent.
    ///
    /// This is the same real degradation the server produces when the project
    /// runtime cannot attach: `attach_delegation_async` falls back to "no
    /// delegation" and sets `tooling_error`. The kernel must turn that into a hard
    /// error when the caller demanded its environment.
    #[tokio::test(flavor = "multi_thread")]
    async fn env_injection_unavailable_is_a_hard_error() {
        let fx = KernelFixture::new();
        let messages = vec![yi_agent_core::Message::user("hi")];
        let env = vec![("SUPERPOWERS_KANBAN_CARD".to_string(), "card-1".to_string())];
        let error = assemble_cold_agent(fx.input(messages, None, env, true))
            .await
            .err()
            .expect("dropping an injected card handle must not be reported as success");
        match error {
            ColdActivationError::EnvInjectionUnavailable(reason) => {
                assert!(
                    reason.contains("fixture"),
                    "the degradation reason must travel verbatim, got: {reason}"
                );
                assert_eq!(
                    ColdActivationError::EnvInjectionUnavailable(reason.clone())
                        .message(&fx.thread_id),
                    format!(
                        "thread {} cannot receive its session environment: {reason}; \
                         refusing to merge in a shell without it",
                        fx.thread_id
                    )
                );
            }
            other => panic!("expected EnvInjectionUnavailable, got: {other:?}"),
        }
        assert!(
            !fx.thread_roots.lock().unwrap().contains_key(&fx.thread_id),
            "a refused assembly must not leave a per-thread root behind"
        );
    }

    /// Without an env requirement the same degraded attach is accepted: the kernel
    /// returns the agent with the restored history/usage and reports the
    /// degradation instead of failing.
    #[tokio::test(flavor = "multi_thread")]
    async fn degraded_attach_without_env_requirement_restores_history_into_built_agent() {
        let fx = KernelFixture::new();
        let messages = vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::message::ContentBlock::Text(
                "second".into(),
            )]),
        ];
        let usage = test_usage(10, 5, Some(42));
        let output =
            assemble_cold_agent(fx.input(messages.clone(), Some(&usage), Vec::new(), false))
                .await
                .expect("a degraded attach without an env requirement is still a usable session");
        assert!(output.runtime.is_none());
        assert!(
            output.delegation_error.is_some(),
            "the degraded attach must report its reason"
        );
        assert_eq!(output.model, crate::test_support::TEST_MODEL);
        assert!(output.sandbox_baseline.is_some());
        let session = output.built.agent.session_handle();
        let session = session.lock().unwrap();
        assert_eq!(session.messages(), messages.as_slice());
        assert_eq!(session.last_input_tokens(), Some(42));
        assert_eq!(session.last_output_tokens(), Some(5));
        drop(session);
        // persistent_mode is attached by the kernel: the built config carries the
        // controller handle.
        assert!(output.built.agent.config().persistent_mode.is_some());
        let _ = output.persistent_mode;
    }
}
