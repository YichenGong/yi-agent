//! Worker launch: turn a [`WorkerStart`] request into a running worker thread.
//!
//! Split out of `DaemonAgentWorkerFactory::start_with_provider_turn_gate` so the
//! two halves can be read (and tested) on their own: [`resolve_worker_plan`] is
//! pure, synchronous preparation with no thread and no runtime; [`spawn_worker_thread`]
//! takes that finished plan and owns the thread + event pump.

use futures::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use yi_agent_core::ProviderTurnGate;
use yi_agent_core::live_settings::SharedSettingsSource;
use yi_agent_core::subagent::task::ChildWriteMode;
use yi_agent_core::subagent::trace::TraceAggregator;
use yi_agent_core::subagent::worker::{
    WorkerError, WorkerHandle, WorkerMailboxItem, WorkerStart, WorkerWorkspace,
};
use yi_agent_core::{Agent, AgentConfig, AgentEvent, Provider, Tool, ToolRegistry};

use crate::{
    CallerContext, DaemonAgentWorkerFactory, DaemonCancelAgentTool, DaemonInspectAgentTool,
    DaemonSendMessageTool, DaemonSpawnAgentTool, DaemonWaitAgentTool, DaemonWorkspaceService,
    UNKNOWN_TOOL_NAME, WorkerWorkspaceService as _, outer_provider_retry_delay,
    provider_retry_label, resolve_effective_sandbox, retry_jitter_millis,
    run_worker_guarding_panics, trace_tool_call_summary, trace_tool_result_summary,
    truncate_provider_error,
};
use yi_agent_core::subagent::worker::StopWitness;

/// Tag carried by a watchdog wind-down interjection. The worker tags it so a
/// notice that was never folded into the transcript can be recognised and
/// carried into the next turn instead of being dropped.
const WIND_DOWN_TAG: &str = "watchdog_wind_down";

/// Everything the synchronous half resolves, handed to the thread half.
///
/// Nothing here starts a thread or touches a runtime, which is what makes
/// [`resolve_worker_plan`] unit-testable: the sandbox clamp and the missing
/// workspace rejection are decided here, not inside a spawned closure.
pub(crate) struct WorkerLaunchPlan {
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) config: AgentConfig,
    pub(crate) workspace: WorkerWorkspace,
    pub(crate) workspace_mode: ChildWriteMode,
    pub(crate) effective_sandbox: yi_agent_tools::SandboxMode,
    pub(crate) worker_tools: Arc<ToolRegistry>,
    pub(crate) runtime_socket: std::path::PathBuf,
    pub(crate) cancellation: tokio_util::sync::CancellationToken,
    pub(crate) objective: String,
    pub(crate) initial_user_messages: Vec<yi_agent_core::subagent::worker::WorkerMessage>,
    pub(crate) fork_messages: Option<Vec<yi_agent_core::Message>>,
    pub(crate) worker_caller: CallerContext,
    pub(crate) workspace_service: Option<Arc<DaemonWorkspaceService>>,
    pub(crate) workspace_for_delivery: WorkerWorkspace,
    pub(crate) live_settings: Option<SharedSettingsSource>,
    pub(crate) root_session_id: yi_agent_core::subagent::task::RootSessionId,
    pub(crate) task_id: yi_agent_core::subagent::task::TaskId,
    pub(crate) message_capability: String,
    /// How often a long in-flight tool call refreshes the watchdog clock.
    pub(crate) tool_heartbeat_interval: Duration,
}

