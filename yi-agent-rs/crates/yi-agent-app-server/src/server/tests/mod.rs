use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::rpc::{Domain, domain_for};
use crate::server::test_support::{is_terminal_state, serve_scoped_with_loopback};
use crate::test_support::{EVENT_WAIT, isolated_models_path};

fn init_git_repo(dir: &std::path::Path) {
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

use async_trait::async_trait;
use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;

struct MockProvider;

#[async_trait]
impl yi_agent_core::Provider for MockProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("hi".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct UsageProvider;

#[async_trait]
impl yi_agent_core::Provider for UsageProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("hi".into()),
            yi_agent_core::provider::ProviderEvent::Usage(yi_agent_core::provider::TokenUsage {
                input_tokens_exclude_cache: false,
                input_tokens: 1_234,
                output_tokens: 56,
                cache_creation_input_tokens: Some(7),
                cache_read_input_tokens: Some(890),
                reasoning_tokens: None,
            }),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct RecordingProvider {
    seen: Arc<std::sync::Mutex<Vec<usize>>>,
}

#[async_trait]
impl yi_agent_core::Provider for RecordingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        let n = req.messages.len();
        self.seen.lock().unwrap().push(n);
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta(format!("n={n}")),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// 每次对话请求到的图片块数，按调用顺序记录。
///
/// 用来断言「下一轮请求真的按新上限裁剪」——只看 agent 的配置字段是不够的，
/// 那个字段对了但请求体没跟着变，用户照样会被上游拒。
struct ImageCountingProvider {
    counts: Arc<std::sync::Mutex<Vec<usize>>>,
}

#[async_trait]
impl yi_agent_core::Provider for ImageCountingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        // 标题生成那次调用与图片无关，别让它污染计数。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        let images = req
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter(|block| matches!(block, yi_agent_core::ContentBlock::Image { .. }))
            .count();
        self.counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(images);
        Ok(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

struct CapturingProvider {
    prompts: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl yi_agent_core::Provider for CapturingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::message::{ContentBlock, Role};
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        if let Some(last_user) = req.messages.iter().rev().find(|m| m.role == Role::User) {
            let text = last_user
                .content
                .iter()
                .find_map(|b| match b {
                    ContentBlock::Text(t) => Some(t.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            self.prompts.lock().unwrap().push(text);
        }
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct CapturingMessagesProvider {
    messages: Arc<std::sync::Mutex<Vec<Vec<yi_agent_core::Message>>>>,
}

#[async_trait]
impl yi_agent_core::Provider for CapturingMessagesProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        self.messages.lock().unwrap().push(req.messages.clone());
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct SlowProvider;

#[async_trait]
impl yi_agent_core::Provider for SlowProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        let events = futures::stream::unfold(0u64, |i| async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Some((
                yi_agent_core::provider::ProviderEvent::TextDelta("x".into()),
                i + 1,
            ))
        });
        Ok(events.boxed())
    }
}

struct ErroringProvider;

#[async_trait]
impl yi_agent_core::Provider for ErroringProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        Err(yi_agent_core::provider::ProviderError::Network(
            "boom".into(),
        ))
    }
}

struct TitleProvider;

#[async_trait]
impl yi_agent_core::Provider for TitleProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        // 标题请求(恰好命中 TITLE_INSTRUCTIONS)返回固定标题;其余(主 agent
        // 对话)返回正文 "ok"。
        let text = if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            "修复登录报错"
        } else {
            "ok"
        };
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta(text.into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct RejectingTitleProvider {
    title_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl yi_agent_core::Provider for RejectingTitleProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            self.title_calls.fetch_add(1, Ordering::SeqCst);
            return Err(yi_agent_core::provider::ProviderError::Network(
                "title boom".into(),
            ));
        }
        let events = vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

struct DelayedProvider;

#[async_trait]
impl yi_agent_core::Provider for DelayedProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        let events = futures::stream::once(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            yi_agent_core::provider::ProviderEvent::TextDelta("hi".into())
        })
        .chain(futures::stream::once(async {
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            }
        }));
        Ok(events.boxed())
    }
}

struct CheckpointProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl yi_agent_core::Provider for CheckpointProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        // 标题请求不是对话轮：不参与下方按次数脚本化的计数，否则首轮会把
        // 「第 0 次」让给标题调用，脚本化序列整体错位。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        use yi_agent_core::provider::ProviderEvent as E;
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // 工具入参必须是合法 JSON（`{}`），否则 accumulate 会因解析失败报错。
            let head = futures::stream::iter(vec![
                E::TextDelta("a".into()),
                E::ToolUseStart {
                    id: "t1".into(),
                    name: "noop".into(),
                },
                E::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                E::ToolUseEnd { id: "t1".into() },
                E::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ]);
            Ok(head.boxed())
        } else {
            // 永不产出的尾部：保证 turn 不收尾（否则会被正常 persist）。
            Ok(futures::stream::pending::<E>().boxed())
        }
    }
}

pub(crate) fn test_hub<W>(
    writer: W,
) -> (
    Arc<crate::broadcast::Broadcaster>,
    crate::broadcast::ClientId,
)
where
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let hub = Arc::new(crate::broadcast::Broadcaster::new());
    let client = crate::broadcast::ClientId::local();
    // 与生产的 stdio 接线同款:可靠登记,背压不摘除(见 `serve_scoped`)。
    let outbound = hub.register_reliable(client.clone());
    tokio::spawn(pump_stdout(
        outbound,
        writer,
        Arc::clone(&hub),
        client.clone(),
    ));
    (hub, client)
}

pub(crate) fn build_test_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    // 让本 mock 如实汇报「它实际会跑的模型」:与 `crate::test_support::test_config()`
    // 的 `cfg.model` 同源(`TEST_MODEL`)。`thread/start`/`thread/resume` 现在以
    // `agent.config().model` 为上报来源(任务 7 评审 Finding 1),若这里沿用
    // `AgentConfig::default()` 的默认串,就会让夹具与生产语义(会话按 cfg 的模型
    // 起跑)脱节。
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

pub(crate) fn build_test_agent_with_provider(
    provider: Arc<dyn yi_agent_core::Provider>,
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

/// 供 `session_driver_tests` 使用:带真实用量的工厂。
pub(crate) fn build_usage_agent_for_tests(
    session: Option<yi_agent_core::Session>,
    cwd: &std::path::Path,
    mode: crate::thread_store::ThreadMode,
    ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    build_usage_agent(session, cwd, mode, ctx)
}

fn build_usage_agent(
    session: Option<yi_agent_core::Session>,
    cwd: &std::path::Path,
    mode: crate::thread_store::ThreadMode,
    ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    build_test_agent_with_provider(Arc::new(UsageProvider), session, cwd, mode, ctx)
}

pub(crate) fn build_slow_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(SlowProvider);
    let config = yi_agent_core::AgentConfig::default();
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

fn build_delayed_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(DelayedProvider);
    let config = yi_agent_core::AgentConfig::default();
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

fn build_checkpoint_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(CheckpointProvider {
        calls: AtomicUsize::new(0),
    });
    let config = yi_agent_core::AgentConfig::default();
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

fn test_theme() -> crate::theme_tool::ThemeHandle {
    crate::theme_tool::ThemeHandle::new(std::env::temp_dir())
}

pub(crate) fn test_config() -> RuntimeConfig {
    crate::test_support::test_config()
}

pub(crate) fn default_config() -> RuntimeConfig {
    crate::test_support::test_config()
}

/// 构造期（`serve()` 启动之前）可见的 Boot 门控句柄。
///
/// 启动自动续跑 E2E 要在 `serve()` 启动前把账本 / 会话夹具写进隔离的
/// `resident_dir` 与 workdir，并可能需要在这一刻拨动持久模式开关。
pub(crate) struct BootGateSwitches<'a> {
    #[allow(dead_code)]
    pub(crate) auto_resume_switch: &'a Arc<std::sync::atomic::AtomicBool>,
    pub(crate) persistent_switch: &'a Arc<std::sync::atomic::AtomicBool>,
}

/// 启动前的夹具回调：拿到隔离的 `resident_dir` 与最终生效的 `workdir`。
type BootSeed = Box<dyn FnOnce(&Path, &Path, &BootGateSwitches<'_>)>;

pub(crate) struct Harness {
    client_w: tokio::io::DuplexStream,
    client_r: BufReader<tokio::io::DuplexStream>,
    pending: std::collections::VecDeque<serde_json::Value>,
    handle: tokio::task::JoinHandle<anyhow::Result<()>>,
    _index_dir: tempfile::TempDir,
    pub(crate) _models_dir: tempfile::TempDir,
    pub(crate) resident_dir: tempfile::TempDir,
    pairing: Arc<PairingState>,
    pub(crate) hub: Arc<crate::broadcast::Broadcaster>,
    /// 调用方没指定 workdir 时由 Harness 生成的隔离目录。
    ///
    /// 必须持有所有权：`cfg` 只存 `PathBuf`，临时目录一旦在构造函数返回时
    /// 被删除，后续 `thread/start` 就写不进去。`None` 表示调用方自带 workdir。
    pub(crate) _fallback_workdir: Option<tempfile::TempDir>,
    pub(crate) lead_inbox: crate::lead::LeadInbox,
    /// 组长动作信箱。与宿主**共享**同一实例（`clone` 共用同一个 `mpsc` sender）：
    /// 测试经 `send_and_wait` 投递的动作必须被主循环收到，自造第二份会投进没人
    /// 听的通道。
    pub(crate) lead_action_inbox: crate::lead::LeadActionInbox,
    pub(crate) thread_roots: crate::server::ThreadRoots,
    /// 项目运行时登记表，与宿主共享同一实例（同一手法：`lead_inbox`）。
    ///
    /// 降级用例靠它注入一条缓存的非重试失败，等价于真实的「该项目起不来」。
    pub(crate) runtimes: ProjectRuntimes,
    /// 装配时真正生效的 `cfg.workdir`（可能已被 fallback 目录替换）。
    pub(crate) workdir: PathBuf,
    /// 本进程正在驱动的父会话表，与宿主共享同一实例。
    ///
    /// 同一手法（`live_side_parents`）：服务端发布，测试观察。自造一份
    /// 会让「`thread/start` 之后旁问能立刻读到活跃父」这条断言在空表上永远
    /// 失败得莫名其妙。
    #[allow(dead_code)]
    pub(crate) live_side_parents: Arc<crate::side_conversation::LiveSideParents>,
    /// 看板开关的可翻转句柄。只有 [`Harness::with_scope_and_kanban`] 会填它；
    /// 其余构造器给一个恒 `false` 的初值（它们不看板）。
    ///
    /// 留成字段而不是闭包里藏一个私有 `Arc`：用例要在**同一条连接**上先关后开，
    /// 验证「开关是每请求现读的」——那正是把它做成判定函数而不是快照的理由。
    pub(crate) kanban_switch: Arc<std::sync::atomic::AtomicBool>,
    /// 互聊开关的可翻转句柄：所有 harness 都把它接到 `peer_gate` 闭包上，默认
    /// `false`（= stable 行为）；用例直接 `store(true, ...)` 或在构造时用
    /// `with_peer_flag(true)` 打开。与 `lead_gate`/`kanban_gate` 同形：给闭包而
    /// 不是 `bool`，才能钉住「运行期拨动立即生效」。
    #[allow(dead_code)]
    pub(crate) peer_switch: Arc<std::sync::atomic::AtomicBool>,
    /// 持久模式总开关的可翻转句柄：接到 `persistent_gate` 闭包上，默认 `false`
    /// （stable 行为）。用例可直接 `store(true, ...)`，或经 `with_persistent_flag` 打开。
    #[allow(dead_code)]
    pub(crate) persistent_switch: Arc<std::sync::atomic::AtomicBool>,
    /// 重启自动续跑实验开关的可翻转句柄：默认 `false`。运行期拨动立即对
    /// `initialize` 能力位与账本写盘生效。启动期自动恢复需要构造时即为真，
    /// 走 `with_auto_resume_flag(true)`。
    #[allow(dead_code)]
    pub(crate) auto_resume_switch: Arc<std::sync::atomic::AtomicBool>,
    /// 宿主消费的互聊信箱，与主循环共享同一实例（clone 共用同一个 `mpsc`）。
    /// 测试经 `h.peer_inbox.send_and_wait(...)` 直接投递，走的是真实主循环
    /// `peer_rx` 分支 → `PeerActionCtx::handle_peer_message`。
    #[allow(dead_code)]
    pub(crate) peer_inbox: crate::peer_messaging::PeerInbox,
    /// 桌面端中继（与主循环共享同一实例）。`initialize` 握手里带 `peerRelay`
    /// 等字段时写进它；用例经它发起反向请求，再从同一条连接上回
    /// `peer-req-*` 响应，断言路由不走审批广播。
    #[allow(dead_code)]
    pub(crate) peer_relay: Arc<crate::peer_messaging::PeerRelayClient>,
    /// 宿主自己那份旁支桥接（工厂产物）。
    ///
    /// 与 `MergedHarness` 同一手法：工厂在 hub 就位后构造,产物记进这个槽,
    /// 用例可直接拿它持父屏障(`begin_parent_change`)或读配额,而不必靠
    /// 「另一条连接在 right 时刻插帧」——主循环是逐帧串行分发的,单连接内的
    /// 两个请求永远不会交错。
    pub(crate) side_bridge_slot:
        Arc<StdMutex<Option<Arc<crate::side_conversation::SideAppBridge>>>>,
}

/// 在 hub 建好之后才构造旁支桥接的工厂。
///
/// 为什么是工厂而不是现成的 `SideAppBridge`:桥接必须持有**主循环自己那个**
/// `Broadcaster`(定向通知靠 `hub.reply` 寻址),而 hub 在构造 harness 的过程中
/// 才出现。把「怎么造 resolver」推迟到那一刻,既能注入替身,又不至于让测试
/// 自造一个没人收得到的 hub。
pub(crate) type SideBridgeFactory = Arc<
    dyn Fn(
            &Arc<crate::broadcast::Broadcaster>,
            &Arc<crate::side_conversation::LiveSideParents>,
            &Path,
        ) -> Arc<crate::side_conversation::SideAppBridge>
        + Send
        + Sync,
>;

/// 替身桥接工厂:解析一律 `unknown_thread`。
pub(crate) fn stub_bridge_factory(gate: Option<Arc<tokio::sync::Barrier>>) -> SideBridgeFactory {
    Arc::new(move |hub, live, workdir| stub_side_bridge(hub, live, workdir, gate.clone()))
}

/// 活父桥接工厂:解析只认宿主自己发布的那份快照。
pub(crate) fn live_bridge_factory() -> SideBridgeFactory {
    Arc::new(live_parent_side_bridge)
}

/// 造桥接,同时把成品记进 `slot`(宿主与测试观察同一份)。
fn build_recorded_bridge(
    slot: &Arc<StdMutex<Option<Arc<crate::side_conversation::SideAppBridge>>>>,
    factory: &SideBridgeFactory,
    hub: &Arc<crate::broadcast::Broadcaster>,
    live: &Arc<crate::side_conversation::LiveSideParents>,
    workdir: &Path,
) -> Arc<crate::side_conversation::SideAppBridge> {
    let bridge = factory(hub, live, workdir);
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::clone(&bridge));
    bridge
}

