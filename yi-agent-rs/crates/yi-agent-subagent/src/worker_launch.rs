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
use yi_agent_core::subagent::worker::{WorkerError, WorkerHandle, WorkerStart, WorkerWorkspace};
use yi_agent_core::{Agent, AgentConfig, AgentEvent, Provider, Tool, ToolRegistry};

use crate::{
    CallerContext, DaemonAgentWorkerFactory, DaemonCancelAgentTool, DaemonInspectAgentTool,
    DaemonSendMessageTool, DaemonSpawnAgentTool, DaemonWaitAgentTool, DaemonWorkspaceService,
    UNKNOWN_TOOL_NAME, WorkerWorkspaceService as _, is_dirty_delivery_error,
    is_empty_delivery_error, outer_provider_retry_delay, provider_retry_label,
    resolve_effective_sandbox, retry_jitter_millis, run_worker_guarding_panics,
    trace_tool_call_summary, trace_tool_result_summary, truncate_provider_error,
};
use yi_agent_core::subagent::worker::StopWitness;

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
            'run: loop {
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
                            let Some(message) = message else {
                                end_trace(
                                    &mut aggregator,
                                    "failed: worker mailbox closed",
                                );
                                reporter.report_failure("worker mailbox closed");
                                break 'run;
                            };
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
                        },
                        _ = cancellation.cancelled(), if !cancellation_forwarded => {
                            agent_cancellation.cancel();
                            cancellation_forwarded = true;
                        },
                        _ = pause.requested(), if !pause_forwarded => {
                            agent_cancellation.cancel();
                            pause_forwarded = true;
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
                                                    && is_dirty_delivery_error(&error) =>
                                            {
                                                requested_delivery_commit = true;
                                                prompt = "Your worktree contains uncommitted changes, so the delivery cannot be reviewed. Run `git status --porcelain`, then stage every intended change with `git add` and create a commit with `git commit -m` in your assigned worktree. Do not only describe the commands; execute them. After committing, verify `git status --porcelain` is empty.".into();
                                                retrying_provider = false;
                                                assistant_report.clear();
                                                continue 'run;
                                            }
                                            Err(error)
                                                if !assistant_report.trim().is_empty()
                                                    && is_empty_delivery_error(&error) =>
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    use yi_agent_core::subagent::task::{AttemptId, ChildWriteMode, RootSessionId, TaskId};
    use yi_agent_core::subagent::worker::{WorkerStart, WorkerWorkspace};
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