/// The pure preparation half of a worker launch.
pub(crate) fn resolve_worker_plan(
    factory: &DaemonAgentWorkerFactory,
    request: WorkerStart,
) -> Result<WorkerLaunchPlan, WorkerError> {
    // 装了刷新器就用「当前清单」重建出的派生件；否则用 `new()` 传入的静态字段。
    // The role is a lightweight model router: it picks which `WorkerParts`
    // (and so which model) this task runs on, and nothing else. A role with no
    // usable catalog entry falls back to the generic parts.
    let refreshed = factory
        .refresh
        .as_ref()
        .and_then(|refresh| refresh.parts(request.subagent_role));
    // Backfill the model this task actually resolved before execution starts,
    // so every list/card read sees it immediately. Display metadata only: a
    // write failure must never block the task.
    if let (Some(recorder), Some(parts)) = (&factory.task_model_recorder, refreshed.as_ref())
        && let Err(error) = recorder.record(&request.task_id, &parts.display_model)
    {
        tracing::warn!(
            %error,
            task = %request.task_id,
            model = %parts.display_model,
            "could not record the resolved worker model on the task; continuing"
        );
    }
    let provider = refreshed
        .as_ref()
        .map(|parts| Arc::clone(&parts.provider))
        .unwrap_or_else(|| Arc::clone(&factory.provider));
    let Some(workspace) = request.workspace.clone() else {
        return Err(WorkerError::Startup(
            "worker workspace assignment is required".into(),
        ));
    };
    let workspace_mode = request.workspace_mode;
    let base_sandbox = refreshed
        .as_ref()
        .map_or(factory.sandbox, |parts| parts.sandbox);
    let effective_sandbox = match workspace_mode {
        ChildWriteMode::Coding => {
            resolve_effective_sandbox(base_sandbox, request.inherited_sandbox)
        }
        ChildWriteMode::ReadOnly => yi_agent_tools::SandboxMode::ReadOnly,
    };
    // `request.extra_roots` is not `Copy` and `request` is partially moved
    // further down (`objective`, `initial_user_messages`, `fork_messages`),
    // so take the root set before those moves.
    let extra_roots = request.extra_roots.clone();
    let worker_tools = Arc::new(match refreshed.as_ref() {
        Some(parts) => factory.worker_tool_registry_with_base(
            &workspace,
            workspace_mode,
            request.inherited_sandbox,
            extra_roots.clone(),
            Arc::clone(&parts.tools),
        ),
        None => factory.worker_tool_registry(
            &workspace,
            workspace_mode,
            request.inherited_sandbox,
            extra_roots.clone(),
        ),
    });
    let mut config = refreshed
        .as_ref()
        .map(|parts| parts.config.clone())
        .unwrap_or_else(|| factory.config.clone());
    // 未装刷新器时才走静态取值：有刷新器时 `parts.config.model` 已是当前
    // 清单解析出的模型，不能被静态配置覆盖回去。
    if refreshed.is_none() {
        config.model = factory.worker_config_model(&request.model);
    }
    if let Some(catalog) = &factory.catalog
        && let Some(prompt) = catalog.current_system_prompt()
    {
        config.system_prompt = Some(prompt);
    }
    let runtime_socket = factory.runtime_socket.clone();
    let cancellation = request.cancellation.clone();
    let objective = request.objective;
    let initial_user_messages = request.initial_user_messages;
    // The caller's transcript to seed the worker's session with, when the
    // caller asked for a fork. Moved into the spawned thread below.
    let fork_messages = request.fork_messages;
    // The worker's own live transcript, handed to its delegation tools just
    // before the runtime starts so a child forking *this* worker reads the
    // worker's real conversation.
    let worker_caller = CallerContext::unbound();
    let workspace_service = factory.workspace_service.clone();
    let workspace_for_delivery = workspace.clone();
    // Built once per worker: the source holds the shared settings `Arc` and
    // the frozen fixed-source table, so the worker adopts a save at its next
    // safe point. The composer is the one that rendered this worker's static
    // prompt, keeping the stable context byte-identical across a refresh.
    let live_settings = match (&factory.live_settings, refreshed.as_ref()) {
        (Some(binding), Some(parts)) => Some(binding.agent_source(
            yi_agent_runtime::live_settings::binding::AgentSettingsContext {
                model_context_length: parts.model_context_length,
                prompt: Arc::clone(&parts.composer),
            },
        )),
        (Some(binding), None) => factory.live_static.as_ref().map(|(composer, length)| {
            binding.agent_source(
                yi_agent_runtime::live_settings::binding::AgentSettingsContext {
                    model_context_length: *length,
                    prompt: Arc::clone(composer),
                },
            )
        }),
        (None, _) => None,
    };

    Ok(WorkerLaunchPlan {
        provider,
        config,
        workspace: workspace_for_delivery.clone(),
        workspace_mode,
        effective_sandbox,
        worker_tools,
        runtime_socket,
        cancellation,
        objective,
        initial_user_messages,
        fork_messages,
        worker_caller,
        workspace_service,
        workspace_for_delivery,
        live_settings,
        root_session_id: request.root_session_id,
        task_id: request.task_id,
        message_capability: request.message_capability,
        tool_heartbeat_interval: factory.tool_heartbeat_interval,
    })
}