impl Harness {
    pub(crate) fn new() -> Self {
        Self::with_factory(build_test_agent, PERMISSION_TIMEOUT)
    }

    /// 本次 harness 的全局目录索引文件路径（`workspaces.json`）。
    ///
    /// 服务端把它建在测试隔离目录里（见构造函数），故测试可直接读盘断言索引内容，
    /// 无须绕过 RPC 去窥探内存态。
    pub(crate) fn workspaces_path(&self) -> PathBuf {
        self._index_dir.path().join("workspaces.json")
    }

    pub(crate) async fn with_cfg(cfg: RuntimeConfig) -> Self {
        Self::with_config(cfg, build_test_agent, PERMISSION_TIMEOUT)
    }

    fn with_factory<F>(build: F, permission_timeout: Duration) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config(test_config(), build, permission_timeout)
    }

    fn with_config<F>(cfg: RuntimeConfig, build: F, permission_timeout: Duration) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope(cfg, build, permission_timeout, Scope::Admin)
    }

    pub(crate) async fn with_scope(scope: Scope) -> Self {
        Self::with_config_and_scope(test_config(), build_test_agent, PERMISSION_TIMEOUT, scope)
    }

    /// 带注入旁支桥接工厂的 harness。scope 可指定,用来验证 `side/*` 的门禁。
    pub(crate) async fn with_scope_and_side(
        scope: Scope,
        side_bridge: Option<SideBridgeFactory>,
    ) -> Self {
        Self::with_config_and_scope_and_watchman(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            scope,
            crate::feature_gates::constant(false),
            side_bridge,
            Arc::new(|| true),
        )
    }

    /// 看板写操作（`kanban/mergeRequest` / `kanban/mergeCancel`）的 RPC 级用例用。
    ///
    /// 不注入时（`None`）harness 用的是生产判定，看板转正后它恒为**开**。需要
    /// 注入的只有两类用例：验证「用户显式关掉」时绝不触碰 socket 的防御分支，
    /// 以及验证判定是每请求现读的。
    ///
    /// 开关是**可翻转的**：用例可以在同一条连接上先关后开，验证判定是每请求
    /// 现读的，而不是装配时的快照。
    #[allow(dead_code)]
    pub(crate) async fn with_scope_and_kanban(scope: Scope, enabled: bool) -> Self {
        let switch = Arc::new(std::sync::atomic::AtomicBool::new(enabled));
        let gate: crate::feature_gates::FeatureGate = {
            let switch = Arc::clone(&switch);
            Arc::new(move || switch.load(std::sync::atomic::Ordering::SeqCst))
        };
        let mut harness = Self::with_config_and_scope_and_watchman_and_kanban_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            scope,
            crate::feature_gates::constant(false),
            None,
            // 静态装配：只有 `with_live_settings` 注入共享实例。
            None,
            // 旁问与看板是两件事：旁问沿用既有默认（开）。
            Arc::new(|| true),
            Some(gate),
            None,
            None,
            None,
        );
        harness.kanban_switch = switch;
        harness
    }

    pub(crate) async fn with_lead_flag(enabled: bool) -> Self {
        Self::with_config_lead_and_scope(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(enabled),
        )
    }

    /// 互聊开关按值注入（scope 固定 `Admin`）。走可翻转的 `Arc<AtomicBool>` 而
    /// 不是写 `flags.json`：后者要求 build kind 为 `dev` 且共享进程级
    /// `YI_AGENT_HOME`，并行测试必然互相污染（同 `with_lead_flag` 的理由）。
    #[allow(dead_code)]
    pub(crate) async fn with_peer_flag(enabled: bool) -> Self {
        let harness = Self::with_scope(Scope::Admin).await;
        harness
            .peer_switch
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
        harness
    }

    /// 指定 `cfg`（例如隔离的 `workdir`）的互聊 harness。
    #[allow(dead_code)]
    pub(crate) async fn with_cfg_and_peer_flag(cfg: RuntimeConfig, enabled: bool) -> Self {
        let harness = Self::with_cfg(cfg).await;
        harness
            .peer_switch
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
        harness
    }

    /// 持久模式总开关按值注入（scope 固定 `Admin`）。可翻转 `Arc<AtomicBool>`
    /// 而非写 `flags.json`：理由同 `with_peer_flag`。
    #[allow(dead_code)]
    pub(crate) async fn with_persistent_flag(enabled: bool) -> Self {
        let harness = Self::with_scope(Scope::Admin).await;
        harness
            .persistent_switch
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
        harness
    }

    /// 重启自动续跑开关按值注入（scope 固定 `Admin`）。启动恢复在 serve 启动期
    /// 就跑，因此开关必须在构造时即为真；直接传 `constant(enabled)` 而不是
    /// 事后拨 `auto_resume_switch`。
    #[allow(dead_code)]
    pub(crate) async fn with_auto_resume_flag(enabled: bool) -> Self {
        Self::with_config_and_scope_and_watchman_and_kanban_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(false),
            None,
            None,
            Arc::new(|| true),
            None,
            None,
            Some(crate::auto_resume_gate::constant(enabled)),
            None,
        )
    }

    /// 重启自动续跑开关的自定义判定函数（scope 固定 `Admin`）。给闭包而不是
    /// `bool`：用例要能证明「运行期拨动对 `initialize` 能力位立即生效」。
    #[allow(dead_code)]
    pub(crate) async fn with_auto_resume_gate(
        gate: crate::auto_resume_gate::AutoResumeGate,
    ) -> Self {
        Self::with_config_and_scope_and_watchman_and_kanban_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(false),
            None,
            None,
            Arc::new(|| true),
            None,
            None,
            Some(gate),
            None,
        )
    }

    /// 启动自动续跑 E2E 测试用：允许在 `serve()` 启动前预置账本 / 会话夹具，
    /// 并在 Boot 期拨动持久模式开关（`persistent_on`）。
    ///
    /// 其余开关与既有构造器一致：scope 固定 `Admin`，旁问开，组长关，看板不注入，
    /// 无旁支桥接 / 动态设置 / 活父注入。
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) async fn with_boot_auto_resume<F, S>(
        cfg: RuntimeConfig,
        build: F,
        auto_resume_gate: crate::auto_resume_gate::AutoResumeGate,
        persistent_on: bool,
        seed: S,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
        S: FnOnce(&Path, &Path) + 'static,
    {
        let boot_seed: BootSeed = Box::new(
            move |resident_dir: &Path, workdir: &Path, switches: &BootGateSwitches<'_>| {
                if persistent_on {
                    switches
                        .persistent_switch
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                seed(resident_dir, workdir);
            },
        );
        Self::with_config_and_scope_and_watchman_and_kanban_in(
            cfg,
            build,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(false),
            None,
            None,
            Arc::new(|| true),
            None,
            None,
            Some(auto_resume_gate),
            Some(boot_seed),
        )
    }

    /// 旁问开关按值注入。scope 固定 `Admin`。
    ///
    /// 走注入而不是写 `flags.json`：后者要求 build kind 为 `dev` 且共享进程级
    /// `YI_AGENT_HOME`，并行测试必然互相污染（同 `with_lead_flag` 的理由）。
    ///
    /// 不传注册表（`None`）：`serve()` 会按实例家目录自建一份，与既有
    /// `with_scope` 同一形状。需要注入注册表的用例走下面那个构造器。
    #[allow(dead_code)]
    pub(crate) async fn with_side_flag(enabled: bool) -> Self {
        Self::with_config_and_scope_and_watchman_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(false),
            None,
            // 静态装配：只有 `with_live_settings` 注入共享实例。
            None,
            Arc::new(move || enabled),
            None,
        )
    }

    /// 三个维度都可指定：scope、注册表、旁问开关。
    ///
    /// `side/*` 的闸门测试要同时钉「权限档不构成回答」与「关掉时方法不存在」，
    /// 必须能同时控制前两者。
    pub(crate) async fn with_scope_side_flag(
        scope: Scope,
        side_bridge: Option<SideBridgeFactory>,
        side_enabled: bool,
    ) -> Self {
        Self::with_config_and_scope_and_watchman_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            scope,
            crate::feature_gates::constant(false),
            side_bridge,
            // 静态装配：只有 `with_live_settings` 注入共享实例。
            None,
            Arc::new(move || side_enabled),
            None,
        )
    }

    /// 垂直集成专用:注入共享活父表、旁支注册表与自定义 agent 工厂。
    ///
    /// 与 [`Harness::with_scope_side_flag_and_registry`] 的差别只有两点,都是
    /// 「真实链路」要求的:
    ///
    /// 1. `live_side_parents` 由调用方持有并注入宿主,于是旁支 resolver 查到的
    ///    就是**宿主自己**在每轮收尾后重发布的那份快照。自造第二份只能证明替身
    ///    会返回答案,证明不了「父未落盘的进度能被旁支看到」。
    /// 2. `build` 可换成记录 provider 的工厂,用来断言父与旁支各自收到的
    ///    `ProviderRequest`(工具集为空、历史逐字节不变)。
    #[allow(dead_code)]
    pub(crate) async fn with_live_side<F>(
        scope: Scope,
        live_side_parents: Arc<crate::side_conversation::LiveSideParents>,
        build: F,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope_and_watchman_in(
            test_config(),
            build,
            PERMISSION_TIMEOUT,
            scope,
            crate::feature_gates::constant(false),
            Some(live_bridge_factory()),
            // 静态装配：只有 `with_live_settings` 注入共享实例。
            None,
            Arc::new(|| true),
            Some(live_side_parents),
        )
    }

    /// 组长判定由调用方给一份**可翻转**的闭包，用来钉住「同一条连接上拨开关
    /// 立即生效」。
    pub(crate) async fn with_cfg_and_lead_gate(
        cfg: RuntimeConfig,
        lead_gate: crate::feature_gates::FeatureGate,
    ) -> Self {
        Self::with_config_lead_and_scope(
            cfg,
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            lead_gate,
        )
    }

    pub(crate) async fn with_config_and_lead<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        enabled: bool,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_lead_and_scope(
            cfg,
            build,
            permission_timeout,
            Scope::Admin,
            crate::feature_gates::constant(enabled),
        )
    }

    fn with_config_lead_and_scope<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        scope: Scope,
        // 组长判定函数而不是 `bool`：用例要证明「同一条连接上翻转立即可见」，
        // 就必须能自己持有可写的载体（`Arc<AtomicBool>`）并注入同一份闭包。
        lead_gate: crate::feature_gates::FeatureGate,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope_and_watchman(
            cfg,
            build,
            permission_timeout,
            scope,
            lead_gate,
            None,
            Arc::new(|| true),
        )
    }

    /// Harness whose server holds a live-settings binding.
    ///
    /// `settings/read` and `settings/write` then go through the shared instance
    /// (the production path) instead of the stateless file facade, which is what
    /// the `settings/changed` notification and the policy/origin fields are
    /// only observable through.
    pub(crate) async fn with_live_settings(
        binding: yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
    ) -> Self {
        Self::with_config_and_scope_and_watchman_in(
            test_config(),
            build_test_agent,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            // 这条构造器只关心运行期设置：组长关（stable 行为）。
            crate::feature_gates::constant(false),
            None,
            Some(binding),
            // 旁支默认开：这条构造器只关心运行期设置，不该顺带改变旁支行为。
            Arc::new(|| true),
            None,
        )
    }
    /// Harness whose server holds a live-settings binding **and** uses a custom
    /// agent factory.
    ///
    /// `with_live_settings` keeps the stock test agent; image tests need the
    /// capturing provider, so they must not go through it.
    pub(crate) async fn with_live_settings_and_build<F>(
        cfg: RuntimeConfig,
        build: F,
        binding: yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope_and_watchman_in(
            cfg,
            build,
            PERMISSION_TIMEOUT,
            Scope::Admin,
            crate::feature_gates::constant(false),
            None,
            Some(binding),
            Arc::new(|| true),
            None,
        )
    }

    fn with_config_and_scope<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        scope: Scope,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        // 默认注入:只记录调用,不碰真实 launchd / home。
        Self::with_config_and_scope_and_watchman(
            cfg,
            build,
            permission_timeout,
            scope,
            crate::feature_gates::constant(false),
            None,
            Arc::new(|| true),
        )
    }

    // 参数较多：cfg + 工厂 + 超时 + scope + 组长开关 + 旁支注册表。再拆一个
    // builder 只会让"哪些组合真的存在"更难读。（名字里的 `watchman` 是历史
    // 遗留：后台值守的注入闭包已移除，构造器名未改以免大范围搅动。）
    #[allow(clippy::too_many_arguments)]
    fn with_config_and_scope_and_watchman<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        scope: Scope,
        // 组长开关的判定函数。走这里注入而不是写 `flags.json`：后者要求
        // build_kind == "dev" 且共享进程级 `YI_AGENT_HOME`，并行测试必然互相
        // 污染；本 crate 的 lib 测试从不注入 build info，`build_kind()` 恒为
        // "release"，写文件也无效。给闭包而不是 `bool`，用例才能中途翻转。
        lead_gate: crate::feature_gates::FeatureGate,
        // 旁支桥接工厂:注入后 `side/*` 走替身 resolver,不读真实项目目录。
        // `None` 时 `serve()` 自建(生产路径)。
        side_bridge: Option<SideBridgeFactory>,
        side_gate: crate::feature_gates::FeatureGate,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope_and_watchman_and_kanban_in(
            cfg,
            build,
            permission_timeout,
            scope,
            lead_gate,
            side_bridge,
            // 默认静态装配；只有 `with_live_settings` 才注入共享实例。
            None,
            side_gate,
            // 默认生产判定：看板转正后恒为开，写操作臂开箱可达。
            None,
            // 默认自建活父表；只有垂直集成才注入宿主那一份。
            None,
            // 默认关；启动前要开的用例走 `with_auto_resume_flag`。
            None,
            None,
        )
    }
    /// 指定注入句柄的构造器（scope / 值守句柄 / 开关 / 活跃父表）。
    ///
    /// 刻意不拆成多个近乎相同的长参构造函数：可选参数全在调用点显式写 `None`，
    /// 合并维护比拆开更便宜。
    #[allow(clippy::too_many_arguments)]
    fn with_config_and_scope_and_watchman_in<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        scope: Scope,
        lead_gate: crate::feature_gates::FeatureGate,
        side_bridge: Option<SideBridgeFactory>,
        live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
        side_gate: crate::feature_gates::FeatureGate,
        // 活跃父来源表:注入优先。垂直集成必须让 side 的 resolver 查**宿主自己**
        // 发布的那一份;自造第二份,测到的只是替身。
        live_side_parents: Option<Arc<crate::side_conversation::LiveSideParents>>,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        Self::with_config_and_scope_and_watchman_and_kanban_in(
            cfg,
            build,
            permission_timeout,
            scope,
            lead_gate,
            side_bridge,
            live_settings,
            side_gate,
            // 默认生产判定：看板转正后恒为开，写操作臂开箱可达。
            None,
            live_side_parents,
            None,
            None,
        )
    }

    /// 见 [`Harness::with_config_and_scope_and_watchman_in`]。
    #[allow(clippy::too_many_arguments)]
    fn with_config_and_scope_and_watchman_and_kanban_in<F>(
        cfg: RuntimeConfig,
        build: F,
        permission_timeout: Duration,
        scope: Scope,
        lead_gate: crate::feature_gates::FeatureGate,
        side_bridge: Option<SideBridgeFactory>,
        live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
        side_gate: crate::feature_gates::FeatureGate,
        // 看板开关。`None` = 用生产判定（`from_process_environment`，恒为**开**）。
        // 这不是巧合而是刻意的：看板是默认功能，写操作臂默认就该可达。只有需要
        // 走「用户显式关掉」那条防御分支的用例才注入 `Arc::new(|| false)`。
        kanban_gate: Option<crate::feature_gates::FeatureGate>,
        // 活跃父来源表:注入优先。垂直集成必须让 side 的 resolver 查**宿主自己**
        // 发布的那一份;自造第二份,测到的只是替身。
        live_side_parents: Option<Arc<crate::side_conversation::LiveSideParents>>,
        // 重启自动续跑开关。`None` 时接到 `auto_resume_switch`（默认关）；
        // `Some(gate)` 供 `with_auto_resume_flag(true)` 在启动前就打开门。
        auto_resume_gate: Option<crate::auto_resume_gate::AutoResumeGate>,
        // 启动前的夹具回调（重启自动续跑 E2E 用）。在 `serve()` spawn 之前同步执行。
        boot_seed: Option<BootSeed>,
    ) -> Self
    where
        F: Fn(
                Option<yi_agent_core::Session>,
                &std::path::Path,
                crate::thread_store::ThreadMode,
                &crate::server::SessionAssembleContext,
            ) -> anyhow::Result<BuiltAgent>
            + Send
            + Sync
            + 'static,
    {
        // 不注入时用生产判定，也就是**开**：看板转正后写操作臂默认可达。
        // `with_scope_and_kanban` 只在需要强制「关」或在同一条连接上中途翻转时
        // 才用；默认开是有意的，别把它当成可随手改回的偶然值。
        let kanban_gate = kanban_gate.unwrap_or_else(|| crate::feature_gates::always_on());
        // 可翻转句柄，**与上面那个 `kanban_gate` 是两回事**，别把两者的默认值
        // 混为一谈：`kanban_gate` 是判定函数（默认生产判定，看板转正后恒为开），
        // 这个 `AtomicBool` 只是「测试想中途拨动」时用的可写载体。它默认 `false`
        // 且**只**在 `with_scope_and_kanban` 里被注入的闸门读到——不注入闸门时
        // 没人读它，所以这个 `false` 不代表「既有用例默认不看板」。
        let kanban_switch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // 互聊开关与信箱：与主循环共享同一实例；闭包读可翻转的 `peer_switch`，
        // 默认关（stable 行为），用例可打开或中途拨动。
        let peer_switch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let peer_gate: crate::feature_gates::FeatureGate = {
            let switch = Arc::clone(&peer_switch);
            Arc::new(move || switch.load(std::sync::atomic::Ordering::SeqCst))
        };
        let peer_inbox = crate::peer_messaging::PeerInbox::new();
        // 持久模式总开关：与主循环共享同一闭包，默认关（stable 行为）。
        let persistent_switch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let persistent_gate: crate::feature_gates::FeatureGate = {
            let switch = Arc::clone(&persistent_switch);
            Arc::new(move || switch.load(std::sync::atomic::Ordering::SeqCst))
        };
        // 重启自动续跑开关：默认接到可翻转的 `auto_resume_switch`（假），
        // 需要启动前就打开的用例传 `Some(constant(true))`。
        let auto_resume_switch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let auto_resume_gate: crate::auto_resume_gate::AutoResumeGate = auto_resume_gate
            .unwrap_or_else(|| {
                let switch = Arc::clone(&auto_resume_switch);
                Arc::new(move || switch.load(std::sync::atomic::Ordering::SeqCst))
            });
        let (client_w, server_r) = tokio::io::duplex(64 * 1024);
        let (server_w, client_r) = tokio::io::duplex(64 * 1024);
        let index_dir = tempfile::TempDir::new().unwrap();
        // workdir 必须逐个用例隔离。共享的 `/tmp/yi-agent-app-server-test`
        // 会让 `thread/start` 经 attach_delegation 同步拉起/复用**同一个**
        // cwd 的 subagent daemon；全量并发下上百个用例抢同一 socket，实测
        // attach 双峰分布 12~27s vs 70~190ms，前者超过 `EVENT_WAIT`(30s)
        // 即 panic `timed out waiting for a message`。改隔离后同一用例
        // 从 24s 降到 0.6s。
        //
        // 只在调用方**没有**显式指定 workdir 时才替换：很多用例自己建
        // `TempDir` 赋给 `cfg.workdir` 再断言该目录下的落盘文件
        // （如 `title.rs` 读 `.yi-agent/threads/<tid>.meta.json`），
        // 无条件覆盖会让它们一起失败（实测 80 个）。
        let fallback_workdir =
            if cfg.workdir == std::path::Path::new(crate::test_support::DEFAULT_TEST_WORKDIR) {
                Some(tempfile::TempDir::new().unwrap())
            } else {
                None
            };
        let mut cfg = cfg;
        if let Some(dir) = &fallback_workdir {
            cfg.workdir = dir.path().to_path_buf();
        }
        // 常驻登记落在隔离目录里:`plugin/query` 与驱动器测试不得写真的
        // `~/.yi-agent`。
        let resident_dir = tempfile::TempDir::new().unwrap();
        let workspaces = Arc::new(WorkspaceIndex::new(
            index_dir.path().join("workspaces.json"),
        ));
        // 配对状态也落在隔离目录里:`device/list` 从空表起步,且绝不碰用户
        // 真实的 `~/.yi-agent/devices.json`。
        let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
            index_dir.path().join("devices.json"),
        )));
        // 与主循环共享同一个扇出中心,便于测试直接断言订阅状态
        // (`thread/subscribe` 的效果)。
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        // 桌面端中继：与主循环共享同一实例（clone 共用同一份等待表/配置）。
        // 初始配置为「关闭」（`initialize` 不带 `peerRelay` 时也落回关闭），
        // 故注入它不改变任何既有用例的线上行为。
        let peer_relay = Arc::new(crate::peer_messaging::PeerRelayClient::new(Arc::clone(
            &hub,
        )));
        // 主题句柄与 `cfg.workdir` 一致：`ui/settings/read` 从 `cfg.workdir`
        // 读、`write` 经句柄落盘，两者不同则会各看各的。
        let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
        // skill 根同样落在隔离目录里:`skill/list` 不得枚举开发者真实的
        // `~/.yi-agent/skills`。
        let skills_home = tempfile::TempDir::new().unwrap();
        // 模型清单也落在隔离目录里:`model/*` 不得写开发者真实的
        // `~/.yi-agent/models.json`(里面是明文密钥)。
        let models_dir = tempfile::TempDir::new().unwrap();
        // 组长信箱:先造一份,clone 进 `serve`,原件留在 `Harness` 上。
        let lead_inbox = crate::lead::LeadInbox::new();
        // 组长动作信箱:同一手法,与主循环共享。
        let lead_action_inbox = crate::lead::LeadActionInbox::new();
        let live_side_parents = live_side_parents
            .unwrap_or_else(|| Arc::new(crate::side_conversation::LiveSideParents::new()));
        // 桥接产物记进槽:用例要能直接持父屏障,见 `side_bridge_slot` 的注释。
        let side_bridge_slot: Arc<StdMutex<Option<Arc<crate::side_conversation::SideAppBridge>>>> =
            Arc::new(StdMutex::new(None));
        let thread_roots: crate::server::ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
        // 项目运行时登记表：与主循环共享同一实例，用例据此注入「该项目起不来」
        // 的缓存失败，观察 attach 的降级与自愈。
        let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
        // 装配完成后 `cfg` 被移进 `serve`；用例要按**替换后**的 workdir 定位
        // 项目键，故先留一份。
        let harness_workdir = cfg.workdir.clone();
        if let Some(seed) = boot_seed {
            let switches = BootGateSwitches {
                auto_resume_switch: &auto_resume_switch,
                persistent_switch: &persistent_switch,
            };
            seed(resident_dir.path(), &harness_workdir, &switches);
        }
        let handle = tokio::spawn(serve_scoped(
            server_r,
            server_w,
            cfg,
            permission_timeout,
            workspaces,
            Arc::clone(&pairing),
            Arc::clone(&hub),
            RuntimeAttachments {
                runtimes: Arc::clone(&runtimes),
                thread_roots: Arc::clone(&thread_roots),
                models_path: models_dir.path().join("models.json"),
                websearch_path: models_dir.path().join("websearch.json"),
                settings_path: models_dir.path().join("settings.json"),
                // 默认静态装配；`with_live_settings` 才注入共享实例。
                live_settings: live_settings.clone(),
                // harness 默认关（= stable 行为）；`with_lead_flag(true)` 打开的
                // 那个构造器会把这个值换成开着的判定。
                lead_gate,
                // 旁支默认**开**：既有 side 测试全部假定能力可用（spec §6）。
                // 需要关的用例走 `with_scope_side_flag_and_registry`。
                side_gate,
                kanban_gate,
                // ChatGPT 订阅是实验开关：harness 默认关（要开的用例自建 harness）。
                chatgpt_subscription_oauth_gate: crate::feature_gates::constant(false),
                // 凭证也落隔离目录：harness 绝不读写开发者真实的 `~/.yi-agent`。
                chatgpt_token_manager: yi_agent_runtime::chatgpt_oauth::shared_token_manager(
                    models_dir.path(),
                ),
                // 引导的 .env / preferences 也落在隔离目录里:onboarding/*
                // 不得写开发者真实的 `~/.yi-agent`。
                onboarding_preferences_path: index_dir.path().join("preferences.json"),
                resident_dir: resident_dir.path().to_path_buf(),
                skills_home: skills_home.path().to_path_buf(),
                live_side_parents: Some(Arc::clone(&live_side_parents)),
                // 工厂在 hub 与活父表都就位之后才被调用:桥接必须握住主循环那个
                // `Broadcaster`,否则定向通知写进一个没人监听的通道。
                side_bridge: side_bridge.as_ref().map(|make| {
                    build_recorded_bridge(
                        &side_bridge_slot,
                        make,
                        &hub,
                        &live_side_parents,
                        &harness_workdir,
                    )
                }),
                theme,
                // 与主循环**共享**同一份信箱(clone 共用同一个 broadcast
                // sender):测试经 `lead_inbox` 直接投递的消息必须被主循环
                // 收到,自造第二份会投进没人听的通道。
                lead_inbox: lead_inbox.clone(),
                lead_action_inbox: lead_action_inbox.clone(),
                // 测试里绝不 spawn 真实 daemon：钩子直接回错误，由 RPC 臂记 warn 并继续。
                kanban_wake_override: Some(Arc::new(|_| {
                    Err("test harness: daemon wake disabled".to_string())
                })),
                peer_inbox: peer_inbox.clone(),
                peer_gate,
                // 与主循环共享同一份中继：握手帧里的 `peerRelay` / `slotId` /
                // `slotLabel` 写进它，用例也能经 `h.peer_relay` 发反向请求。
                peer_relay: Some(Arc::clone(&peer_relay)),
                persistent_gate,
                auto_resume_gate,
            },
            build,
            scope,
        ));
        Self {
            client_w,
            client_r: BufReader::new(client_r),
            pending: std::collections::VecDeque::new(),
            handle,
            _index_dir: index_dir,
            _fallback_workdir: fallback_workdir,
            _models_dir: models_dir,
            resident_dir,
            pairing,
            hub,
            lead_inbox,
            lead_action_inbox,
            thread_roots,
            runtimes,
            workdir: harness_workdir,
            live_side_parents,
            // 由 `with_scope_and_kanban` 覆写；其余构造器不看板。
            kanban_switch,
            peer_switch,
            persistent_switch,
            auto_resume_switch,
            peer_inbox,
            peer_relay,
            side_bridge_slot,
        }
    }

    /// 宿主那份旁支桥接。构造器未注入工厂时（`side_bridge = None`）为 `None`。
    #[allow(dead_code)]
    pub(crate) fn side_bridge(&self) -> Option<Arc<crate::side_conversation::SideAppBridge>> {
        self.side_bridge_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn hub(&self) -> Arc<crate::broadcast::Broadcaster> {
        Arc::clone(&self.hub)
    }

    pub(crate) fn pairing(&self) -> Arc<PairingState> {
        Arc::clone(&self.pairing)
    }

    pub(crate) async fn send(&mut self, line: &str) {
        self.client_w.write_all(line.as_bytes()).await.unwrap();
        self.client_w.write_all(b"\n").await.unwrap();
        self.client_w.flush().await.unwrap();
    }

    /// 投一条消息给组长并等主循环回执,返回回执本身。
    ///
    /// 既然主循环现在对门控 / 熔断 / 队列满都回 `Err`,测试必须能看见那个 `Err`
    /// (而不是像旧的 `broadcast` 那样静默成功)。等回执的另一层好处是它同时构成
    /// 「主循环已处理」的栅栏,不需要再拿一次同步 RPC 当屏障。
    pub(crate) async fn deliver_lead_message_for_test(
        h: &Harness,
        workdir: &std::path::Path,
        from_thread_id: &str,
        text: &str,
    ) -> Result<(), String> {
        h.lead_inbox
            .deliver_with_receipt(
                crate::thread_store::ThreadStore::new(workdir).project_key(),
                from_thread_id.to_string(),
                text.to_string(),
                crate::lead::LEAD_ACTION_TIMEOUT,
            )
            .await
    }

    /// 同上,但要求成功(既有用例的语义:这一步本来就不该被拒)。
    pub(crate) async fn deliver_lead_message_ok_for_test(
        h: &Harness,
        workdir: &std::path::Path,
        from_thread_id: &str,
        text: &str,
    ) {
        Harness::deliver_lead_message_for_test(h, workdir, from_thread_id, text)
            .await
            .expect("lead delivery must be accepted");
    }

    pub(crate) async fn read_value(&mut self) -> serde_json::Value {
        if let Some(v) = self.pending.pop_front() {
            return v;
        }
        self.read_value_from_wire().await
    }

    async fn read_value_from_wire(&mut self) -> serde_json::Value {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, self.client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for a message")
            .expect("read_line failed");
        assert!(n > 0, "unexpected EOF while waiting for a message");
        serde_json::from_str(buf.trim()).expect("server wrote invalid JSON")
    }

    /// 与 [`Harness::read_matching`] 相同的寻找语义，但**保留**所有不匹配的帧。
    ///
    /// 旁支测试要「先拿响应、再等通知」：响应读到时穿插在中间的通知不能丢。
    pub(crate) async fn read_matching_keep(
        &mut self,
        limit: usize,
        mut want: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        for _ in 0..self.pending.len() {
            let v = self.pending.pop_front().expect("length checked");
            if want(&v) {
                return v;
            }
            self.pending.push_back(v);
        }
        for _ in 0..limit {
            let v = self.read_value_from_wire().await;
            if want(&v) {
                return v;
            }
            self.pending.push_back(v);
        }
        panic!("no matching frame in {limit} frames");
    }

    pub(crate) async fn read_matching(
        &mut self,
        limit: usize,
        mut want: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        // 先扫已在队列里的：调用方可能已经读过几帧。
        for _ in 0..self.pending.len() {
            let v = self.pending.pop_front().expect("length checked");
            if want(&v) {
                return v;
            }
            self.pending.push_back(v);
        }
        for _ in 0..limit {
            let v = self.read_value_from_wire().await;
            if want(&v) {
                return v;
            }
            if v.get("id").is_some() {
                self.pending.push_back(v);
            }
        }
        panic!("no matching frame in {limit} frames");
    }

    pub(crate) async fn try_read_value(&mut self, wait: Duration) -> Option<serde_json::Value> {
        let mut buf = String::new();
        match tokio::time::timeout(wait, self.client_r.read_line(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => serde_json::from_str(buf.trim()).ok(),
            _ => None,
        }
    }

    pub(crate) async fn read_until_turn_completed(&mut self) -> serde_json::Value {
        for _ in 0..40 {
            let v = self.read_value().await;
            if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
                return v;
            }
        }
        panic!("turn/completed never arrived");
    }

    pub(crate) async fn shutdown(self) {
        let Harness {
            client_w, handle, ..
        } = self;
        drop(client_w);
        let res = tokio::time::timeout(EVENT_WAIT, handle)
            .await
            .expect("server must shut down within the timeout")
            .expect("server task must not panic");
        assert!(res.is_ok(), "serve_stdio should return Ok on EOF: {res:?}");
    }
}

