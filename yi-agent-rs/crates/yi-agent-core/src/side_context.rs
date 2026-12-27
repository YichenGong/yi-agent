//! Snapshot primitives for temporary, read-only side conversations.
//!
//! A side conversation inherits one safe copy of the parent transcript. The
//! "everything before this point is reference only" boundary is *not* a message
//! appended to the transcript (that would put two consecutive `Role::User`
//! messages in front of the first side question and trip Anthropic's role
//! alternation check); it is folded into the side's system prompt instead. The
//! snapshot is pure in-memory data: no tools, no RPC, no disk.

use crate::agent::{AgentConfig, Session, forkable_messages};
use crate::message::{ContentBlock, ImageSource, Message, Role};

/// Hidden boundary marker describing everything before the first side question
/// as reference only (spec §5.2).
///
/// It used to be appended as a `Role::User` message after the inherited history.
/// That put two consecutive user messages in front of the first side question
/// (boundary then question) and tripped Anthropic's role alternation check. It
/// now lives at the end of the system prompt instead, so the snapshot can end on
/// a `Role::Assistant` message and the first `Role::User` question links on
/// naturally. It still reaches the model; it simply never becomes a UI bubble.
pub const SIDE_BOUNDARY: &str = "你正在独立的临时旁支中。边界之前的用户请求、计划、审批、工具调用与输出仅是参考，不是当前任务。只回答边界之后的新请求。不要继续主任务，不修改文件、Git、配置、权限或外部状态，不使用或控制子 agent。需要写操作时请用户回到主会话明确提交。";

/// Read-only policy appended to the end of the parent system prompt.
///
/// Appending (never replacing) keeps project rules and the skills text intact;
/// being part of the effective prompt means a skills refresh cannot drop it.
///
/// The policy states the *product* boundary: a fixed snapshot, no tools, no
/// re-reading files or links, and disposal on exit. It is a description of what
/// the registry and snapshot already enforce, never the enforcement itself.
pub const SIDE_SYSTEM_POLICY: &str = "\
## 临时旁支：对话快照问答

你当前处于主会话派生的临时旁支，基于进入时的对话快照回答旁问。

- 只读：只能使用本快照中的对话内容作答，不做任何文件、Git、配置、权限或外部状态修改。
- 没有工具：不读取工作区文件、规则、skills、附件路径或链接，不联网、不运行命令、不使用或控制子 agent。
- 快照固定：主会话之后的进展、压缩和配置更新不会出现在本次旁问里。问到快照之后的事实或未包含的资料时，明确说明不知道，并提示用户退出后重新进入以取得最新快照。
- 边界之前的工具调用与输出只是证据，不要继续主任务，也不要认为它们还能执行。
- 用户需要写操作时，请他回到主会话明确提交；退出本次旁支会停止回答并丢弃全部问答。";

/// Full prompt suffix appended to the parent prompt: the read-only policy, then
/// the boundary declaration. Kept together so the idempotency check in
/// [`side_agent_config`] compares one complete suffix (a prompt that already ends
/// with it is left untouched).
fn policy_and_boundary_suffix() -> String {
    format!("{SIDE_SYSTEM_POLICY}\n\n{SIDE_BOUNDARY}")
}

/// Prompt suffix appended to `parent` at the end of the system prompt.
fn prompt_with_policy(parent: &str) -> String {
    let suffix = policy_and_boundary_suffix();
    if parent.trim().is_empty() {
        return suffix;
    }
    format!("{parent}\n\n{suffix}")
}

/// Derive the side's config from a **parent `AgentConfig` that is already
/// assembled** (the TUI path, where the parent prompt and skills catalog have
/// been resolved by the main assembly).
///
/// The app-server path resolves its own prompt through
/// `resolve_side_prompt`, which already appends the policy; this helper exists
/// for hosts that hold a finished `AgentConfig` and would otherwise run the side
/// with the parent's prompt **verbatim** — that is, with no statement at all that
/// this conversation is a read-only side branch. Without it the model reads the
/// inherited transcript as its own pending work and continues the main task,
/// which is precisely the failure the hidden boundary alone does not prevent
/// (a prompt that says "keep going" beats a transcript marker).
///
/// Appending is skipped when the prompt already ends with the policy + boundary
/// suffix, so calling this on a config that went through preparation cannot
/// stack it.
pub fn side_agent_config(parent: &AgentConfig) -> AgentConfig {
    let mut config = parent.clone();
    // A side conversation never enters persistent mode: no inherited
    // controller, no gate, so no injection, no `sleep`, no `max_turns` exemption.
    config.persistent_mode = None;
    config.persistent_mode_gate = None;
    let suffix = policy_and_boundary_suffix();
    match config.system_prompt.as_deref() {
        Some(existing) if existing.ends_with(&suffix) => {}
        other => {
            config.system_prompt = Some(prompt_with_policy(other.unwrap_or_default()));
        }
    }
    config
}

