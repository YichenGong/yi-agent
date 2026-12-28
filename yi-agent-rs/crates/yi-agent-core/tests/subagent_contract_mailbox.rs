use yi_agent_core::subagent::mailbox::{
    Mailbox, MailboxMessageDraft, MessageKind, MessagePriority,
};
use yi_agent_core::subagent::task::{AttemptId, TaskId};

#[test]
fn repeated_progress_coalesces_without_waking_the_parent() {
    let parent = TaskId::new();
    let child = TaskId::new();
    let correlation_id = AttemptId::new();
    let mut mailbox = Mailbox::default();

    let first = mailbox.push(MailboxMessageDraft::progress(
        child.clone(),
        parent.clone(),
        correlation_id.clone(),
        "first update",
    ));
    let second = mailbox.push(MailboxMessageDraft::progress(
        child,
        parent,
        correlation_id,
        "latest update",
    ));

    assert!(!first.wakes_recipient);
    assert!(!second.wakes_recipient);
    assert_eq!(mailbox.messages().len(), 1);
    assert_eq!(mailbox.messages()[0].coalesced_count, 2);
    assert!(matches!(
        mailbox.messages()[0].kind,
        MessageKind::Progress(_)
    ));
    assert_eq!(mailbox.messages()[0].priority, MessagePriority::Normal);
}

#[test]
fn completion_message_wakes_the_parent_and_is_not_coalesced() {
    let parent = TaskId::new();
    let child = TaskId::new();
    let mut mailbox = Mailbox::default();

    let receipt = mailbox.push(MailboxMessageDraft::new(
        child,
        parent,
        MessageKind::Blocked(yi_agent_core::subagent::task::BlockReason(
            "needs input".into(),
        )),
        None,
    ));

    assert!(receipt.wakes_recipient);
    assert!(!receipt.coalesced);
    assert_eq!(mailbox.messages().len(), 1);
    assert_eq!(mailbox.messages()[0].priority, MessagePriority::High);
}