pub(crate) async fn initialize(h: &mut Harness) {
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await;
    // 用「找 id」而不是「读第一帧」：后台能力探测的广播可以插在中间。
    let v = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(1)))
        .await;
    assert!(
        v.get("result").is_some() || v.get("error").is_some(),
        "initialize must respond with the request id: {v}"
    );
}

async fn start_thread(h: &mut Harness) -> String {
    initialize(h).await;
    h.send(r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{}}"#)
        .await;
    // 取响应里的 thread_id；中间的 `thread/started` 通知与后台广播一律不丢。
    let v = h
        .read_matching(64, |v| v.get("id") == Some(&serde_json::json!(2)))
        .await;
    v["result"]["thread_id"].as_str().unwrap().to_string()
}

async fn read_response(h: &mut Harness, want: u64) -> serde_json::Value {
    h.read_matching(64, |v| v.get("id") == Some(&serde_json::json!(want)))
        .await
}

/// Read frames until the response whose `id` matches arrives.
///
/// 预算是**墙钟**，不是帧数：慢 provider 每 5ms 推一段 `item/delta`，并行负载
/// 下一次 `spawn_blocking` 的 SQLite 读就可能超过「12 帧」这样的旧预算，于是
/// 响应明明在路上却被判成「没响应」。帧数从来不是等待时间的可靠代理，死线才
/// 是。
async fn read_response_within_budget(h: &mut Harness, id: u64) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(id)) {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no response for id {id} within {EVENT_WAIT:?}"
        );
    }
}

