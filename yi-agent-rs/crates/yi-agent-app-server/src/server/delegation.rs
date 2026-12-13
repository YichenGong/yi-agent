//! How the app-server reports that a conversation cannot delegate.
//!
//! There is one delegation tool set, registered at assembly time by
//! [`yi_agent_subagent::register_application_subagent_tools_in_thread`], and no per-turn
//! secret to prepare. What is left for this host is the wire shape of a *failure*
//! on its own `thread/delegationStatus/updated` notification: a stable code the
//! client branches on, plus a human reason.

/// The stable code for "this conversation cannot delegate right now".
///
/// The same code [`crate::server::thread_index::notify_delegation_unavailable`]
/// uses for a degraded `thread/start`, so a client has one value to recognise for
/// both the conversation-level and the per-turn announcement.
pub(crate) const UNAVAILABLE: &str = "unavailable";

/// The payload the client reads when a conversation cannot delegate.
///
/// `reason` is carried verbatim: the failing attach stage and its cause are the
/// only facts a user can act on, and the generic sentence is kept for the case
/// where there is genuinely nothing to report.
pub(crate) fn unavailable(reason: String) -> crate::protocol::DelegationFailurePayload {
    crate::protocol::DelegationFailurePayload {
        code: UNAVAILABLE.to_string(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    /// The code is the contract: a client that branches on `unavailable` must see
    /// exactly that string, with the reason preserved rather than replaced.
    #[test]
    fn an_unavailable_status_keeps_its_code_and_reason() {
        let payload = super::unavailable("the daemon refused the attach".to_string());
        assert_eq!(payload.code, "unavailable");
        assert_eq!(payload.reason, "the daemon refused the attach");
    }
}