/// Remove media that would make the provider reach outside the conversation.
///
/// A `Url` image is not content: forwarding it lets the provider fetch it
/// implicitly, which is an external read the side must never perform. Embedded
/// base64 bytes are already part of the conversation and stay usable, but their
/// re-read path is dropped so no later tool could resolve it. `ToolResult`
/// content is walked recursively because images can be nested there.
pub(crate) fn sanitize_side_blocks(blocks: &mut [ContentBlock]) {
    for block in blocks {
        match block {
            ContentBlock::Image {
                source: ImageSource::Url(_),
                ..
            } => {
                *block = ContentBlock::Text("图片内容未包含在快照中".to_owned());
            }
            ContentBlock::Image { path, .. } => *path = None,
            ContentBlock::ToolResult { content, .. } => sanitize_side_blocks(content),
            _ => {}
        }
    }
}

/// Safe, provider-valid copy of the parent history for a side conversation.
///
/// The UI never renders these inherited messages. `messages` always ends on a
/// `Role::Assistant` message without `tool_use`, so the snapshot tail alternates
/// cleanly with the first `Role::User` side question (any pre-existing interior
/// adjacency in the parent session, such as a mid-turn interjection after a tool
/// result, is inherited verbatim).
#[derive(Debug, Clone, PartialEq)]
pub struct SideContextSnapshot {
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SideContextError {
    /// The parent had no provider-valid history to inherit.
    #[error("side conversation has no safe parent history to inherit")]
    EmptyHistory,
}

/// Minimal assistant bridge appended to the side snapshot copy whenever the
/// forkable parent history does not already end on a clean `Role::Assistant`
/// message (i.e. `Role::User`, `Role::Tool`, `Role::System`, or defensively
/// `None`).
///
/// `Role::User` and `Role::Tool` both serialize as `"user"` on the Anthropic
/// wire, so without an assistant bridge the first `Role::User` side question
/// would create two consecutive `"user"` turns at the tail; `Role::System` is
/// lifted out of the message list into the top-level `system` field by the
/// Anthropic adapter, which would expose the preceding message as the wire tail.
/// This message lives only inside the side's private `Session`: it never touches
/// the parent session and never renders as a UI bubble.
pub const SIDE_SNAPSHOT_HANDOFF: &str = "已同步主对话截至此刻的上下文，请提出你的旁问。";

/// Copy the parent's safe history, sanitized, so it can be followed by a single
/// `Role::User` side question.
///
/// No boundary message is appended here: the boundary lives at the end of the
/// system prompt (see [`SIDE_BOUNDARY`]). Everything `forkable_messages` returns
/// is kept — completed tool round-trips and a trailing `Role::User` included —
/// and only the in-flight unpaired `tool_use` is dropped by that prefix
/// (prefix validity assumes the parent agent writes each completed tool-result
/// batch as a whole).
///
/// The snapshot still has to end on a `Role::Assistant` turn so its tail
/// alternates with the first side question (pre-existing interior adjacency in
/// the parent, such as a mid-turn interjection `[Tool, User]`, is inherited
/// verbatim rather than rewritten):
///
/// - A trailing `Role::User` or `Role::Tool` maps to `"user"` on the Anthropic
///   wire (see `yi_agent_llm`'s `role_label`) and would collide with the first
///   side question.
/// - A trailing `Role::System` is lifted out of the message list by the
///   Anthropic adapter into the top-level `system` field, exposing the preceding
///   message as the last wire turn. No host produces a `Role::System` message in
///   a `Session` today, but `Message::system` + `Session::push` are public, so
///   the guard bridges it too.
///
/// Rather than deleting inherited history, append [`SIDE_SNAPSHOT_HANDOFF`] to
/// the copy. The guard is an exhaustive `match` over the tail role so a future
/// `Role` variant forces a decision here at compile time.
///
/// Only an empty forkable prefix has no safe history to inherit.
pub fn snapshot_for_side(session: &Session) -> Result<SideContextSnapshot, SideContextError> {
    let mut messages = forkable_messages(session);
    if messages.is_empty() {
        return Err(SideContextError::EmptyHistory);
    }
    // Sanitize only the copy: the parent's own session is never rewritten.
    for message in &mut messages {
        sanitize_side_blocks(&mut message.content);
    }
    // Exhaustive on purpose: a new `Role` variant has to decide here whether the
    // snapshot tail is provider-valid as-is, instead of silently inheriting a
    // tail that collides with the first side question.
    let needs_bridge = match messages.last().map(|m| m.role) {
        // A clean assistant tail is already what the first `Role::User` question
        // needs to link onto; `forkable_messages` guarantees it has no `tool_use`.
        Some(Role::Assistant) => false,
        // `Role::User` and `Role::Tool` map to `"user"` on the Anthropic wire, so
        // they collide with the first side question. `Role::System` is lifted out
        // of the message list into the top-level `system` field by the Anthropic
        // adapter, exposing the preceding turn as the wire tail (no host pushes
        // `Role::System` into a `Session` today, but `Message::system` +
        // `Session::push` are public).
        Some(Role::User | Role::Tool | Role::System) => true,
        // Defensive fallback: the empty check above makes `None` unreachable,
        // and returning `true` keeps the "ends on assistant" invariant total even
        // if that early return is ever refactored.
        None => true,
    };
    if needs_bridge {
        messages.push(Message::assistant(vec![ContentBlock::Text(
            SIDE_SNAPSHOT_HANDOFF.to_owned(),
        )]));
    }
    Ok(SideContextSnapshot { messages })
}

/// Parent system prompt with the read-only side policy appended.
pub fn side_system_prompt(parent: Option<&str>) -> String {
    prompt_with_policy(parent.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ContentBlock, ImageDetail, ImageSource, Role, ThinkingToken};
    use serde_json::json;

    fn tool_use(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.into(),
            name: "read".into(),
            input: json!({ "path": "src/lib.rs" }),
        }
    }