fn replayed_items_of(v: &serde_json::Value) -> Vec<crate::protocol::Item> {
    match v.get("method").and_then(|m| m.as_str()) {
        Some("item/completed") => {
            vec![serde_json::from_value(v["params"]["item"].clone()).unwrap()]
        }
        Some("items/completed") => v["params"]["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|it| serde_json::from_value(it.clone()).unwrap())
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

async fn collect_replayed_items(h: &mut Harness, want: u64) -> Vec<crate::protocol::Item> {
    let mut out = Vec::new();
    for _ in 0..4096 {
        let v = h.read_value().await;
        out.extend(replayed_items_of(&v));
        if v.get("id") == Some(&serde_json::json!(want)) {
            break;
        }
    }
    out
}

async fn await_notification(
    h: &mut Harness,
    method: &str,
    timeout: Duration,
) -> Option<serde_json::Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let slice = remaining.min(Duration::from_millis(1000));
        match tokio::time::timeout(slice, h.read_value()).await {
            Ok(v) => {
                if v.get("method").and_then(|m| m.as_str()) == Some(method) {
                    return Some(v);
                }
            }
            Err(_) => {
                if tokio::time::Instant::now() >= deadline {
                    return None;
                }
            }
        }
    }
}

fn summary(
    task_id: &str,
    state: &str,
    thread_id: Option<&str>,
) -> yi_agent_store::ipc::IpcTaskSummary {
    yi_agent_store::ipc::IpcTaskSummary {
        task_id: task_id.into(),
        state: state.into(),
        is_root: false,
        parent_task_id: Some("root".into()),
        thread_id: thread_id.map(str::to_string),
        usage: yi_agent_store::ipc::IpcTaskUsage::default(),
        role: "execution".to_string(),
        container_activity: "unknown".to_string(),
        historical_execution_state: None,
        objective: None,
        subagent_role: None,
        model: None,
        last_step: None,
    }
}

async fn rpc(
    h: &mut Harness,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string(),
    )
    .await;
    read_response(h, id).await
}