/// The thread half: build the handle, serve the worker's own events, and join.
pub(crate) fn spawn_worker_thread(
    plan: WorkerLaunchPlan,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
) -> Result<WorkerHandle, WorkerError> {
    let WorkerLaunchPlan {
        provider,
        config,
        workspace,
        workspace_mode,
        effective_sandbox,
        worker_tools,
        runtime_socket,
        cancellation,
        objective,
        initial_user_messages,
        fork_messages,
        worker_caller,
        workspace_service,
        workspace_for_delivery,
        live_settings,
        root_session_id,
        task_id,
        message_capability,
        tool_heartbeat_interval,
    } = plan;

    if objective.trim().is_empty() {
        return Err(WorkerError::Startup("worker objective is required".into()));
    }
    // The stop proof comes from an observer that joins the real thread,
    // never from the worker's own terminal report. A worker may report
    // `Completed` while its thread, provider stream, and tool children are
    // still alive; only the join returning proves the execution is over.
    let (stop_witness, stop_confirmation) = StopWitness::pair();
    let handle = WorkerHandle::new(cancellation.clone()).with_confirmation(stop_confirmation);
    for message in initial_user_messages {
        handle.deliver_worker_message(message);
    }
    let reporter = handle.clone();
    let mut mailbox = handle.subscribe_messages();
    let mut pause = handle.subscribe_pause();
    let mut worker_tools = (*worker_tools).clone();
    // A worker is a short-lived child of the daemon that admitted it, so
    // nothing can replace that daemon underneath it: a fixed binding keeps
    // today's behaviour -- one frozen socket and root for the worker's life.
    let worker_binding = crate::binding::RuntimeBinding::fixed(crate::binding::RuntimeHandle {
        socket_path: runtime_socket.clone(),
        workspace_root: workspace.path.clone(),
        session_id: root_session_id.to_string(),
        task_id: task_id.to_string(),
        capability: message_capability.clone(),
    });
    let worker_root = crate::thread_root::ThreadRoot::from_handle(
        Arc::clone(&worker_binding),
        crate::AttachedRoot {
            session_id: root_session_id.to_string(),
            task_id: task_id.to_string(),
            capability: message_capability.clone(),
            workspace: workspace.clone(),
        },
    );
    for tool in [
        Arc::new(DaemonSpawnAgentTool {
            root: Arc::clone(&worker_root),
            dialect: crate::delegation_tools::DelegationDialect::worker(effective_sandbox),
            // Bound to the worker's own live session below, once the
            // Agent (and any forked session) exists.
            caller: worker_caller.clone(),
        }) as Arc<dyn Tool>,
        Arc::new(DaemonSendMessageTool {
            root: Arc::clone(&worker_root),
            dialect: crate::delegation_tools::DelegationDialect::worker(effective_sandbox),
        }),
        Arc::new(DaemonWaitAgentTool {
            root: Arc::clone(&worker_root),
        }),
        Arc::new(DaemonInspectAgentTool {
            root: Arc::clone(&worker_root),
        }),
        Arc::new(DaemonCancelAgentTool {
            root: Arc::clone(&worker_root),
        }),
    ] {
        worker_tools.register(tool);
    }
    let worker_tools = Arc::new(worker_tools);
    let worker_thread = std::thread::Builder::new()
    .name("yi-agent-subagent-worker".into())
    .spawn(move || {
        // The panic fallback needs its own handle: the body below moves
        // `reporter` into the closures the event loop builds.
        let panic_reporter = reporter.clone();
        run_worker_guarding_panics(panic_reporter, move || {
        let Ok(runtime) = tokio::runtime::Runtime::new() else {
            reporter.report_failure("could not initialize subagent runtime");
            return;
        };
        runtime.block_on(async move {
            let mut agent = Agent::new(provider, worker_tools, config);
            if let Some(fork) = fork_messages {
                agent = agent.with_session(yi_agent_core::Session::from_messages(fork));
            }
            // Reattach after construction: `Agent::new` starts with no
            // source, and a worker without one would run forever on the
            // values this daemon was started with.
            agent = yi_agent_runtime::bootstrap::attach_live_source(
                agent,
                live_settings.clone(),
            );
            // Ordering matters: bind *after* `with_session`, or the
            // tool handle would point at the replaced session Arc.
            worker_caller.bind(agent.session_handle());
            if let Some(gate) = provider_turn_gate {
                agent = agent.with_provider_turn_gate(gate);
            }
            let mut aggregator = TraceAggregator::new();
            // Tool call names, kept so a result can be labelled
            // even though the result event carries only the id.
            let mut trace_tool_results: HashMap<String, String> = HashMap::new();
            // Releases buffered text and then states why the child
            // stopped, so the trace ends with the child's own last
            // words followed by the reason. Callers run this before
            // the terminal `reporter.report_*` for that ordering.
            let end_trace = |aggregator: &mut TraceAggregator, note: &str| {
                let mut facts = aggregator.flush(Instant::now());
                facts.extend(aggregator.push_state_note(note, Instant::now()));
                for fact in facts {
                    reporter.report_trace(fact);
                }
            };
            let mut prompt = objective;
            let mut provider_retries = 0;
            let mut requested_delivery_commit = false;
            let mut retrying_provider = false;
            // One-shot watchdog notice that could not be folded into a live
            // run (no inbox, inbox full, or returned unconsumed when the turn
            // was interrupted). Declared OUTSIDE `'run` on purpose: an outer
            // provider retry restarts `'run`, while a direct message owns
            // `message_prompt`, and neither may drop or overwrite a notice the
            // watchdog will not send again. Cleared on a forwarded cancel or
            // pause: an advisory notice must never resurrect a terminal run.
            let mut pending_wind_down: Option<String> = None;
            'run: loop {
                // A fresh turn (not a session-replay retry) carries any pending
                // wind-down into its prompt so the model always sees it. A
                // forwarded cancel or pause cleared the slot, so a terminal
                // run can never be resurrected by an advisory notice.
                if !retrying_provider
                    && let Some(notice) = pending_wind_down.take()
                {
                    prompt = merge_wind_down_prompt(&prompt, &notice);
                }
                let stream = match if retrying_provider {
                    agent.retry_current_session().await
                } else {
                    agent.run(prompt.clone()).await
                } {
                    Ok(stream) => stream,
                    Err(error) => {
                        end_trace(&mut aggregator, &format!("failed: {error}"));
                        reporter.report_failure(error.to_string());
                        return;
                    }
                };
                let agent_cancellation = agent.cancel_token();
                // Each `run()` installs a fresh inbox for that pass, so the
                // handle must be captured per pass too: a handle from an
                // earlier run would feed a dead inbox.
                let inbox = agent.inbox_handle();
                // A pending wind-down survives a session-replay retry: the
                // merge above is skipped on purpose, because
                // `retry_current_session` never takes `prompt`. Without this
                // flush the notice would sit unread for the whole retried
                // session, so hand it to the fresh inbox now. On a fresh turn
                // the merge already consumed the slot, making this a no-op.
                if let Some(notice) = pending_wind_down.take()
                    && let Err(kept) = interject_wind_down(inbox.as_ref(), &notice)
                {
                    pending_wind_down = Some(kept);
                }
                let mut stream = Box::pin(stream);
                let mut cancellation_forwarded = false;
                let mut pause_forwarded = false;
                let mut message_prompt = None;
                let mut assistant_report = String::new();
                trace_tool_results.clear();
                // Created per stream pass: `'run` restarts after a provider
                // retry or a follow-up prompt, and each pass begins with no
                // tool in flight.
                let mut tool_heartbeat = tokio::time::interval(tool_heartbeat_interval);
                tool_heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // `interval` fires immediately on its first tick. Consume it so
                // the first heartbeat lands one full interval after a tool
                // actually starts.
                tool_heartbeat.tick().await;
                loop {
                    // A silent stretch must still release buffered
                    // text, so the window is checked every pass.
                    for fact in aggregator.due(Instant::now()) {
                        reporter.report_trace(fact);
                    }
                    tokio::select! {
                        message = mailbox.recv(), if message_prompt.is_none() => {
                            let Some(item) = message else {
                                end_trace(
                                    &mut aggregator,
                                    "failed: worker mailbox closed",
                                );
                                reporter.report_failure("worker mailbox closed");
                                break 'run;
                            };
                            match item {
                                WorkerMailboxItem::DirectMessage(message) => {
                                    // Agent cancellation rolls back an incomplete tool turn.
                                    // The next run keeps the session and adds this message.
                                    message_prompt = Some(format!(
                                        "Direct task message received. Incorporate it before continuing:\n{}",
                                        message.body,
                                    ));
                                    // The message is now bound to the next prompt. Report this
                                    // checkpoint so the daemon can durably prevent replay.
                                    reporter.report_message_consumed(message.id);
                                    agent_cancellation.cancel();
                                }
                                WorkerMailboxItem::WindDown {
                                    remaining_secs: _,
                                    message,
                                } => {
                                    // A wind-down is advisory. It must NOT cancel the
                                    // turn: a running tool (`cargo test`, `git commit`)
                                    // is exactly the work the notice asks the agent to
                                    // finish. Interjecting lets the running turn fold it
                                    // in at its next model step; anything that cannot be
                                    // interjected now goes to `pending_wind_down`, never
                                    // `message_prompt`: a direct message owns that slot,
                                    // and an outer provider retry resets it. A run that
                                    // is already being cancelled or paused is terminal,
                                    // so the notice is dropped instead of kept.
                                    keep_wind_down_unless_terminal(
                                        &mut pending_wind_down,
                                        interject_wind_down(inbox.as_ref(), &message).err(),
                                        cancellation_forwarded,
                                        pause_forwarded,
                                    );
                                }
                            }
                        },
                        _ = cancellation.cancelled(), if !cancellation_forwarded => {
                            agent_cancellation.cancel();
                            cancellation_forwarded = true;
                            // A cancelled run is terminal: an advisory notice
                            // must not restart it.
                            pending_wind_down = None;
                        },
                        _ = pause.requested(), if !pause_forwarded => {
                            agent_cancellation.cancel();
                            pause_forwarded = true;
                            pending_wind_down = None;
                        },
                        // Armed only while a tool is outstanding: a long
                        // healthy call must refresh the idle clock, but
                        // generated text and streamed stdout alone never may.
                        _ = tool_heartbeat.tick(), if !trace_tool_results.is_empty() => {
                            reporter.report_meaningful_progress();
                        },
                        event = stream.next() => match event {
                            Some(AgentEvent::Usage { usage, .. }) => {
                                // 四个分项全带上：worker 是子任务的用量源头，
                                // 只报 input+output 会让 cache read 在这一层就丢失。
                                // `cache_*` 是 Option：老 provider 不回该字段。
                                reporter.report_provider_usage(
                                    u64::from(usage.input_tokens),
                                    u64::from(usage.output_tokens),
                                    u64::from(
                                        usage.cache_creation_input_tokens.unwrap_or(0),
                                    ),
                                    u64::from(
                                        usage.cache_read_input_tokens.unwrap_or(0),
                                    ),
                                );
                            }
                            Some(AgentEvent::AssistantText(text)) => {
                                assistant_report.push_str(&text);
                                for fact in aggregator.push_text(&text, Instant::now()) {
                                    reporter.report_trace(fact);
                                }
                            }
                            Some(AgentEvent::ToolRetry { .. }) => {
                                reporter.report_tool_retry();
                            }
                            Some(AgentEvent::ProviderRetry { cause, .. }) => {
                                // An inner-loop backoff carries no error text,
                                // so the label is the root-cause hint: without
                                // it the persisted retry count has no story.
                                reporter.report_provider_retry(Some(
                                    provider_retry_label(cause).to_string(),
                                ));
                            }
                            Some(AgentEvent::ToolResult { id, result }) => {
                                // Recorded before the success-only
                                // watchdog signal below, so a failed
                                // result still reaches the trace.
                                let name = trace_tool_results
                                    .remove(&id)
                                    .unwrap_or_else(|| UNKNOWN_TOOL_NAME.to_string());
                                let facts = aggregator.push_tool_result(
                                    &name,
                                    result.is_error,
                                    &trace_tool_result_summary(&result),
                                    Instant::now(),
                                );
                                for fact in facts {
                                    reporter.report_trace(fact);
                                }
                                if !result.is_error {
                                    // A successful tool result is external, durable progress;
                                    // generated text and streamed stdout are intentionally excluded.
                                    reporter.report_meaningful_progress();
                                }
                            }
                            done @ (Some(AgentEvent::Done { .. }) | None) => {
                                // `None` is the stream ending, which is
                                // never a turn-budget stop; only an
                                // explicit MaxTurns done is.
                                let done_reason = match &done {
                                    Some(AgentEvent::Done { reason }) => Some(reason),
                                    _ => None,
                                };
                                if pause_forwarded {
                                    end_trace(&mut aggregator, "paused");
                                    reporter.report_paused();
                                    break 'run;
                                }
                                // A cancellation we forwarded (worker stop or
                                // hard watchdog timeout) is terminal: never
                                // take `message_prompt` or a pending wind-down
                                // into another run after it.
                                if cancellation_forwarded {
                                    end_trace(&mut aggregator, "cancelled");
                                    reporter.report_cancelled();
                                    break 'run;
                                }
                                if matches!(
                                    done_reason,
                                    Some(yi_agent_core::agent::DoneReason::MaxTurns)
                                ) {
                                    // The loop was cut off at its turn
                                    // ceiling. Never dress the truncated
                                    // transcript up as a finished report.
                                    if workspace_mode == ChildWriteMode::Coding {
                                        match workspace_service.as_ref() {
                                            Some(service)
                                                if service
                                                    .inspect_delivery(&workspace_for_delivery)
                                                    .is_ok() =>
                                            {
                                                // Real work landed; the
                                                // delivery is the result.
                                                end_trace(&mut aggregator, "completed");
                                                reporter
                                                    .report_completed_without_delivery();
                                                break 'run;
                                            }
                                            _ => {}
                                        }
                                    }
                                    end_trace(&mut aggregator, "budget_exhausted");
                                    reporter.report_budget_exhausted(
                                        assistant_report.trim(),
                                    );
                                    break 'run;
                                }
                                if let Some(next_prompt) = message_prompt.take() {
                                    prompt = next_prompt;
                                    retrying_provider = false;
                                    assistant_report.clear();
                                    continue 'run;
                                }
                                if workspace_mode == ChildWriteMode::Coding {
                                    if let Some(service) = workspace_service.as_ref() {
                                        match service.inspect_delivery(&workspace_for_delivery) {
                                            Ok(delivery) => {
                                                end_trace(&mut aggregator, "completed");
                                                reporter.report_delivery(delivery)
                                            }
                                            Err(error)
                                                if !requested_delivery_commit
                                                    && error.is_dirty_delivery() =>
                                            {
                                                requested_delivery_commit = true;
                                                prompt = "Your worktree contains uncommitted changes, so the delivery cannot be reviewed. Run `git status --porcelain`, then stage every intended change with `git add` and create a commit with `git commit -m` in your assigned worktree. Do not only describe the commands; execute them. After committing, verify `git status --porcelain` is empty.".into();
                                                retrying_provider = false;
                                                assistant_report.clear();
                                                continue 'run;
                                            }
                                            Err(error)
                                                if !assistant_report.trim().is_empty()
                                                    && error.is_empty_delivery() =>
                                            {
                                                end_trace(&mut aggregator, "completed");
                                                reporter.report_completed(assistant_report.trim())
                                            }
                                            Err(error) => {
                                                end_trace(
                                                    &mut aggregator,
                                                    &format!("failed: {error}"),
                                                );
                                                reporter.report_failure(error.to_string())
                                            }
                                        }
                                    } else {
                                        end_trace(&mut aggregator, "completed");
                                        reporter.report_completed(assistant_report.trim());
                                    }
                                } else {
                                    end_trace(&mut aggregator, "completed");
                                    reporter.report_completed(assistant_report.trim());
                                }
                                break 'run;
                            }
                            Some(AgentEvent::Cancelled) => {
                                if pause_forwarded {
                                    end_trace(&mut aggregator, "paused");
                                    reporter.report_paused();
                                    break 'run;
                                }
                                if cancellation_forwarded {
                                    end_trace(&mut aggregator, "cancelled");
                                    reporter.report_cancelled();
                                    break 'run;
                                }
                                if let Some(next_prompt) = message_prompt.take() {
                                    prompt = next_prompt;
                                    retrying_provider = false;
                                    assistant_report.clear();
                                    continue 'run;
                                }
                                end_trace(&mut aggregator, "cancelled");
                                reporter.report_cancelled();
                                break 'run;
                            }
                            Some(AgentEvent::Error(error)) => {
                                let retry = outer_provider_retry_delay(
                                    &error,
                                    provider_retries,
                                    retry_jitter_millis(),
                                );
                                if let Some(delay) = retry {
                                    provider_retries += 1;
                                    retrying_provider = true;
                                    reporter.report_provider_retry(Some(
                                        truncate_provider_error(&error.to_string(), 512),
                                    ));
                                    tokio::select! {
                                        _ = tokio::time::sleep(delay) => continue 'run,
                                        _ = cancellation.cancelled() => {
                                            end_trace(&mut aggregator, "cancelled");
                                            reporter.report_cancelled();
                                            break 'run;
                                        }
                                        _ = pause.requested() => {
                                            end_trace(&mut aggregator, "paused");
                                            reporter.report_paused();
                                            break 'run;
                                        }
                                    }
                                }
                                end_trace(&mut aggregator, &format!("failed: {error}"));
                                reporter.report_failure(error.to_string());
                                break 'run;
                            }
                            Some(AgentEvent::ToolCall { id, name, input }) => {
                                // First tool of this pass: restart the
                                // heartbeat clock so the first tick is a full
                                // interval away.
                                if trace_tool_results.is_empty() {
                                    tool_heartbeat.reset();
                                }
                                trace_tool_results.insert(id, name.clone());
                                let facts = aggregator.push_tool_call(
                                    &name,
                                    &trace_tool_call_summary(&input),
                                    Instant::now(),
                                );
                                for fact in facts {
                                    reporter.report_trace(fact);
                                }
                                // Starting a tool call is an external action,
                                // not generated text: this also covers a
                                // non-fatal tool error followed by a follow-up
                                // call.
                                reporter.report_meaningful_progress();
                            }
                            Some(AgentEvent::InterjectionsReturned { items }) => {
                                // The run ended before it could fold the
                                // interjection into the transcript. A
                                // wind-down must not be dropped with it: move
                                // it to `pending_wind_down` (never
                                // `message_prompt`, which a direct message may
                                // already own) so the next fresh prompt carries
                                // it. A forwarded cancel or pause is terminal
                                // for this run, so the notice must NOT
                                // resurrect it.
                                let returned = items
                                    .into_iter()
                                    .find(|item| item.tag.as_deref() == Some(WIND_DOWN_TAG))
                                    .map(|item| item.text);
                                keep_wind_down_unless_terminal(
                                    &mut pending_wind_down,
                                    returned,
                                    cancellation_forwarded,
                                    pause_forwarded,
                                );
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        });
        });
    })
    .map_err(|error| {
        WorkerError::Startup(format!("could not start worker thread: {error}"))
    })?;
    // Observer: its only job is to join. Proof is published *after* the
    // join returns, so the handle can never claim a stop while the real
    // thread still runs. A panic inside the worker also reaches here --
    // `join` returns `Err` once it has unwound -- and still counts as
    // stopped, which is true: the thread is gone.
    std::thread::Builder::new()
        .name("yi-agent-subagent-observer".into())
        .spawn(move || {
            let _ = worker_thread.join();
            stop_witness.mark_joined();
        })
        .map_err(|error| {
            WorkerError::Startup(format!("could not start worker observer: {error}"))
        })?;
    Ok(handle)
}

/// Routes a wind-down notice into the live run's inbox when possible.
///
/// Returns the untouched message on `Err` so the caller can hold it for the
/// next turn's prompt: a notice that cannot be interjected (no live run, or a
/// full inbox) must never be dropped.
fn interject_wind_down(
    inbox: Option<&yi_agent_core::InboxHandle>,
    message: &str,
) -> Result<(), String> {
    let Some(inbox) = inbox else {
        return Err(message.to_string());
    };
    inbox
        .interject(message.to_string(), Some(WIND_DOWN_TAG.to_string()))
        .map(|_| ())
        .map_err(|_| message.to_string())
}

/// Keeps a wind-down notice for the next fresh prompt unless this run is
/// already terminal.
///
/// `notice` is `Some` when a notice could not be handed to the live run (no
/// inbox, full inbox, or returned unconsumed by the agent loop) and `None` when
/// the running turn already accepted it. A forwarded cancellation or pause is
/// terminal: any pending notice is dropped so an advisory message can never
/// start another run after a stop or a hard watchdog timeout.
fn keep_wind_down_unless_terminal(
    pending: &mut Option<String>,
    notice: Option<String>,
    cancellation_forwarded: bool,
    pause_forwarded: bool,
) {
    if cancellation_forwarded || pause_forwarded {
        *pending = None;
        return;
    }
    if let Some(notice) = notice {
        *pending = Some(notice);
    }
}

/// Merges a pending wind-down notice into a fresh turn's prompt. The notice is
/// appended (never replaces the prompt) so the turn keeps its objective and
/// still sees the advisory instruction.
fn merge_wind_down_prompt(prompt: &str, notice: &str) -> String {
    if prompt.trim().is_empty() {
        return notice.to_string();
    }
    format!("{prompt}\n\n{notice}")
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    use yi_agent_core::subagent::task::{AttemptId, ChildWriteMode, RootSessionId, TaskId};
    use yi_agent_core::subagent::worker::{AgentWorkerFactory, WorkerStart, WorkerWorkspace};
    use yi_agent_tools::SandboxMode;

    use crate::tests::RecordingProvider;

    fn factory(sandbox: SandboxMode) -> DaemonAgentWorkerFactory {
        DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            PathBuf::from("/tmp/yi-agent-worker-launch.sock"),
        )
        .with_sandbox(sandbox, Vec::new())
    }

    fn request() -> WorkerStart {
        WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("do the thing")
    }

    fn workspace() -> WorkerWorkspace {
        let dir = std::env::temp_dir();
        WorkerWorkspace {
            lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            repository_root: dir.clone(),
            path: dir,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        }
    }

    /// A spawn without a workspace must fail in the *synchronous* half, before
    /// any thread is created: that is what lets the supervisor turn it into a
    /// terminal task state without leaking a running worker.
    #[test]
    fn resolve_worker_plan_rejects_a_request_without_a_workspace() {
        let error = match resolve_worker_plan(&factory(SandboxMode::WorkspaceWrite), request()) {
            Ok(_) => panic!("a request without a workspace must not resolve a plan"),
            Err(error) => error,
        };
        assert!(
            matches!(&error, WorkerError::Startup(message) if message == "worker workspace assignment is required"),
            "unexpected error: {error:?}"
        );
    }

    /// A read-only child stays read-only no matter how permissive the factory's
    /// sandbox is: the clamp is a safety property, not a hint.
    /// A provider whose first call parks until the test releases it, so the
    /// test can deliver a wind-down into a genuinely running turn.
    #[derive(Default)]
    struct GatedProvider {
        requests: std::sync::Mutex<Vec<yi_agent_core::ProviderRequest>>,
        release_first_call: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl Provider for GatedProvider {
        async fn call_stream(
            &self,
            request: yi_agent_core::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, yi_agent_core::ProviderEvent>,
            yi_agent_core::ProviderError,
        > {
            let index = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len()
            };
            if index == 1 {
                self.release_first_call.notified().await;
            }
            Ok(futures::stream::iter([yi_agent_core::ProviderEvent::Stop {
                reason: yi_agent_core::StopReason::EndTurn,
            }])
            .boxed())
        }
    }

    fn prompt_texts(request: &yi_agent_core::ProviderRequest) -> Vec<String> {
        request
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                yi_agent_core::ContentBlock::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// A wind-down pushed onto a running worker must never cancel its turn:
    /// it is interjected into the live run's inbox (tagged) so the running
    /// turn folds it in at its next model step, and the worker keeps working.
    #[tokio::test]
    async fn wind_down_is_interjected_into_the_running_turn_without_cancelling_it() {
        let directory = tempfile::TempDir::new().unwrap();
        let provider = Arc::new(GatedProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        let request = request()
            .with_workspace(workspace())
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let cancellation = request.cancellation.clone();
        let handle = factory.start(request).await.unwrap();

        crate::tests::wait_until(
            || provider.requests.lock().unwrap().len() == 1,
            "the worker to enter its first provider call",
        )
        .await;

        handle
            .deliver_wind_down(90, "WIND_DOWN_MARKER: wrap up now".into())
            .unwrap();
        // The mailbox is polled by the running turn; give it time to receive
        // the item before releasing the provider.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !cancellation.is_cancelled(),
            "a wind-down must never cancel the worker's turn"
        );
        let live_events = handle.take_events();
        assert!(
            !live_events.iter().any(|event| matches!(
                event,
                yi_agent_core::subagent::worker::WorkerEvent::Cancelled
            )),
            "a wind-down must not report cancellation: {live_events:?}"
        );

        provider.release_first_call.notify_one();
        crate::tests::wait_until(
            || provider.requests.lock().unwrap().len() == 2,
            "the running turn to fold the wind-down into its next provider call",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        let second_prompt = prompt_texts(&requests[1]).join("\n");
        assert!(
            second_prompt.contains("WIND_DOWN_MARKER"),
            "the wind-down must reach the running turn's transcript, got: {second_prompt}"
        );
        assert!(
            !second_prompt.contains("Direct task message received"),
            "a wind-down is not agent mail: {second_prompt}"
        );
        drop(requests);
        assert!(
            !cancellation.is_cancelled(),
            "the worker must stay live after receiving a wind-down"
        );
        handle.cancel();
    }

    /// A wind-down that cannot be interjected (no live run, or a full inbox)
    /// comes back untouched so the caller can hold it for the next turn's
    /// prompt instead of dropping it.
    #[test]
    fn wind_down_falls_back_to_a_pending_next_turn_prompt() {
        let notice = "WIND_DOWN_FALLBACK: wrap up now";

        // No live run: the notice is handed back for the pending slot.
        let error = interject_wind_down(None, notice)
            .expect_err("no live inbox must fall back to the pending prompt");
        assert_eq!(error, notice);

        // Full inbox: the interjection is refused, so the notice is handed back.
        let full = yi_agent_core::InboxHandle::new();
        for index in 0..16 {
            full.interject(format!("occupant {index}"), None)
                .expect("the inbox holds sixteen items");
        }
        // The seventeenth is refused, so a wind-down into that same inbox is too.
        let inbox = Some(&full);
        let error = interject_wind_down(inbox, notice)
            .expect_err("a full inbox must fall back to the pending prompt");
        assert_eq!(error, notice);
    }

    /// A live inbox receives the notice tagged, so a later
    /// `InterjectionsReturned` can recognise it and carry it into the next turn.
    #[test]
    fn wind_down_interjects_into_a_live_inbox_with_the_watchdog_tag() {
        let handle = yi_agent_core::InboxHandle::new();
        interject_wind_down(Some(&handle), "wrap up now").expect("a live inbox accepts the notice");
        let drained = handle.lock().drain_all();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].text, "wrap up now");
        assert_eq!(drained[0].tag.as_deref(), Some(WIND_DOWN_TAG));
    }

    /// A pending notice (one that could not be interjected) survives into the
    /// next fresh prompt with the objective intact, and a forwarded cancel or
    /// pause drops it so a terminal run is never resurrected by the advisory
    /// notice.
    #[test]
    fn pending_wind_down_reaches_the_next_turn_and_never_resurrects_terminal_runs() {
        let notice = "WIND_DOWN_MARKER: wrap up now";

        let mut pending = None;
        keep_wind_down_unless_terminal(&mut pending, Some(notice.to_string()), false, false);
        assert_eq!(pending.as_deref(), Some(notice));
        let kept = pending
            .take()
            .expect("a live turn keeps the pending notice");
        let merged = merge_wind_down_prompt("do the thing", &kept);
        assert_eq!(merged, format!("do the thing\n\n{notice}"));
        assert_eq!(
            merge_wind_down_prompt("   ", notice),
            notice,
            "an empty prompt is the notice itself"
        );

        // An interjection the running turn already accepted leaves the pending
        // slot untouched.
        let mut pending = None;
        keep_wind_down_unless_terminal(&mut pending, None, false, false);
        assert!(pending.is_none());

        // A forwarded cancellation is terminal: the notice is dropped.
        let mut pending = Some("older notice".to_string());
        keep_wind_down_unless_terminal(&mut pending, Some(notice.to_string()), true, false);
        assert!(
            pending.is_none(),
            "a cancelled run must never be restarted by a wind-down"
        );

        // A forwarded pause is terminal too.
        let mut pending = Some("older notice".to_string());
        keep_wind_down_unless_terminal(&mut pending, Some(notice.to_string()), false, true);
        assert!(
            pending.is_none(),
            "a paused run must never be restarted by a wind-down"
        );
    }

    /// A wind-down interjected into a live turn that a `DirectMessage`
    /// interrupts is returned by the agent loop (`InterjectionsReturned`) and
    /// must still reach the next turn's prompt: the one-shot watchdog notice is
    /// never dropped because the direct message owned `message_prompt`.
    #[tokio::test]
    async fn wind_down_returned_by_an_interrupted_turn_reaches_the_next_turn_prompt() {
        let directory = tempfile::TempDir::new().unwrap();
        let provider = Arc::new(GatedProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        let request = request()
            .with_workspace(workspace())
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        crate::tests::wait_until(
            || provider.requests.lock().unwrap().len() == 1,
            "the worker to enter its first provider call",
        )
        .await;

        // Both items queue in the worker mailbox in order: the wind-down is
        // interjected into the live inbox, then the direct message interrupts
        // the turn before that inbox is ever drained into the transcript.
        handle
            .deliver_wind_down(90, "WIND_DOWN_MARKER: wrap up now".into())
            .unwrap();
        handle.deliver_message("DIRECT_MARKER: change of plan");

        crate::tests::wait_until(
            || provider.requests.lock().unwrap().len() == 2,
            "the interrupted turn to resume with the direct message",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        let second_prompt = prompt_texts(&requests[1]).join("\n");
        assert!(
            second_prompt.contains("DIRECT_MARKER"),
            "the direct message must still drive the next turn: {second_prompt}"
        );
        assert!(
            second_prompt.contains("WIND_DOWN_MARKER"),
            "the returned wind-down must not be dropped when a direct message owns the prompt slot: {second_prompt}"
        );
        drop(requests);
        handle.cancel();
    }

    /// A tool that parks until the test releases it and reports that it was
    /// entered. It holds a real turn open at a point where the agent loop
    /// cannot drain its inbox, which is what lets a test fill that inbox
    /// deterministically.
    #[derive(Default)]
    struct GatedTool {
        started: std::sync::atomic::AtomicBool,
        release: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl Tool for GatedTool {
        fn name(&self) -> &str {
            "gated_wind_down_tool"
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
        }

        fn description(&self) -> &str {
            "Parks until the test releases it."
        }

        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            self.started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.release.notified().await;
            yi_agent_core::ToolResult::text("released")
        }
    }

    /// A provider whose second request fails with the one provider failure the
    /// outer launcher owns (`ProviderError::Stream`, never retried by the inner
    /// agent loop), and which then asks for one tool round trip so the retried
    /// run always crosses an inbox drain before its final request.
    #[derive(Default)]
    struct OuterRetryStreamFailureProvider {
        requests: std::sync::Mutex<Vec<yi_agent_core::ProviderRequest>>,
    }

    fn tool_use_events(id: &str, name: &str) -> Vec<yi_agent_core::ProviderEvent> {
        vec![
            yi_agent_core::ProviderEvent::ToolUseStart {
                id: id.into(),
                name: name.into(),
            },
            yi_agent_core::ProviderEvent::ToolUseDelta {
                id: id.into(),
                partial_json: "{}".into(),
            },
            yi_agent_core::ProviderEvent::ToolUseEnd { id: id.into() },
            yi_agent_core::ProviderEvent::Stop {
                reason: yi_agent_core::StopReason::EndTurn,
            },
        ]
    }

    #[async_trait::async_trait]
    impl Provider for OuterRetryStreamFailureProvider {
        async fn call_stream(
            &self,
            request: yi_agent_core::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, yi_agent_core::ProviderEvent>,
            yi_agent_core::ProviderError,
        > {
            let index = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len()
            };
            match index {
                1 => Ok(
                    futures::stream::iter(tool_use_events("call_1", "gated_wind_down_tool"))
                        .boxed(),
                ),
                2 => Err(yi_agent_core::ProviderError::Stream(
                    "malformed stream payload".into(),
                )),
                3 => Ok(
                    futures::stream::iter(tool_use_events("call_2", "missing_probe_tool")).boxed(),
                ),
                _ => Ok(futures::stream::iter([
                    yi_agent_core::ProviderEvent::TextDelta("done".into()),
                    yi_agent_core::ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ])
                .boxed()),
            }
        }
    }

    /// A wind-down that could not be interjected (the live inbox was full) must
    /// survive the outer provider retry: `retry_current_session` replays the
    /// session without taking the prompt, so the notice has to be flushed into
    /// the retried run's fresh inbox or it stays unread for the whole retried
    /// session. It still never cancels the worker.
    #[tokio::test]
    async fn pending_wind_down_is_flushed_into_a_retried_run_inbox() {
        let directory = tempfile::TempDir::new().unwrap();
        let gated_tool = Arc::new(GatedTool::default());
        let mut tools = ToolRegistry::new();
        tools.register(gated_tool.clone());
        let provider = Arc::new(OuterRetryStreamFailureProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(tools),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        // Short heartbeat while a tool is outstanding: it is the only worker
        // fact that proves the worker polled its mailbox after the deliveries.
        .with_tool_heartbeat_interval(Duration::from_millis(25));
        let request = request()
            .with_workspace(workspace())
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let cancellation = request.cancellation.clone();
        let handle = factory.start(request).await.unwrap();

        crate::tests::wait_until(
            || gated_tool.started.load(std::sync::atomic::Ordering::SeqCst),
            "the worker to enter the gated tool call",
        )
        .await;

        // The agent is parked inside the tool call, so it cannot drain its
        // inbox: sixteen wind-downs fill it and the seventeenth cannot be
        // interjected, which makes it pending for the next pass.
        for index in 0..16 {
            handle
                .deliver_wind_down(90, format!("WIND_DOWN_FILLER_{index}: wrap up now"))
                .unwrap();
        }
        handle
            .deliver_wind_down(90, "WIND_DOWN_RETRY_MARKER: wrap up now".into())
            .unwrap();

        // A heartbeat fact reported after the deliveries can only come from a
        // poll that already drained the mailbox: the worker processes a
        // non-empty queue without yielding inside that poll. Releasing the tool
        // afterwards therefore guarantees the seventeenth notice was refused by
        // the full inbox rather than left queued on the mailbox.
        handle.take_watchdog_events();
        crate::tests::wait_until(
            || {
                handle.take_watchdog_events().iter().any(|event| {
                    matches!(
                        event,
                        yi_agent_core::subagent::worker::WorkerWatchdogEvent::MeaningfulProgress
                    )
                })
            },
            "the worker to poll its mailbox while the tool call is parked",
        )
        .await;
        gated_tool.release.notify_one();

        // request 1: tool call, request 2: the retryable stream failure,
        // request 3: the retried run, request 4: after the retried run's tool
        // round trip, where the restored notice must be in the transcript.
        crate::tests::wait_until(
            || provider.requests.lock().unwrap().len() >= 4,
            "the retried run to finish a tool round trip after its first request",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        let retried_prompt = prompt_texts(&requests[3]).join("\n");
        assert!(
            retried_prompt.contains("WIND_DOWN_RETRY_MARKER"),
            "the pending wind-down must reach the retried run's model, got: {retried_prompt}"
        );
        assert!(
            !retried_prompt.contains("Direct task message received"),
            "a wind-down is not agent mail: {retried_prompt}"
        );
        drop(requests);
        assert!(
            !cancellation.is_cancelled(),
            "a wind-down must never cancel the worker"
        );
        let events = handle.take_events();
        assert!(
            !events.iter().any(|event| matches!(
                event,
                yi_agent_core::subagent::worker::WorkerEvent::Cancelled
            )),
            "a wind-down must not report cancellation: {events:?}"
        );
        handle.cancel();
    }

    #[test]
    fn resolve_worker_plan_forces_read_only_for_a_read_only_child() {
        let request = request()
            .with_workspace(workspace())
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let plan = resolve_worker_plan(&factory(SandboxMode::DangerFullAccess), request)
            .expect("a complete request must resolve a plan");
        assert_eq!(plan.effective_sandbox, SandboxMode::ReadOnly);
        assert_eq!(plan.workspace_mode, ChildWriteMode::ReadOnly);
    }
}
