//! yi-agent-core: agent loop, session management, and core trait definitions.

pub mod agent;
pub mod autonomy;
pub(crate) mod ces_demo_budget;
pub(crate) mod ces_demo_loadshed;
pub mod compact;
pub mod context_status;
pub(crate) mod dangling_promise;
pub mod image_projection;
pub mod live_settings;
pub mod managed_run;
pub mod message;
pub mod permission;
pub mod persistent_mode;
pub mod provider;
pub(crate) mod reply_language;
pub mod run_budget;
pub mod side_context;
pub mod stream_guard;
pub mod subagent;
pub(crate) mod system_prompt;
pub mod thinking;
pub mod title;
pub mod token_estimate;
pub mod tool;

// Re-export most-used types at crate root.
pub use agent::{
    Agent, AgentConfig, AgentError, AgentEvent, AgentRebuild, AgentSnapshotBindings,
    CesDemoModeGate, DoneReason, INTERRUPTED_TOOL_RESULT_TEXT, Inbox, InboxHandle, InterjectError,
    Interjection, ProviderTurnGate, ProviderTurnLease, RetryCause, Session, fork_prefix_len,
    forkable_messages, repair_unpaired_tool_uses,
};
pub use compact::{
    CompactError, CompactionPlan, DEFAULT_COMPACT_TOOL_BUDGET_TOKENS,
    DEFAULT_COMPACT_USER_BUDGET_TOKENS, compact_session, compact_session_with_live_settings,
};
pub use context_status::{
    AssistantContextBucket, ContextBreakdown, ContextBucket, ContextInspector, ContextMetadata,
    ContextStatus, ContextUsageSource, compute_context_status, summarize_tools,
};
pub use live_settings::{
    AdmissionLimits, AdmissionLimitsSource, AgentSettingsSource, LiveAgentSnapshot,
    LiveCompactSnapshot, LiveSettingsError, SharedSettingsSource, SubagentTimeoutPolicy,
};
pub use managed_run::{
    BudgetedAgentEvent, ManagedAgentRun, ManagedRunControl, ManagedRunLimits, TrackedAgentRun,
};
pub use message::{ContentBlock, ImageDetail, ImageSource, Message, Role, ThinkingToken};
pub use persistent_mode::{
    DEFAULT_PERSISTENT_BUDGET_SECONDS, DEFAULT_PERSISTENT_REFRESH_SECONDS, PersistentBudgetConfig,
    PersistentClock, PersistentInjection, PersistentModeController, SLEEP_TOOL_NAME,
};
pub use provider::{
    AccumulateOutcome, ApiStyle, GenParams, NoticeLevel, Provider, ProviderError, ProviderEvent,
    ProviderNotice, ProviderRequest, ProviderResponse, ReasoningKind, StopReason, StreamEnd,
    TokenUsage, accumulate_stream_with_guard,
};
pub use run_budget::{
    BudgetExceeded, BudgetLease, RunBudget, SideHistorySize, measure_message_size,
    measure_messages, measure_side_history,
};
pub use side_context::{
    SIDE_BOUNDARY, SIDE_SNAPSHOT_HANDOFF, SIDE_SYSTEM_POLICY, SideContextError,
    SideContextSnapshot, side_agent_config, side_system_prompt, snapshot_for_side,
};
pub use stream_guard::{
    StreamChannelCounts, StreamGuard, StreamGuardChannel, StreamGuardTrip, StreamResilienceConfig,
    StreamResilienceGate,
};
pub use subagent::task::{
    AgentTask, AttemptId, ChildWriteMode, InheritedSandbox, RootSessionId, SubagentRole, TaskDepth,
    TaskEvent, TaskId, TaskState,
};
pub use thinking::{message_has_tool_use, strip_thinking, strip_thinking_except_last_assistant};
pub use title::{
    TITLE_INSTRUCTIONS, TITLE_MATERIAL_SIDE_CHARS, TITLE_MAX_CHARS, build_title_material,
    generate_title, sanitize_title,
};
pub use token_estimate::{
    IMAGE_TOKEN_ESTIMATE, estimate_messages_tokens, estimate_request_tokens, estimate_text_tokens,
};
pub use tool::{
    OutputStream, Tool, ToolEvent, ToolMetadata, ToolRegistry, ToolResult, ToolSchema, ToolSource,
};