fn write_a_re_encodable_png_into_memory() -> Vec<u8> {
    let img = ::image::RgbImage::from_fn(4096, 64, |x, y| {
        ::image::Rgb([(x % 251) as u8, (y % 253) as u8, ((x ^ y) % 255) as u8])
    });
    let mut buf = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut buf),
        ::image::ImageFormat::Png,
    )
    .unwrap();
    buf
}

fn write_an_uncompressed_png(path: &std::path::Path) -> Vec<u8> {
    let mut state: u32 = 0x1234_5678;
    let img = ::image::RgbImage::from_fn(1024, 1024, |_, _| {
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        ::image::Rgb([next() as u8, next() as u8, next() as u8])
    });
    img.save_with_format(path, ::image::ImageFormat::Png)
        .unwrap();
    std::fs::read(path).unwrap()
}

struct PermissionMockProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl yi_agent_core::Provider for PermissionMockProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        // 标题请求不是对话轮：不参与下方按次数脚本化的计数，否则首轮会把
        // 「第 0 次」让给标题调用，脚本化序列整体错位。
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("t".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        use yi_agent_core::provider::{ProviderEvent, StopReason};
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if n == 0 {
            vec![
                ProviderEvent::ToolUseStart {
                    id: "c1".into(),
                    name: "bash".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "c1".into(),
                    partial_json: r#"{"cmd":"ls"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "c1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]
        };
        Ok(futures::stream::iter(events).boxed())
    }
}

struct FakeBash;

#[async_trait]
impl yi_agent_core::Tool for FakeBash {
    fn name(&self) -> &str {
        "bash"
    }
    fn schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object" })
    }
    fn description(&self) -> &str {
        "fake bash"
    }
    async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
        yi_agent_core::ToolResult::text("ran")
    }
}

struct SlowCallProvider;

static SLOW_CALL_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[async_trait]
impl yi_agent_core::Provider for SlowCallProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        SLOW_CALL_ENTERED.store(true, Ordering::SeqCst);
        // 请求发出后、响应头到达前的等待：真实 provider 在这里等 HTTP。
        tokio::time::sleep(Duration::from_secs(30)).await;
        use yi_agent_core::provider::{ProviderEvent, StopReason};
        let events = vec![
            ProviderEvent::TextDelta("late".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

fn build_slow_call_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(SlowCallProvider);
    let config = yi_agent_core::AgentConfig::default();
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::new(yi_agent_core::ToolRegistry::new()),
        config.clone(),
    );
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

struct LongToolProvider;
#[async_trait]
impl yi_agent_core::Provider for LongToolProvider {
    async fn call_stream(
        &self,
        _req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent, StopReason};
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "c1".into(),
                name: "bash".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "c1".into(),
                partial_json: r#"{"command":"sleep 60"}"#.into(),
            },
            ProviderEvent::ToolUseEnd { id: "c1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

fn build_long_tool_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(LongToolProvider);
    // 权限层直接放行（yolo 打开），不必走审批，直接进入 ACT。
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(true),
        std::path::PathBuf::from("/tmp"),
        Arc::new(|_cmd: &str| None),
    ));
    let registry =
        yi_agent_runtime::bootstrap::build_tool_setup(&crate::test_support::test_config(), false)
            .unwrap();
    let config = yi_agent_core::AgentConfig::default();
    let (decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let mut agent = yi_agent_core::Agent::new(
        provider.clone(),
        Arc::clone(&registry.tools),
        config.clone(),
    )
    .with_permission(checker.clone(), rx_arc.clone());
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: Some(decision_tx),
        decision_rx: Some(rx_arc),
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(true),
        process_manager: Arc::clone(&registry.process_manager),
        mcp: None,
    })
}

fn build_permission_agent(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(PermissionMockProvider {
        calls: AtomicUsize::new(0),
    });
    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(Arc::new(FakeBash));
    let config = yi_agent_core::AgentConfig::default();
    let checker = Arc::new(yi_agent_core::permission::PermissionChecker::new(
        yi_agent_core::permission::PermissionsConfig::default(),
        yi_agent_core::autonomy::YoloSwitch::new(false),
        std::path::PathBuf::from("/tmp/yi-agent-app-server-test"),
        Arc::new(|_cmd: &str| None),
    ));
    let (decision_tx, decision_rx) = mpsc::channel::<(u64, Decision)>(16);
    let rx_arc = Arc::new(Mutex::new(decision_rx));
    let mut agent = yi_agent_core::Agent::new(provider.clone(), Arc::new(registry), config.clone())
        .with_permission(checker.clone(), rx_arc.clone());
    apply_session(&mut agent, session);
    Ok(BuiltAgent {
        agent,
        provider,
        config,
        decision_tx: Some(decision_tx),
        decision_rx: Some(rx_arc),
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

pub(crate) async fn serve_ws_with_permission_agent(
    listener: tokio::net::TcpListener,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
    pairing: Arc<PairingState>,
) -> anyhow::Result<()> {
    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    crate::ws::serve_ws_inner(
        listener,
        cfg,
        workspaces,
        pairing,
        theme,
        // 这条测试接缝没有设置来源：静态装配，与历史行为一致。
        None,
        build_permission_agent,
    )
    .await
}

/// UDS 版 [`serve_ws_with_permission_agent`]：agent 工厂会触发一次 bash 审批，供
/// `unix.rs` 的「0 客户端挂起审批 → 重连重放」E2E 用。
#[cfg(unix)]
pub(crate) async fn serve_unix_with_permission_agent(
    socket_path: std::path::PathBuf,
    cfg: RuntimeConfig,
    workspaces: Arc<WorkspaceIndex>,
) -> anyhow::Result<()> {
    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    crate::unix::serve_unix_inner(
        socket_path,
        cfg,
        workspaces,
        theme,
        // 这条测试接缝没有设置来源：静态装配，与历史行为一致。
        None,
        build_permission_agent,
    )
    .await
}

async fn read_until_approval(h: &mut Harness) -> String {
    for _ in 0..20 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("item/toolCall/requestApproval") {
            return v["id"]
                .as_str()
                .expect("approval id must be a string")
                .to_string();
        }
    }
    panic!("expected an item/toolCall/requestApproval notification");
}

async fn read_thread_start_response(h: &mut Harness, want: u64) -> String {
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(want)) {
            return v["result"]["thread_id"]
                .as_str()
                .expect("thread/start response must carry thread_id")
                .to_string();
        }
    }
    panic!("no thread/start response for id {want}");
}

async fn list_all(h: &mut Harness) -> serde_json::Value {
    h.send(r#"{"jsonrpc":"2.0","id":901,"method":"thread/listAll","params":{}}"#)
        .await;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(901)) {
            return v;
        }
    }
    panic!("thread/listAll must respond");
}

fn content_epoch_of(list: &serde_json::Value, thread_id: &str) -> u64 {
    let row = find_listed(list, thread_id);
    row["content_epoch"]
        .as_u64()
        .unwrap_or_else(|| panic!("content_epoch must be present: {row}"))
}

fn last_item_id_of(list: &serde_json::Value, thread_id: &str) -> Option<String> {
    find_listed(list, thread_id)["last_item_id"]
        .as_str()
        .map(str::to_string)
}

fn find_listed<'a>(list: &'a serde_json::Value, thread_id: &str) -> &'a serde_json::Value {
    let in_groups = list["result"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["threads"].as_array().into_iter().flatten());
    let in_pinned = list["result"]["pinned"].as_array().into_iter().flatten();
    in_groups
        .chain(in_pinned)
        .find(|t| t["thread_id"] == serde_json::json!(thread_id))
        .unwrap_or_else(|| panic!("thread {thread_id} must be listed: {list}"))
}

async fn add_workspace(h: &mut Harness, id: u64, path: &str) {
    h.send(
        &serde_json::json!({"jsonrpc":"2.0","id":id,"method":"workspace/add",
        "params":{"path": path}})
        .to_string(),
    )
    .await;
    for _ in 0..8 {
        let v = h.read_value().await;
        if v.get("id") == Some(&serde_json::json!(id)) {
            return;
        }
    }
    panic!("workspace/add must respond");
}

fn write_meta(
    dir: &Path,
    id: &str,
    title: &str,
    driver_project: Option<&str>,
    driver_ref: Option<&str>,
) {
    let meta = crate::thread_store::ThreadMeta {
        thread_id: id.into(),
        cwd: dir.to_string_lossy().into(),
        model: "m".into(),
        created_at: 0,
        updated_at: 0,
        title: Some(title.into()),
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
    crate::thread_store::ThreadStore::new(dir)
        .create(&meta)
        .unwrap();
}

fn write_lead_meta(dir: &Path, id: &str) {
    let meta = crate::thread_store::ThreadMeta {
        thread_id: id.into(),
        cwd: dir.to_string_lossy().into(),
        model: String::new(),
        created_at: 0,
        updated_at: 0,
        title: Some("组长".into()),
        permission_mode: crate::thread_store::ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        preserve_thinking: true,
        avatar: None,
        content_epoch: 0,
        last_item_id: None,
        extra_roots: Vec::new(),
        role: Some(crate::thread_store::LEAD_ROLE.to_string()),
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
    };
    crate::thread_store::ThreadStore::new(dir)
        .create(&meta)
        .unwrap();
}

fn git_project(dir: &Path) -> PathBuf {
    let run = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    };
    std::fs::create_dir_all(dir).unwrap();
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.email", "t@t"]);
    run(&["config", "user.name", "t"]);
    // 复刻真实项目的 .gitignore：宿主运行态 `.yi-agent/` 本就被忽略（见仓库根
    // .gitignore）。少了它，`write_meta` 写下的 `<cwd>/.yi-agent/…` 在 worktree
    // 内是 untracked——git 会判"脏"，`worktree remove` 也会被拒。这不是测试造作，
    // 而是生产里同样被忽略：不补它，"干净且已并入 → 静默删"那条根本走不到。
    std::fs::write(dir.join(".gitignore"), ".yi-agent/\n.worktrees/\n").unwrap();
    std::fs::write(dir.join("f.txt"), "hi").unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-q", "-m", "init"]);
    dir.canonicalize().unwrap()
}