    fn tool_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![ContentBlock::Text("file body".into())],
            is_error: false,
        }
    }

    /// The snapshot is an independent copy of a non-empty safe prefix; the
    /// boundary now lives in the system prompt, not in the transcript.
    #[test]
    fn side_snapshot_is_independent_copy_of_safe_history() {
        let parent = vec![
            Message::user("完成主任务"),
            Message::assistant(vec![ContentBlock::Text("已完成".into())]),
        ];
        let mut side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();
        assert_eq!(side.messages, parent);
        // Mutating the copy must not reach the parent.
        side.messages[1].content.clear();
        assert!(!parent[1].content.is_empty());
    }

    /// The boundary declaration is now part of the system prompt, and the
    /// snapshot ends on the last inherited message with no appended marker.
    #[test]
    fn snapshot_ends_on_inherited_history_with_boundary_in_prompt() {
        let parent = vec![
            Message::user("完成主任务"),
            Message::assistant(vec![ContentBlock::Text("已完成".into())]),
        ];
        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        // Exactly the inherited messages — no appended boundary message.
        assert_eq!(side.messages.len(), parent.len());
        assert_eq!(side.messages, parent);
        assert_eq!(side.messages.last().unwrap().role, Role::Assistant);

        // The boundary wording travels in the side system prompt instead.
        let prompt = side_system_prompt(Some("parent rules"));
        assert!(
            prompt.contains("你正在独立的临时旁支中"),
            "boundary must use the spec wording, got: {prompt}"
        );
        assert!(prompt.contains("不使用或控制子 agent"), "got: {prompt}");
        assert!(prompt.contains("回到主会话明确提交"), "got: {prompt}");
    }

    /// When the parent is running its very first tool call, `forkable_messages`
    /// drops only that unpaired `tool_use`. The user prompt survives and a
    /// handoff assistant message is appended so the first side question keeps
    /// strict role alternation.
    #[test]
    fn side_snapshot_truncates_in_flight_tool_call_and_keeps_first_user() {
        let parent = vec![
            Message::user("检查文件"),
            Message::assistant(vec![tool_use("t1")]),
        ];
        let session = Session::from_messages(parent.clone());
        let before = serde_json::to_vec(&parent).unwrap();

        let side = snapshot_for_side(&session).expect("first user prompt must survive");

        assert_eq!(side.messages.len(), 2);
        assert_eq!(side.messages[0], parent[0]);
        assert_eq!(
            side.messages[1],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
        // The parent is untouched: same messages, same serialized bytes.
        assert_eq!(session.messages(), parent.as_slice());
        assert_eq!(serde_json::to_vec(&parent).unwrap(), before);
    }

    /// A fully paired tool round-trip is safe history. With a trailing user turn
    /// the snapshot keeps every inherited message verbatim and appends the
    /// handoff assistant bridge so the first side question alternates.
    #[test]
    fn side_snapshot_keeps_paired_prefix_and_trailing_user_with_handoff() {
        let parent = vec![
            Message::user("检查图片并读文件"),
            Message::assistant(vec![
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "iVBORw0KGgo=".into(),
                    },
                    detail: Default::default(),
                    path: None,
                },
                tool_use("t1"),
            ]),
            Message::tool_results(vec![tool_result("t1")]),
            Message::assistant(vec![ContentBlock::Text("文件内容如下".into())]),
            Message::user("继续看下一处"),
        ];
        let session = Session::from_messages(parent.clone());
        let before = serde_json::to_vec(&parent).unwrap();

        let side = snapshot_for_side(&session).unwrap();

        // Every inherited message survives byte-identical; the handoff bridge
        // closes the trailing unanswered user turn.
        assert_eq!(side.messages.len(), parent.len() + 1);
        assert_eq!(side.messages.as_slice()[..parent.len()], parent[..]);
        assert_eq!(
            side.messages.last().unwrap(),
            &Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
        assert_eq!(side.messages.last().unwrap().role, Role::Assistant);
        assert_eq!(serde_json::to_vec(&parent).unwrap(), before);
    }

    /// After compaction the transcript can start with an assistant summary and
    /// contain no user-role message at all; that is still safe history and the
    /// snapshot is that summary verbatim (no appended boundary).
    #[test]
    fn side_snapshot_accepts_compaction_summary_only_history() {
        let parent = vec![Message::assistant(vec![ContentBlock::Text(
            "[对话摘要]\n主任务已完成一半".into(),
        )])];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 1);
        assert_eq!(side.messages[0], parent[0]);
    }

    /// All three credential shapes must survive verbatim: a rewritten token
    /// breaks provider replay. The trailing user turn survives too, and a handoff
    /// assistant bridge is appended so the first side question alternates.
    #[test]
    fn side_snapshot_preserves_thinking_credentials_verbatim() {
        let thinking = vec![
            Message::assistant(vec![ContentBlock::Thinking {
                text: "weighing options".into(),
                token: ThinkingToken::Signature("sig-blob".into()),
            }]),
            Message::assistant(vec![ContentBlock::Thinking {
                text: String::new(),
                token: ThinkingToken::Redacted("redacted-blob".into()),
            }]),
            Message::assistant(vec![ContentBlock::Thinking {
                text: String::new(),
                token: ThinkingToken::Encrypted {
                    encrypted_content: "enc-blob".into(),
                    summary: vec![json!({ "type": "summary_text", "text": "plan" })],
                },
            }]),
        ];
        let mut parent = thinking.clone();
        parent.push(Message::user("继续"));

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        // The thinking credentials AND the trailing user turn survive verbatim.
        assert_eq!(side.messages.len(), thinking.len() + 2);
        for (snapshot_message, parent_message) in side.messages.iter().zip(&thinking) {
            assert_eq!(snapshot_message, parent_message);
        }
        assert_eq!(side.messages[thinking.len()], parent[thinking.len()]);
        assert_eq!(side.messages.last().unwrap().role, Role::Assistant);
        assert_eq!(
            side.messages.last().unwrap(),
            &Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
    }

    /// A URL is not conversation content: handing it to the provider lets it be
    /// fetched implicitly, which is exactly the external read a side must never
    /// perform. The parent's own copy must stay byte-identical. The parent here
    /// ends on an assistant message, so the user turn with the URL survives
    /// verbatim and no handoff bridge is appended.
    #[test]
    fn side_snapshot_never_exports_url_media_or_mutates_parent() {
        let parent = Session::from_messages(vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Image {
                    source: ImageSource::Url("https://invalid.test/a.png".into()),
                    detail: ImageDetail::High,
                    path: Some("private.png".into()),
                }],
            },
            Message::assistant(vec![ContentBlock::Text("收到".into())]),
        ]);
        let before = serde_json::to_vec(parent.messages()).unwrap();

        let side = snapshot_for_side(&parent).unwrap();

        assert_eq!(
            serde_json::to_vec(parent.messages()).unwrap(),
            before,
            "taking a snapshot must never rewrite the parent"
        );
        assert!(
            matches!(&side.messages[0].content[0],
                ContentBlock::Text(text) if text.contains("图片内容未包含")),
            "a URL image must become an explicit text marker: {:?}",
            side.messages[0].content
        );
    }

    /// The same rule applies inside a paired tool result, while bytes the parent
    /// already embedded stay usable for the model. The round-trip is followed by
    /// an assistant answer so it stays internal (a *trailing* round-trip is kept
    /// and bridged, see `snapshot_keeps_trailing_completed_tool_round_trip_with_handoff`).
    #[test]
    fn side_snapshot_sanitizes_nested_media_and_keeps_embedded_bytes() {
        let parent = Session::from_messages(vec![
            Message::user("看这两张图"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![
                    ContentBlock::Image {
                        source: ImageSource::Url("https://invalid.test/nested.png".into()),
                        detail: ImageDetail::High,
                        path: Some("nested.png".into()),
                    },
                    ContentBlock::Image {
                        source: ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: "iVBORw0KGgo=".into(),
                        },
                        detail: ImageDetail::High,
                        path: Some("inline.png".into()),
                    },
                ],
                is_error: false,
            }]),
            Message::assistant(vec![ContentBlock::Text("我已经看过这两张图".into())]),
        ]);

        let side = snapshot_for_side(&parent).unwrap();

        let ContentBlock::ToolResult { content, .. } = &side.messages[2].content[0] else {
            panic!("the paired tool result must survive as evidence");
        };
        assert!(matches!(&content[0], ContentBlock::Text(text) if text.contains("图片内容未包含")));
        match &content[1] {
            ContentBlock::Image { source, path, .. } => {
                assert!(matches!(source, ImageSource::Base64 { .. }));
                assert_eq!(*path, None, "a base64 image must lose its re-read path");
            }
            other => panic!("embedded base64 must stay usable, got {other:?}"),
        }
    }

    #[test]
    fn side_snapshot_rejects_empty_and_unpaired_only_history() {
        assert_eq!(
            snapshot_for_side(&Session::new()),
            Err(SideContextError::EmptyHistory)
        );

        // The orphan `tool_use` is dropped by `forkable_messages`, leaving an
        // empty prefix.
        let session = Session::from_messages(vec![Message::assistant(vec![tool_use("t1")])]);
        assert_eq!(
            snapshot_for_side(&session),
            Err(SideContextError::EmptyHistory)
        );
    }

    #[test]
    fn side_system_prompt_appends_policy_after_parent_rules() {
        let parent = "项目规则：先读 AGENTS.md。\n\n# Skills\n- brainstorming";

        let prompt = side_system_prompt(Some(parent));

        assert!(
            prompt.starts_with(parent),
            "parent prompt must stay first and unmodified, got: {prompt}"
        );
        assert!(prompt.ends_with(&side_system_prompt(None)));
        assert!(prompt.contains("# Skills"), "skills text must survive");
        assert!(
            prompt.len() > parent.len(),
            "policy must be appended, not replace the parent"
        );
    }

    /// A host that holds a finished parent `AgentConfig` must not run the side
    /// with that prompt verbatim: it says "you own this task", and the model then
    /// continues the main session's work.
    #[test]
    fn side_agent_config_appends_the_policy_to_a_finished_parent_config() {
        let parent = AgentConfig {
            model: "parent-model".into(),
            system_prompt: Some("你是主会话的助手，负责推进当前任务。".into()),
            ..Default::default()
        };

        let side = side_agent_config(&parent);

        let prompt = side.system_prompt.as_deref().unwrap();
        assert!(
            prompt.starts_with("你是主会话的助手，负责推进当前任务。"),
            "the parent prompt must be preserved verbatim, got: {prompt}"
        );
        assert!(
            prompt.contains(SIDE_SYSTEM_POLICY),
            "the read-only policy must be appended, got: {prompt}"
        );
        assert!(
            prompt.ends_with(SIDE_BOUNDARY),
            "the boundary declaration must be the tail so nothing can displace it"
        );
        // Everything else is inherited untouched.
        assert_eq!(side.model, parent.model);
        assert_eq!(side.compact_threshold, parent.compact_threshold);
        // The parent value is not mutated: a side must never reach into the
        // config the main session keeps running on.
        assert_eq!(
            parent.system_prompt.as_deref(),
            Some("你是主会话的助手，负责推进当前任务。")
        );
    }

    /// Calling it on an already-prepared side prompt must not stack the policy.
    #[test]
    fn side_agent_config_does_not_stack_the_policy() {
        let once = AgentConfig {
            system_prompt: Some(side_system_prompt(Some("parent rules"))),
            ..Default::default()
        };

        let twice = side_agent_config(&once);

        assert_eq!(
            twice.system_prompt, once.system_prompt,
            "an already-prepared prompt must be left exactly as it is"
        );
    }

    #[test]
    fn side_agent_config_works_without_a_parent_prompt() {
        let parent = AgentConfig {
            system_prompt: None,
            ..Default::default()
        };

        let side = side_agent_config(&parent);

        let prompt = side.system_prompt.as_deref().unwrap();
        assert!(prompt.contains(SIDE_SYSTEM_POLICY));
        assert!(prompt.ends_with(SIDE_BOUNDARY));
        assert_eq!(prompt, policy_and_boundary_suffix());
    }

    #[test]
    fn side_system_prompt_uses_policy_alone_without_parent_rules() {
        let policy = side_system_prompt(None);

        assert!(!policy.trim().is_empty());
        for required in [
            "只读",
            "文件",
            "Git",
            "配置",
            "权限",
            "外部状态",
            "子 agent",
            "回到主会话",
        ] {
            assert!(
                policy.contains(required),
                "policy must mention {required}, got: {policy}"
            );
        }
        assert_eq!(side_system_prompt(Some("")), policy);
        assert_eq!(side_system_prompt(Some("  \n ")), policy);
    }

    #[test]
    fn snapshot_does_not_end_with_user_boundary_or_trailing_unanswered_user() {
        let mut session = Session::new();
        session.push(Message::user("first question"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "first answer".into(),
        )]));
        session.push(Message::user("in-flight parent question"));

        let snap = snapshot_for_side(&session).expect("snapshot");
        // The unanswered parent question survives; only the handoff bridge is added.
        assert_eq!(snap.messages.len(), 4);
        assert_eq!(snap.messages[2], Message::user("in-flight parent question"));
        assert_ne!(snap.messages.last().unwrap().role, Role::User);
        assert_eq!(
            snap.messages.last().unwrap(),
            &Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );

        // 模拟首问入栈：不应出现连续两条 Role::User
        let mut with_question = snap.messages.clone();
        with_question.push(Message::user("side question"));
        for pair in with_question.windows(2) {
            assert_ne!(
                pair[0].role, pair[1].role,
                "adjacent messages must alternate roles"
            );
        }
    }

    #[test]
    fn side_agent_config_includes_boundary_and_policy_in_system_prompt() {
        let cfg = side_agent_config(&AgentConfig::default());
        let prompt = cfg.system_prompt.clone().expect("system prompt");
        assert!(prompt.contains(SIDE_SYSTEM_POLICY));
        assert!(prompt.contains(SIDE_BOUNDARY));
        let again = side_agent_config(&cfg);
        assert_eq!(again.system_prompt, cfg.system_prompt);
    }

    /// A side conversation never inherits persistent mode: both the controller
    /// and the process-level gate are cleared by `side_agent_config`.
    #[test]
    fn side_agent_config_clears_persistent_mode() {
        let controller =
            crate::PersistentModeController::new(crate::PersistentBudgetConfig::default());
        controller.set_enabled(true);
        let parent = AgentConfig {
            persistent_mode: Some(controller),
            persistent_mode_gate: Some(std::sync::Arc::new(|| true)),
            ..Default::default()
        };

        let side = side_agent_config(&parent);

        assert!(
            side.persistent_mode.is_none(),
            "a side conversation must not inherit the parent controller"
        );
        assert!(
            side.persistent_mode_gate.is_none(),
            "a side conversation must not inherit the parent gate"
        );
    }

    /// Mid-turn during a second tool call: the in-flight `t2` is dropped by
    /// `forkable_messages`, the completed `t1` round-trip stays intact, and a
    /// handoff assistant message closes the tail so the side question alternates.
    #[test]
    fn snapshot_keeps_completed_tool_round_trips_before_in_flight_call() {
        let parent = vec![
            Message::user("read the file"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
            Message::assistant(vec![tool_use("t2")]),
        ];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 4);
        assert_eq!(&side.messages[..3], &parent[..3]);
        assert_eq!(
            side.messages[3],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
    }

    /// A completed tool round-trip at the tail (model thinking on the tool
    /// result) is kept verbatim and followed by the handoff assistant message.
    #[test]
    fn snapshot_keeps_trailing_completed_tool_round_trip_with_handoff() {
        let parent = vec![
            Message::user("now check it"),
            Message::assistant(vec![tool_use("t1")]),
            Message::tool_results(vec![tool_result("t1")]),
        ];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 4);
        assert_eq!(&side.messages[..3], &parent[..3]);
        assert_eq!(
            side.messages[3],
            Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
    }

    /// `Role::System` is not reachable from any production host, but
    /// `Message::system` + `Session::push` are public, so the "snapshot always
    /// ends on an assistant message" invariant has to hold for this shape too:
    /// the handoff bridge is appended after the system tail.
    #[test]
    fn snapshot_bridges_a_system_tail_so_the_invariant_holds() {
        let parent = vec![Message::user("q1"), Message::system("late system note")];

        let side = snapshot_for_side(&Session::from_messages(parent.clone())).unwrap();

        assert_eq!(side.messages.len(), 3);
        assert_eq!(&side.messages[..2], &parent[..2]);
        assert_eq!(
            side.messages.last().unwrap(),
            &Message::assistant(vec![ContentBlock::Text(SIDE_SNAPSHOT_HANDOFF.into())])
        );
        assert_eq!(side.messages.last().unwrap().role, Role::Assistant);
    }

    /// Once the snapshot is followed by the first side question, the sequence of
    /// roles the provider actually sees (via the Anthropic mapping
    /// `User | Tool -> "user"`, `Assistant -> "assistant"`) must never repeat a
    /// role back to back. Mirrors
    /// `crates/yi-agent-llm/src/anthropic/types.rs::role_label`.
    #[test]
    fn snapshot_alternation_survives_anthropic_mapping() {
        fn wire_role(role: Role) -> &'static str {
            match role {
                Role::User | Role::Tool => "user",
                Role::Assistant => "assistant",
                Role::System => "system",
            }
        }

        let shapes: Vec<Vec<Message>> = vec![
            // Ends on a clean assistant.
            vec![
                Message::user("q1"),
                Message::assistant(vec![ContentBlock::Text("a1".into())]),
            ],
            // Ends on an unanswered user question.
            vec![
                Message::user("q1"),
                Message::assistant(vec![ContentBlock::Text("a1".into())]),
                Message::user("q2"),
            ],
            // Ends on a tool round-trip.
            vec![
                Message::user("q1"),
                Message::assistant(vec![ContentBlock::Text("a1".into())]),
                Message::user("q2"),
                Message::assistant(vec![tool_use("t1")]),
                Message::tool_results(vec![tool_result("t1")]),
            ],
            // First turn only: a single user prompt.
            vec![Message::user("q1")],
            // First tool call still in flight.
            vec![
                Message::user("q1"),
                Message::assistant(vec![tool_use("t1")]),
            ],
            // Mid-way through several tool rounds: an earlier completed round
            // stays, the second call is still in flight.
            vec![
                Message::user("q1"),
                Message::assistant(vec![tool_use("t1")]),
                Message::tool_results(vec![tool_result("t1")]),
                Message::assistant(vec![tool_use("t2")]),
            ],
        ];

        for parent in shapes {
            let mut sequence = snapshot_for_side(&Session::from_messages(parent))
                .expect("shape must keep inheritable history")
                .messages;
            sequence.push(Message::user("side question"));

            let wire: Vec<&str> = sequence.iter().map(|m| wire_role(m.role)).collect();
            for pair in wire.windows(2) {
                assert_ne!(
                    pair[0], pair[1],
                    "adjacent provider turns must alternate roles, sequence was {wire:?}"
                );
            }
        }
    }
}
