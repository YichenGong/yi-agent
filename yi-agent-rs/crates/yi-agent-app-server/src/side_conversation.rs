//! Host-side assembly of side-conversation sources and the RPC bridge.
//!
//! The runtime crate owns the *rules* (what a side may inherit, what it may
//! read, one side per parent, the memory quota, the honest close) and the single
//! lifecycle state machine ([`yi_agent_runtime::side_conversation::SideManager`]).
//! This module owns the host's half:
//!
//! - [`live_parents`] — the parents this process is actively driving, so a side
//!   inherits the **running** history and provider rather than the last flush;
//! - [`source`] — turning a parent thread id into an `EffectiveSideSource`,
//!   preferring the live publisher and falling back to a strict read-only load of
//!   the persisted thread (inside `spawn_blocking`, never on a Tokio worker);
//! - [`bridge`] — the thin adapter that exposes the four RPCs and maps the
//!   manager's events to three **directed** notifications on the owner connection.
//!
//! Kept separate from the runtime so the shared crate never has to know about
//! `ThreadStore`, `Item`, or the app-server's persisted wire types.

pub mod bridge;
pub mod live_parents;
pub mod source;

pub use bridge::{SIDE_CLOSED_NOTIFY_BUDGET, SideAppBridge};
pub use live_parents::{LiveParentSource, LiveSideParents};
pub use source::{
    ParentResolver, SideParentResolver, SideResolverFactory, ThreadStoreResolver,
    WorkspaceResolver, assemble_cold_source, cold_source_from_loaded, source_from_live_agent,
};

use yi_agent_runtime::side_conversation::{
    SideError, SideErrorReason, SideItem, SideItemContent, SideResult, SideToolStatus,
};

/// A runtime transcript item rendered as the persisted wire [`Item`].
///
/// This is the only translation between the runtime's `SideItem` and the
/// protocol's `Item`; both `side/itemUpdated` and the open result go through it so
/// a client cannot observe two different shapes for the same item.
///
/// An oversized item is a real error: silently dropping it would leave the client
/// with a hole it cannot distinguish from a frame it missed, and the runtime
/// already caps single items near this size so this only fires on a genuine
/// contract violation.
pub fn wire_item(item: &SideItem) -> SideResult<crate::protocol::Item> {
    use crate::protocol::Item;
    let wire = match &item.content {
        SideItemContent::UserMessage { text } => Item::UserMessage {
            id: item.id.clone(),
            text: text.clone(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        },
        SideItemContent::AgentMessage { text } => Item::AgentMessage {
            id: item.id.clone(),
            text: text.clone(),
        },
        SideItemContent::Thinking { text, redacted } => Item::Thinking {
            id: item.id.clone(),
            text: text.clone(),
            redacted: *redacted,
        },
        SideItemContent::ToolCall {
            call_id,
            name,
            input,
            result,
            status,
            ..
        } => Item::ToolCall {
            id: item.id.clone(),
            call_id: call_id.clone(),
            name: name.clone(),
            input: input.clone(),
            status: match status {
                SideToolStatus::Running => crate::protocol::ToolStatus::Running,
                SideToolStatus::Completed => crate::protocol::ToolStatus::Completed,
                SideToolStatus::Failed => crate::protocol::ToolStatus::Failed,
            },
            result: result.clone(),
            images: Vec::new(),
            truncated: false,
            generating_tokens: None,
        },
        // The truncation note was already charged to the budget when the item was
        // built; only a fixed prefix is added here.
        SideItemContent::Notice { text } => Item::AgentMessage {
            id: item.id.clone(),
            text: format!("提示：{text}"),
        },
    };
    let size = serde_json::to_vec(&wire)
        .map_err(|error| {
            SideError::new(
                SideErrorReason::SnapshotTooLarge,
                format!("旁支条目无法序列化：{error}"),
            )
        })?
        .len();
    if size > yi_agent_runtime::side_conversation::SIDE_TRANSCRIPT_MAX_ITEM_BYTES {
        return Err(SideError::new(
            SideErrorReason::SnapshotTooLarge,
            format!("旁支条目超过单条上限：{size} 字节"),
        ));
    }
    Ok(wire)
}