fn git_kanban_worktree(project: &Path, card_id: &str) -> PathBuf {
    let slug = crate::worktree_reclaim::slugify(card_id);
    let path = project.join(".worktrees/kanban").join(&slug);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(project)
            .args(["worktree", "add", "-q"])
            .arg(&path)
            .args(["-b", &format!("kanban/{slug}")])
            .status()
            .unwrap()
            .success()
    );
    path.canonicalize().unwrap()
}

async fn isolated_harness() -> (Harness, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = crate::test_support::test_config();
    cfg.workdir = dir.path().to_path_buf();
    (Harness::with_cfg(cfg).await, dir)
}

/// 与 [`tooling_names_for`] 同一装配,但返回整张注册表——需要断元数据
/// (`requires_confirmation` / `read_only` / `source`)的用例用这个。
fn tooling_registry_for(
    repo: &std::path::Path,
    runtime: &std::path::Path,
    thread_id: &str,
    project_key: String,
    lead_agent_enabled: Option<bool>,
) -> Arc<yi_agent_core::ToolRegistry> {
    let mut cfg = test_config();
    cfg.workdir = repo.to_path_buf();
    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.to_path_buf(),
            &isolated_models_path(runtime),
        )
        .expect("a clean git repo must attach"),
    );
    let binding = RuntimeBinding::managed(
        &cfg,
        runtime.to_path_buf(),
        isolated_models_path(runtime),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(binding, attached.attached_root.clone());
    let lead_gate = lead_agent_enabled.map(crate::feature_gates::constant);
    build_runtime_tooling(
        &cfg,
        &root,
        thread_id,
        yi_agent_core::autonomy::YoloSwitch::new(false),
        test_theme(),
        &crate::server::SessionAssembleContext::default(),
        project_key,
        crate::lead::LeadInbox::new(),
        crate::lead::LeadActionInbox::new(),
        &crate::test_support::empty_workspace_index(),
        lead_gate.as_ref(),
        Vec::new(),
        crate::peer_messaging::PeerInbox::new(),
        None,
        None,
        None, /* peer_relay: 这些夹具不接桌面端中继 */
    )
    .expect("tooling")
    .registry
}

fn tooling_names_for(
    repo: &std::path::Path,
    runtime: &std::path::Path,
    thread_id: &str,
    project_key: String,
    lead_agent_enabled: Option<bool>,
) -> Vec<String> {
    tooling_registry_for(repo, runtime, thread_id, project_key, lead_agent_enabled).names()
}

async fn isolated_lead_harness() -> (Harness, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = crate::test_support::test_config();
    cfg.workdir = dir.path().to_path_buf();
    (
        Harness::with_cfg_and_lead_gate(cfg, crate::feature_gates::constant(true)).await,
        dir,
    )
}

fn has_lead_meta(project: &std::path::Path) -> bool {
    crate::thread_store::ThreadStore::new(project)
        .list()
        .map(|metas| {
            metas
                .iter()
                .any(|m| m.role.as_deref() == Some(crate::thread_store::LEAD_ROLE))
        })
        .unwrap_or(false)
}

pub(crate) fn tick_test_session(
    project: &Path,
    thread_id: &str,
    status: ThreadStatus,
) -> ThreadSession {
    let (prompt_tx, _prompt_rx) = mpsc::channel(1);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel(1);
    let (interject_tx, _interject_rx) = mpsc::channel(1);
    let (session_tx, _session_rx) = mpsc::channel(1);
    ThreadSession {
        thread_id: thread_id.to_string(),
        cwd: project.display().to_string(),
        model: "test".to_string(),
        active_turn_id: None,
        persistent_mode: crate::session::empty_persistent_mode_controller(),
        side_source: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        detected_urls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
        prompt_tx,
        interrupt_tx,
        interject_tx,
        in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        session_tx,
        store: Arc::new(crate::thread_store::ThreadStore::new(project)),
        status: Arc::new(StdMutex::new(status)),
        subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
        writer_lock: None,
        live_session: None,
        context_inspector: crate::session::empty_context_inspector(),
    }
}

struct GatedToolProvider {
    conversation_calls: AtomicUsize,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    later_messages: Arc<std::sync::Mutex<Vec<Vec<yi_agent_core::Message>>>>,
}

#[async_trait]
impl yi_agent_core::Provider for GatedToolProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::{ProviderEvent as E, StopReason};
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            return Ok(futures::stream::iter(vec![
                E::TextDelta("t".into()),
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        if self.conversation_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            // 后台这一轮停在"模型调用在飞"的窗口里,直到测试放行。
            self.entered.notify_one();
            self.release.notified().await;
            return Ok(futures::stream::iter(vec![
                E::ToolUseStart {
                    id: "c1".into(),
                    name: "glob".into(),
                },
                E::ToolUseDelta {
                    id: "c1".into(),
                    partial_json: r#"{"pattern":"*.md"}"#.into(),
                },
                E::ToolUseEnd { id: "c1".into() },
                E::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed());
        }
        self.later_messages
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.messages.clone());
        Ok(futures::stream::iter(vec![
            E::TextDelta("background done".into()),
            E::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed())
    }
}

fn gated_lead_factory(
    provider: Arc<GatedToolProvider>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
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

fn recording_agent_factory(
    seen: Arc<std::sync::Mutex<Vec<usize>>>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    move |session, cwd, mode, ctx| {
        let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(RecordingProvider {
            seen: Arc::clone(&seen),
        });
        build_test_agent_with_provider(provider, session, cwd, mode, ctx)
    }
}

async fn wait_for_lead_turn_to_settle(workdir: &Path, thread_id: &str, texts: &[&str]) {
    let partial = workdir
        .join(".yi-agent/threads")
        .join(format!("{thread_id}.partial.json"));
    let store = crate::thread_store::ThreadStore::new(workdir);
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    loop {
        // 迁移后 `.jsonl` 不再被写：落盘判据改成 SQLite 里的 item。
        let appended = store
            .persisted_item_jsons_for_test(thread_id)
            .map(|items| {
                let joined: String = items.iter().map(|it| it.to_string()).collect();
                texts.iter().all(|t| joined.contains(t))
            })
            .unwrap_or(false);
        let loaded = store
            .load(thread_id)
            .ok()
            .flatten()
            .is_some_and(|loaded| transcript_contains(&loaded.messages, texts));
        if appended && loaded && !partial.exists() {
            return;
        }
        if std::time::Instant::now() > deadline {
            panic!(
                "the lead turn never settled for {texts:?} \
                 (appended={appended}, loaded={loaded}, partial={})",
                partial.exists()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn transcript_contains(messages: &[yi_agent_core::Message], texts: &[&str]) -> bool {
    texts.iter().all(|want| {
        messages.iter().any(|m| {
            m.content.iter().any(|b| match b {
                yi_agent_core::ContentBlock::Text(text) => text.contains(want),
                _ => false,
            })
        })
    })
}

fn item_id_owned(it: &crate::protocol::Item) -> Option<String> {
    item_id(it).map(|s| s.to_string())
}

async fn clear_thread_retrying(h: &mut Harness, tid: &str) -> serde_json::Value {
    for attempt in 0..20 {
        let id = 100 + attempt;
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"thread/clear","params":{{"threadId":"{tid}"}}}}"#
        ))
        .await;
        loop {
            let v = h.read_value().await;
            if v.get("id") == Some(&serde_json::json!(id)) {
                if v["error"]["code"] != -32012 {
                    return v;
                }
                break; // 还在 turn 收尾窗口内：等一会儿再试
            }
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    }
    panic!("thread/clear kept answering -32012");
}

async fn run_a_turn_and_wait_for_persist(
    h: &mut Harness,
    workdir: &std::path::Path,
    tid: &str,
    text: &str,
) {
    h.send(
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 700, "method": "turn/start",
            "params": { "threadId": tid, "input": [{ "type": "text", "text": text }] },
        })
        .to_string(),
    )
    .await;
    let store = crate::thread_store::ThreadStore::new(workdir);
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut persisted = false;
    while tokio::time::Instant::now() < deadline {
        // 迁移后 `.jsonl` 不再被写：落盘判据改成 SQLite 里确有该 thread 的 item。
        if store
            .persisted_item_count_for_test(tid)
            .is_ok_and(|n| n > 0)
        {
            persisted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(persisted, "turn for {tid} must reach disk");
    for _ in 0..60 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
            // 广播不等于收尾完成：完成水位、meta 写回与占位释放都排在它之后。
            // 凡是用完这个辅助就立刻读 meta / 发下一条 RPC 的测试，都必须在
            // 这里等到会话真的回到 Idle，否则测的就是收尾窗口里的中间态。
            wait_until_turn_released(h, tid).await;
            return;
        }
    }
    panic!("turn/completed never arrived for {tid}");
}

fn compactable_factory(
    session: Option<yi_agent_core::Session>,
    _cwd: &std::path::Path,
    _mode: crate::thread_store::ThreadMode,
    _ctx: &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent> {
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let config = yi_agent_core::AgentConfig::default();
    let session = session.unwrap_or_else(|| {
        let mut s = yi_agent_core::Session::new();
        s.replace_messages(vec![
            yi_agent_core::Message::user("first"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "reply".into(),
            )]),
            yi_agent_core::Message::user("second"),
        ]);
        s
    });
    Ok(BuiltAgent {
        agent: yi_agent_core::Agent::new(
            provider.clone(),
            Arc::new(yi_agent_core::ToolRegistry::new()),
            config.clone(),
        )
        .with_session(session),
        provider,
        config,
        decision_tx: None,
        decision_rx: None,
        catalog: None,
        yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
        process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        mcp: None,
    })
}

async fn compact_thread(h: &mut Harness, tid: &str) -> serde_json::Value {
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"thread/compact","params":{{"threadId":"{tid}"}}}}"#
    ))
    .await;
    read_response_within_budget(h, 9).await
}

/// 等这一轮**真正收尾**：会话已回到 `Idle`，占位被主循环还了回来。
///
/// `turn/completed` 是**广播**，不是收尾完成。按协议（`protocol.rs` 的
/// `TurnCompleted::completed_at` 注释），广播发生在 driver 的流消费处，落盘在
/// 它之后的 `persist_and_finish_turn`，而占位释放还要再等主循环收到
/// `TurnEvent::Finished` 才执行。三者是三段时间。
///
/// 于是「收到 `turn/completed` 就立刻发下一条 RPC」会在收尾窗口里撞上
/// `-32012 turn already in progress`，这不是产品缺陷，而是测试把广播误当成了
/// 收尾完成。判据取 `thread/listAll` 里的 `status`：只有主循环把 `Finished`
/// 处理完、`rollback_turn` 把状态改回 `Idle`，它才会是 `"idle"`。
///
/// 刻意**不**用 `turn/interrupt` 的 `alreadyIdle` 做探针：它会往该会话的
/// interrupt 通道投递一个信号。陈旧信号虽按 `turn_id` 比对后会被忽略，但探针
/// 本身不该产生任何写入，否则「测试辅助」就成了被测系统的一部分。
async fn wait_until_turn_released(h: &mut Harness, tid: &str) {
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let list = list_all(h).await;
        if find_listed(&list, tid)["status"] == serde_json::json!("idle") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "thread {tid} never returned to Idle within {EVENT_WAIT:?}: {list}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

struct GatedByTitleProvider {
    title_seen: Arc<tokio::sync::Notify>,
    title_written: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl yi_agent_core::Provider for GatedByTitleProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            self.title_seen.notify_one();
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("修复登录报错".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        // 等到测试确认 `thread/titleChanged` 已到达才结束本轮。
        self.title_written.notified().await;
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("ok".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

struct MaterialCapturingProvider {
    materials: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl yi_agent_core::Provider for MaterialCapturingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::message::{ContentBlock, Role};
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            if let Some(user) = req.messages.iter().find(|m| m.role == Role::User) {
                let text = user
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                self.materials.lock().unwrap().push(text);
            }
            return Ok(Box::pin(futures::stream::iter(vec![
                yi_agent_core::provider::ProviderEvent::TextDelta("即时标题".into()),
                yi_agent_core::provider::ProviderEvent::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta("好的，我看下。".into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

struct TitleBlockingProvider {
    title_seen: Arc<tokio::sync::Notify>,
    release_title: Arc<tokio::sync::Notify>,
    title_returned: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl yi_agent_core::Provider for TitleBlockingProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        use yi_agent_core::provider::ProviderEvent as E;
        if req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS) {
            self.title_seen.notify_one();
            self.release_title.notified().await;
            self.title_returned.notify_one();
            return Ok(Box::pin(futures::stream::iter(vec![
                E::TextDelta("自动标题".into()),
                E::Stop {
                    reason: yi_agent_core::provider::StopReason::EndTurn,
                },
            ])));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            E::TextDelta("ok".into()),
            E::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

struct CountingTitleProvider {
    title_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl yi_agent_core::Provider for CountingTitleProvider {
    async fn call_stream(
        &self,
        req: yi_agent_core::provider::ProviderRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, yi_agent_core::provider::ProviderEvent>,
        yi_agent_core::provider::ProviderError,
    > {
        let is_title = req.system.as_deref() == Some(yi_agent_core::title::TITLE_INSTRUCTIONS);
        if is_title {
            self.title_calls.fetch_add(1, Ordering::SeqCst);
        }
        let text = if is_title { "即时标题" } else { "ok" };
        Ok(Box::pin(futures::stream::iter(vec![
            yi_agent_core::provider::ProviderEvent::TextDelta(text.into()),
            yi_agent_core::provider::ProviderEvent::Stop {
                reason: yi_agent_core::provider::StopReason::EndTurn,
            },
        ])))
    }
}

async fn read_until_method(h: &mut Harness, method: &str) -> serde_json::Value {
    for _ in 0..40 {
        let v = h.read_value().await;
        if v.get("method").and_then(|m| m.as_str()) == Some(method) {
            return v;
        }
    }
    panic!("expected a {method} notification");
}

fn pin_test_config(dir: &std::path::Path) -> RuntimeConfig {
    let mut c = test_config();
    c.workdir = dir.to_path_buf();
    c
}

async fn read_notification(h: &mut Harness, method: &str) -> serde_json::Value {
    h.read_matching(64, |v| {
        v.get("method").and_then(|m| m.as_str()) == Some(method)
    })
    .await
}

async fn anthropic_sse_server() -> wiremock::MockServer {
    use wiremock::matchers::{method as wm_method, path as wm_path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    Mock::given(wm_method("POST"))
        .and(wm_path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;
    server
}

async fn upsert_model(
    h: &mut Harness,
    id: u64,
    name: &str,
    provider: &str,
    model: &str,
) -> serde_json::Value {
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"model/upsert","params":{{"name":"{name}","provider":"{provider}","api_url":"https://{name}.example","model":"{model}","api_key":"key-{name}"}}}}"#
    ))
    .await;
    read_response(h, id).await
}

fn seed_capabilities(models_path: &std::path::Path, name: &str, supported: &[&str]) {
    use yi_agent_runtime::models::{
        ChannelCapability, ModelEntry, ModelProvider, ReasoningCapabilities, load_catalog_from,
        save_catalog_to,
    };
    let mut catalog = load_catalog_from(models_path);
    catalog.models.push(ModelEntry {
        name: name.to_string(),
        provider: ModelProvider::Openai,
        api_url: "https://seed.example".into(),
        model: "m".into(),
        api_key: "k".into(),
        api_style: Some("chat".into()),
        reasoning_effort: None,
        reasoning_capabilities: Some(ReasoningCapabilities {
            chat: Some(ChannelCapability {
                supported: supported.iter().map(|s| s.to_string()).collect(),
                probed_at: 1,
                error: None,
            }),
            ..Default::default()
        }),
        context_length: None,
        max_tokens: None,
        limits: None,
    });
    catalog.default_model = Some(name.to_string());
    save_catalog_to(models_path, &catalog).unwrap();
}

fn test_catalog() -> Arc<yi_agent_runtime::models::ModelCatalog> {
    Arc::new(model_catalog_entries(Some("A")))
}

fn fixed_watcher(
    catalog: Arc<yi_agent_runtime::models::ModelCatalog>,
) -> Arc<yi_agent_runtime::models::CatalogWatcher> {
    yi_agent_runtime::models::CatalogWatcher::from_catalog(
        std::path::PathBuf::new(),
        (*catalog).clone(),
    )
}

fn test_catalog_without_default() -> Arc<yi_agent_runtime::models::ModelCatalog> {
    Arc::new(model_catalog_entries(None))
}

fn model_catalog_entries(default_model: Option<&str>) -> yi_agent_runtime::models::ModelCatalog {
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
    ModelCatalog {
        models: vec![
            ModelEntry {
                name: "A".into(),
                provider: ModelProvider::Anthropic,
                api_url: "https://a.example".into(),
                model: "model-a".into(),
                api_key: "key-a".into(),
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                context_length: None,
                max_tokens: None,
                limits: None,
            },
            ModelEntry {
                name: "B".into(),
                provider: ModelProvider::Openai,
                api_url: "https://b.example".into(),
                model: "model-b".into(),
                api_key: "key-b".into(),
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                context_length: None,
                max_tokens: None,
                limits: None,
            },
        ],
        default_model: default_model.map(str::to_string),
        subagent_model: None,
        ..Default::default()
    }
}

// ---------- merged stdio + loopback ws (serve_stdio_with_relay) ----------

struct MergedHarness {
    client_w: tokio::io::DuplexStream,
    client_r: tokio::io::BufReader<tokio::io::DuplexStream>,
    addr: std::net::SocketAddr,
    token: String,
    #[allow(dead_code)]
    hub: Arc<crate::broadcast::Broadcaster>,
    /// 宿主实际使用的旁支桥接。断连用例必须断言「配额真的归还了」,而配额
    /// 只在管理器上可读,故这里留一个句柄。
    side_bridge: Arc<StdMutex<Option<Arc<crate::side_conversation::SideAppBridge>>>>,
    handle: tokio::task::JoinHandle<anyhow::Result<()>>,
    _index_dir: tempfile::TempDir,
    /// 隔离的 workdir（理由同 `Harness::_fallback_workdir`）。
    #[allow(dead_code)]
    _fallback_workdir: Option<tempfile::TempDir>,
}

impl MergedHarness {
    async fn new() -> Self {
        // 单测不起真中继。
        Self::new_with_relay(None).await
    }

    async fn new_with_relay(relay_url: Option<String>) -> Self {
        Self::new_with_relay_and_side(relay_url, live_bridge_factory()).await
    }

    /// 带旁支桥接工厂的变体:测试据此拿到宿主那一份桥接(配额断言用)。
    async fn new_with_side(side_factory: SideBridgeFactory) -> Self {
        Self::new_with_relay_and_side(None, side_factory).await
    }

    async fn new_with_relay_and_side(
        relay_url: Option<String>,
        side_factory: SideBridgeFactory,
    ) -> Self {
        let cfg = test_config();
        let (client_w, server_r) = tokio::io::duplex(64 * 1024);
        let (server_w, client_r) = tokio::io::duplex(64 * 1024);
        let index_dir = tempfile::TempDir::new().unwrap();
        // 与主构造器同样隔离 workdir（理由见 `with_config_and_scope`）。
        let fallback_workdir =
            if cfg.workdir == std::path::Path::new(crate::test_support::DEFAULT_TEST_WORKDIR) {
                Some(tempfile::TempDir::new().unwrap())
            } else {
                None
            };
        let mut cfg = cfg;
        if let Some(dir) = &fallback_workdir {
            cfg.workdir = dir.path().to_path_buf();
        }
        let workspaces = Arc::new(WorkspaceIndex::new(
            index_dir.path().join("workspaces.json"),
        ));
        let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
            index_dir.path().join("devices.json"),
        )));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // 旁支:活父表与桥接都从这里注入,桥接同时留在 Harness 上供配额断言。
        let harness_workdir = cfg.workdir.clone();
        let side_live_parents = Arc::new(crate::side_conversation::LiveSideParents::new());
        let side_slot: Arc<StdMutex<Option<Arc<crate::side_conversation::SideAppBridge>>>> =
            Arc::new(StdMutex::new(None));
        // stdin 侧本地客户端仍是生产 stdio 的 Admin。
        let handle = tokio::spawn(serve_scoped_with_loopback(
            server_r,
            server_w,
            cfg,
            PERMISSION_TIMEOUT,
            workspaces,
            Arc::clone(&pairing),
            Arc::clone(&hub),
            RuntimeAttachments {
                runtimes: Arc::new(StdMutex::new(HashMap::new())),
                thread_roots: Arc::new(StdMutex::new(HashMap::new())),
                models_path: PathBuf::new(),
                websearch_path: PathBuf::new(),
                settings_path: PathBuf::new(),
                // 这些用例不涉运行期设置：静态装配。
                live_settings: None,
                lead_gate: crate::feature_gates::constant(false),
                peer_inbox: crate::peer_messaging::PeerInbox::new(),
                peer_gate: crate::feature_gates::constant(false),
                peer_relay: None,
                persistent_gate: crate::feature_gates::constant(false),
                auto_resume_gate: crate::auto_resume_gate::constant(false),
                onboarding_preferences_path: PathBuf::new(),
                resident_dir: PathBuf::new(),
                // 空路径 = 不读真实 home；这些用例不查 skill。
                skills_home: PathBuf::new(),
                live_side_parents: Some(Arc::clone(&side_live_parents)),
                side_bridge: Some(build_recorded_bridge(
                    &side_slot,
                    &side_factory,
                    &hub,
                    &side_live_parents,
                    &harness_workdir,
                )),
                // 第二套 harness（`serve_scoped_with_loopback`）也要能跑 side
                // 测试：默认开，关掉的用例自行构造。
                side_gate: Arc::new(|| true),
                kanban_gate: Arc::new(|| false),
                // 本 harness 不跑 ChatGPT 订阅：开关恒关，管理器只指向隔离目录。
                chatgpt_subscription_oauth_gate: crate::feature_gates::constant(false),
                chatgpt_token_manager: yi_agent_runtime::chatgpt_oauth::shared_token_manager(
                    index_dir.path(),
                ),
                theme,
                // 测试注入:同上,不拉起真实 daemon。
                lead_inbox: crate::lead::LeadInbox::new(),
                lead_action_inbox: crate::lead::LeadActionInbox::new(),
                kanban_wake_override: None,
            },
            build_test_agent,
            Scope::Admin,
            Some(listener),
            relay_url,
        ));
        // 手机侧凭据:与主循环**共享**的 `pairing` 取一枚(按名字幂等),故 ws 前端认得。
        let token = pairing.seed_local_device("relay-bridge");
        Self {
            client_w,
            client_r: tokio::io::BufReader::new(client_r),
            addr,
            token,
            hub,
            side_bridge: side_slot,
            handle,
            _index_dir: index_dir,
            _fallback_workdir: fallback_workdir,
        }
    }

    /// 宿主那一份桥接。
    fn side_bridge(&self) -> Arc<crate::side_conversation::SideAppBridge> {
        self.side_bridge
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .expect("the harness always builds a side bridge")
    }

    async fn send(&mut self, line: &str) {
        use tokio::io::AsyncWriteExt;
        self.client_w.write_all(line.as_bytes()).await.unwrap();
        self.client_w.write_all(b"\n").await.unwrap();
        self.client_w.flush().await.unwrap();
    }

    async fn read_value(&mut self) -> serde_json::Value {
        use tokio::io::AsyncBufReadExt;
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, self.client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for a message")
            .expect("read_line failed");
        assert!(n > 0, "unexpected EOF while waiting for a message");
        serde_json::from_str(buf.trim()).expect("server wrote invalid JSON")
    }

    async fn shutdown(self) {
        let MergedHarness {
            client_w, handle, ..
        } = self;
        drop(client_w);
        let res = tokio::time::timeout(EVENT_WAIT, handle)
            .await
            .expect("server must shut down within the timeout")
            .expect("server task must not panic");
        assert!(
            res.is_ok(),
            "merged server should return Ok on stdio EOF: {res:?}"
        );
    }

    async fn connect_ws(
        &self,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let uri: axum::http::Uri = format!("ws://{}/ws", self.addr).parse().unwrap();
        let request = tokio_tungstenite::tungstenite::ClientRequestBuilder::new(uri)
            .with_header("Authorization", format!("Bearer {}", self.token))
            .into_client_request()
            .unwrap();
        let (ws, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("ws client must authenticate with the seeded token");
        ws
    }
}

async fn ws_send_json<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>, line: &str)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::SinkExt as _;
    ws.send(tokio_tungstenite::tungstenite::Message::Text(line.into()))
        .await
        .unwrap();
}

async fn ws_recv_json<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>) -> serde_json::Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let msg = tokio::time::timeout(EVENT_WAIT, ws.next())
        .await
        .expect("timed out waiting for a ws frame")
        .expect("ws stream ended before a frame arrived")
        .expect("ws transport error");
    serde_json::from_str(msg.to_text().expect("server sent a non-text frame"))
        .expect("server sent invalid JSON")
}

async fn ws_read_response<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    want: u64,
) -> serde_json::Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for _ in 0..16 {
        let v = ws_recv_json(ws).await;
        if v.get("id") == Some(&serde_json::json!(want)) {
            return v;
        }
    }
    panic!("no ws response with id {want}");
}

async fn ws_await_notification<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    method: &str,
) -> serde_json::Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for _ in 0..16 {
        let v = ws_recv_json(ws).await;
        if v.get("method").and_then(|m| m.as_str()) == Some(method) {
            return v;
        }
    }
    panic!("no ws notification `{method}`");
}

fn recording_roots_factory(
    seen: Arc<std::sync::Mutex<Vec<Vec<PathBuf>>>>,
) -> impl Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<BuiltAgent>
+ Send
+ Sync
+ 'static {
    move |session, cwd, mode, ctx| {
        seen.lock().unwrap().push(ctx.extra_roots.clone());
        build_test_agent(session, cwd, mode, ctx)
    }
}

fn read_meta(cwd: &Path, tid: &str) -> serde_json::Value {
    let path = cwd
        .join(".yi-agent")
        .join("threads")
        .join(format!("{tid}.meta.json"));
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap()
}

// ---------------------------------------------------------------------------
// 跨端未读状态同步（设计见 docs/superpowers/specs/2026-10-25-unread-read-state-sync-design.md）
// ---------------------------------------------------------------------------

fn watermark_of(list: &serde_json::Value, thread_id: &str, field: &str) -> u64 {
    find_listed(list, thread_id)[field]
        .as_u64()
        .unwrap_or_else(|| panic!("{field} must be present on {thread_id}: {list}"))
}

#[test]
#[ignore]
#[cfg(unix)]
fn child_holds_thread_lock() {
    use std::io::Write;
    let path = std::path::PathBuf::from(std::env::var("YI_LOCK_PATH").unwrap());
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .unwrap();
    let rc = unsafe {
        libc::flock(
            std::os::unix::io::AsRawFd::as_raw_fd(&file),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    };
    assert_eq!(rc, 0, "子进程必须能拿到锁");
    println!("LOCK_HELD");
    std::io::stdout().flush().unwrap();
    // 持锁直到被父进程 kill。
    std::thread::sleep(std::time::Duration::from_secs(30));
}

/// 只认 `p1` 的替身解析:测试用它把「打开旁支」从真实项目目录里摘出来。
///
/// `gate` 不是装饰:它让 `resolve` 卡在屏障上,于是「主循环有没有被堵住」变成
/// 可断言的事实,而不是靠计时猜测。
pub(crate) struct StubSideResolver {
    pub(crate) gate: Option<Arc<tokio::sync::Barrier>>,
}

impl crate::side_conversation::SideParentResolver for StubSideResolver {
    fn resolve<'a>(
        &'a self,
        parent: &'a str,
    ) -> futures::future::BoxFuture<
        'a,
        yi_agent_runtime::side_conversation::SideResult<
            yi_agent_runtime::side_conversation::EffectiveSideSource,
        >,
    > {
        Box::pin(async move {
            if let Some(gate) = &self.gate {
                gate.wait().await;
            }
            Err(yi_agent_runtime::side_conversation::SideError::new(
                yi_agent_runtime::side_conversation::SideErrorReason::UnknownThread,
                format!("stub 不解析 {parent}"),
            ))
        })
    }
}

/// 只认本进程活父表的解析器:垂直集成用。
///
/// 生产路径是 [`crate::side_conversation::WorkspaceResolver`]:先查活父表,查不到
/// 再冷读磁盘。这里去掉冷读,理由是测试里那些父会话只存在于内存(host 的
/// `thread/start` 建的是临时目录里的 thread,断言的是「未落盘的进度也能进快照」)。
///
/// 活父表**必须**是宿主注入的那一份:自造一份就只是又一个替身,
/// 「父每轮收尾后重发布」这条链路根本没被覆盖。
pub(crate) struct LiveParentResolver {
    pub(crate) live: Arc<crate::side_conversation::LiveSideParents>,
}

impl crate::side_conversation::SideParentResolver for LiveParentResolver {
    fn resolve<'a>(
        &'a self,
        parent: &'a str,
    ) -> futures::future::BoxFuture<
        'a,
        yi_agent_runtime::side_conversation::SideResult<
            yi_agent_runtime::side_conversation::EffectiveSideSource,
        >,
    > {
        Box::pin(async move {
            let publisher = self.live.get(parent).ok_or_else(|| {
                yi_agent_runtime::side_conversation::SideError::new(
                    yi_agent_runtime::side_conversation::SideErrorReason::ParentNotStarted,
                    format!("父会话 {parent} 不在本进程驱动中"),
                )
            })?;
            publisher.snapshot().await
        })
    }
}

/// 用给定的 resolver 造一份桥接,并把它挂在**主循环那个** hub 上。
///
/// 两次调用必须传同一个 `hub` 与同一个 `live`:定向通知靠 `hub.reply` 寻址,
/// 自造 hub 的通知谁都收不到;活父表同理——resolver 读的表必须与
/// `LiveParentSource` 写入的是同一张。
pub(crate) fn test_side_bridge(
    hub: &Arc<crate::broadcast::Broadcaster>,
    live: &Arc<crate::side_conversation::LiveSideParents>,
    resolver: Arc<dyn crate::side_conversation::SideParentResolver>,
    workdir: &Path,
) -> Arc<crate::side_conversation::SideAppBridge> {
    crate::side_conversation::SideAppBridge::new(
        Arc::clone(hub),
        Arc::clone(live),
        crate::side_conversation::ParentResolver::new(resolver),
        Arc::new(crate::thread_store::ThreadStore::new(workdir)),
    )
}

/// 替身桥接:解析一律 `unknown_thread`,于是 `side/open` 不碰真实项目目录。
pub(crate) fn stub_side_bridge(
    hub: &Arc<crate::broadcast::Broadcaster>,
    live: &Arc<crate::side_conversation::LiveSideParents>,
    workdir: &Path,
    gate: Option<Arc<tokio::sync::Barrier>>,
) -> Arc<crate::side_conversation::SideAppBridge> {
    test_side_bridge(hub, live, Arc::new(StubSideResolver { gate }), workdir)
}

/// 活父桥接:解析只认宿主自己发布的那份快照。
pub(crate) fn live_parent_side_bridge(
    hub: &Arc<crate::broadcast::Broadcaster>,
    live: &Arc<crate::side_conversation::LiveSideParents>,
    workdir: &Path,
) -> Arc<crate::side_conversation::SideAppBridge> {
    test_side_bridge(
        hub,
        live,
        Arc::new(LiveParentResolver {
            live: Arc::clone(live),
        }),
        workdir,
    )
}

/// 一个按父 id 固定返回来源的解析器:冷父用例用它证明「解析器被问了、来源被
/// 用上了」,而不依赖真实 `ThreadStore` / provider 配置。
///
/// 真正的冷读路径(`spawn_blocking` + `load_for_activation`)由
/// `side_conversation::source::tests` 直接钉住——那里能造出真实 meta 与历史。
pub(crate) struct FixedSideResolver {
    pub(crate) source: Arc<
        dyn Fn() -> yi_agent_runtime::side_conversation::SideResult<
                yi_agent_runtime::side_conversation::EffectiveSideSource,
            > + Send
            + Sync,
    >,
    /// 记录被问到的父 id。开旁支是一句模型调用,不能靠时序猜「到底问没问」。
    pub(crate) asked: Arc<StdMutex<Vec<String>>>,
}

impl crate::side_conversation::SideParentResolver for FixedSideResolver {
    fn resolve<'a>(
        &'a self,
        parent: &'a str,
    ) -> futures::future::BoxFuture<
        'a,
        yi_agent_runtime::side_conversation::SideResult<
            yi_agent_runtime::side_conversation::EffectiveSideSource,
        >,
    > {
        Box::pin(async move {
            self.asked
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(parent.to_string());
            (self.source)()
        })
    }
}

#[cfg(test)]
mod assembly;
#[cfg(test)]
mod auto_resume;
mod compact_blocking;
#[cfg(test)]
mod context_read;
#[cfg(test)]
mod fs;
#[cfg(test)]
mod image;
#[cfg(unix)]
mod kanban;
#[cfg(test)]
mod lead;
#[cfg(test)]
#[cfg(test)]
pub(crate) mod model_settings;
#[cfg(test)]
mod peer_messaging;
#[cfg(test)]
mod persistent_mode;
#[cfg(test)]
mod process;
#[cfg(test)]
mod reliability;
mod runtime_settings;
#[cfg(test)]
mod side;
#[cfg(test)]
mod thread_index;
#[cfg(test)]
mod thread_lifecycle;
#[cfg(test)]
mod title;
#[cfg(test)]
mod transport;
#[cfg(test)]
mod turn;

// ---------------------------------------------------------------------------
// 重启自动续跑能力位（Task 4）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod auto_resume_capability {
    use super::*;

    async fn initialize_capability(h: &mut Harness) -> serde_json::Value {
        h.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .await;
        let resp = h
            .read_matching(64, |v| v.get("id") == Some(&json!(1)))
            .await;
        resp["result"]["capabilities"]["auto_resume_on_restart"].clone()
    }

    #[tokio::test]
    async fn initialize_capability_reflects_gate_and_live_flip() {
        let mut off = Harness::new();
        assert_eq!(
            initialize_capability(&mut off).await,
            json!(false),
            "auto_resume_on_restart must be false by default"
        );
        off.shutdown().await;

        let mut on = Harness::with_auto_resume_flag(true).await;
        assert_eq!(
            initialize_capability(&mut on).await,
            json!(true),
            "auto_resume_on_restart must reflect the gate passed at construction"
        );
        on.shutdown().await;

        let switch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate: crate::auto_resume_gate::AutoResumeGate = {
            let switch = Arc::clone(&switch);
            Arc::new(move || switch.load(std::sync::atomic::Ordering::SeqCst))
        };
        let mut live = Harness::with_auto_resume_gate(gate).await;
        assert_eq!(initialize_capability(&mut live).await, json!(false));
        switch.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(initialize_capability(&mut live).await, json!(true));
        live.shutdown().await;
    }
}
