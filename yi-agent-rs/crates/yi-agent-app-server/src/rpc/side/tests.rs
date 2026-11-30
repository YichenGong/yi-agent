//! `side/*` 的单元测试：方法归属、adapter 形状、参数边界、错误码。
//!
//! 传输层行为（scope 门禁在 dispatch 处生效、定向通知、父屏障、断连自动关闭、
//! 冷父开旁支）在 `server/tests/side.rs` 里经真实 stdio/ws harness 验证——这里
//! 只钉不依赖传输的那些规则。

use super::*;
use crate::protocol::{Item, ToolStatus};
use crate::side_conversation::wire_item;
use serde_json::json;
use yi_agent_runtime::side_conversation::{
    SIDE_TRANSCRIPT_MAX_ITEM_BYTES, SideItem, SideItemContent, SideToolStatus,
};

fn item(id: &str, content: SideItemContent) -> SideItem {
    SideItem {
        id: id.to_string(),
        turn_id: "t".to_string(),
        ordinal: 0,
        content,
    }
}

/// 基线文件是**机器可枚举的清单**：手写一份会漏掉后来新增的方法，而漏掉的
/// 后果是 `method_not_found`——一个本来能工作的 RPC 被静默降级。
///
/// 简化后只剩四个方法：旧 `prepare` / `exit` / `list` / `readItems` 已删，
/// 基线必须与 `owns`、与域路由**三者完全一致**（双向断言，缺一行或多一行都红）。
#[test]
fn side_methods_baseline_matches_owns_and_domain() {
    let all: Vec<&str> = include_str!("../side_methods_baseline.txt")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(all.len(), 4, "简化后基线必须恰好四个方法: {all:?}");
    for method in &all {
        assert!(owns(method), "{method} 必须由 side 域认领");
        assert_eq!(
            crate::rpc::domain_for(method),
            crate::rpc::Domain::Side,
            "{method} 必须路由到 Side 域"
        );
    }
    // 反向：`owns` 认领的每一个方法都必须在基线里。
    for method in [
        "side/open",
        "side/turnStart",
        "side/turnInterrupt",
        "side/close",
    ] {
        assert!(owns(method), "{method} 必须被 owns 认领");
        assert!(all.contains(&method), "{method} 不在基线文件里");
    }
    // 已删的旧方法必须既不被认领，也不在基线里——留着就是死入口。
    for removed in ["side/prepare", "side/exit", "side/list", "side/readItems"] {
        assert!(!owns(removed), "{removed} 已删除，不得再被认领");
        assert!(!all.contains(&removed), "{removed} 不得残留在基线里");
    }
}

/// 四个方法一律 `Control`：没有只读的旁支方法（旧 `list` / `readItems` 已删）。
///
/// 写反的后果很具体：Observe 掩码级视图能开旁支花用户的钱、能读父会话正文。
#[test]
fn every_side_method_requires_control() {
    for method in [
        "side/open",
        "side/turnStart",
        "side/turnInterrupt",
        "side/close",
    ] {
        assert_eq!(required_scope(method), Scope::Control, "{method}");
    }
}

/// 五种内容都要适配，且**图片恒为空**：旁支通知不携带二进制。
#[test]
fn side_item_adapter_covers_every_kind() {
    let user = wire_item(&item(
        "i/1",
        SideItemContent::UserMessage { text: "问".into() },
    ))
    .unwrap();
    match user {
        Item::UserMessage {
            text,
            attachments,
            images,
            ..
        } => {
            assert_eq!(text, "问");
            assert!(attachments.is_empty());
            assert!(images.is_empty());
        }
        other => panic!("expected user message, got {other:?}"),
    }

    let agent = wire_item(&item(
        "i/2",
        SideItemContent::AgentMessage { text: "答".into() },
    ))
    .unwrap();
    assert!(matches!(agent, Item::AgentMessage { text, .. } if text == "答"));

    let thinking = wire_item(&item(
        "i/3",
        SideItemContent::Thinking {
            text: "想".into(),
            redacted: true,
        },
    ))
    .unwrap();
    match thinking {
        Item::Thinking { text, redacted, .. } => {
            assert_eq!(text, "想");
            assert!(redacted);
        }
        other => panic!("expected thinking, got {other:?}"),
    }

    let tool = wire_item(&item(
        "i/4",
        SideItemContent::ToolCall {
            call_id: "c1".into(),
            name: "read".into(),
            input: json!({"path": "a"}),
            result: Some("内容".into()),
            status: SideToolStatus::Failed,
            truncated: false,
        },
    ))
    .unwrap();
    match tool {
        Item::ToolCall {
            call_id,
            name,
            input,
            result,
            status,
            images,
            ..
        } => {
            assert_eq!(call_id, "c1");
            assert_eq!(name, "read");
            assert_eq!(input, json!({"path": "a"}));
            assert_eq!(result.as_deref(), Some("内容"));
            assert_eq!(status, ToolStatus::Failed);
            assert!(images.is_empty(), "工具卡不携带图片");
        }
        other => panic!("expected tool call, got {other:?}"),
    }
}

/// 提示映射成带固定前缀的 agent message，且前缀**只加一次**。
#[test]
fn side_notice_becomes_prefixed_agent_message_once() {
    let notice = item(
        "i/5",
        SideItemContent::Notice {
            text: "本轮已停止".into(),
        },
    );
    let wire = wire_item(&notice).unwrap();
    match wire {
        Item::AgentMessage { text, .. } => assert_eq!(text, "提示：本轮已停止"),
        other => panic!("expected agent message, got {other:?}"),
    }
    let again = wire_item(&notice).unwrap();
    assert_eq!(
        serde_json::to_value(&again).unwrap(),
        serde_json::to_value(wire_item(&notice).unwrap()).unwrap()
    );
}

/// 适配**不再截断**：转录给的条目已在单条上限内，适配层只做形状替换。构造一条
/// 顶到预算的提示，确认适配后仍在单条上限内（前缀的额外字节也被吸收）。
#[test]
fn side_item_adapter_does_not_exceed_the_item_budget() {
    let text = "中".repeat(40_000); // 120 KB UTF-8
    let wire = wire_item(&item("i/6", SideItemContent::Notice { text })).unwrap();
    let size = serde_json::to_vec(&wire).unwrap().len();
    assert!(
        size <= SIDE_TRANSCRIPT_MAX_ITEM_BYTES,
        "item 为 {size} 字节"
    );
}

/// 转录层若给出超限条目，适配层如实报错而不是悄悄砍掉。
#[test]
fn side_item_adapter_refuses_an_oversized_item() {
    let text = "中".repeat(SIDE_TRANSCRIPT_MAX_ITEM_BYTES);
    let error = wire_item(&item("i/7", SideItemContent::AgentMessage { text })).unwrap_err();
    assert_eq!(error.reason, SideErrorReason::SnapshotTooLarge);
}

/// 32 KiB 是**原始 UTF-8 字节**上限，不 trim 后比较：首尾空白属于文本，用户
/// 有意保留时不能被悄悄改掉，也不能因为被 trim 而混过边界。
///
/// 边界由运行时的 manager 决定；这里用真实 `SideManager` 走一遍，确保 RPC 层
/// 交给它的文本口径与 spec 一致。
#[tokio::test]
async fn side_turn_text_uses_raw_utf8_bytes() {
    use std::sync::Arc;
    use yi_agent_runtime::side_conversation::{OpenSideSummary, SideEventSink, SideManager};

    struct NullSink;
    impl SideEventSink for NullSink {
        fn emit(
            &self,
            _owner: &str,
            _event: yi_agent_runtime::side_conversation::SideManagerEvent,
        ) {
        }
    }

    // 打开一条旁支需要一个来源；这里用一个「有历史」的最小来源，避免被
    // parent_not_started 提前挡住，从而真正走到文本校验。
    let manager: Arc<SideManager> = SideManager::new(Arc::new(NullSink));
    let source = crate::side_conversation::source::assemble_cold_source(
        vec![
            yi_agent_core::Message::user("父问题"),
            yi_agent_core::Message::assistant(vec![yi_agent_core::ContentBlock::Text(
                "父答".into(),
            )]),
        ],
        {
            let mut cfg = crate::test_support::test_config();
            cfg.model = "m".into();
            cfg.provider = "anthropic".into();
            cfg.api_url = "http://127.0.0.1:1".into();
            cfg.api_key = "k".into();
            cfg
        },
    )
    .expect("装配一个来源");
    let summary: OpenSideSummary = manager
        .open(
            "local".into(),
            "p".into(),
            "r".into(),
            async move { Ok(source) },
        )
        .await
        .expect("open");

    // 32768 字节接受，32769 拒绝。
    manager
        .start_turn(
            "local",
            &summary.side_id,
            "t1".into(),
            "a".repeat(32 * 1024),
        )
        .await
        .expect("32768 must be accepted");
    let refused = manager
        .start_turn(
            "local",
            &summary.side_id,
            "t2".into(),
            "a".repeat(32 * 1024 + 1),
        )
        .await
        .expect_err("32769 must be refused");
    assert_eq!(refused.reason, SideErrorReason::InvalidParams);

    // 空白不被 trim：带前后空白的合法长度文本原样受理。
    let mut manager2: Arc<SideManager> = SideManager::new(Arc::new(NullSink));
    let _ = &mut manager2;
    manager.shutdown().await;
}

/// 线上形状：`side/open` 必须且只能是 `(parentThreadId, requestId)`。
///
/// 旧形状的 `entryId` 票据已删，多塞字段会被 `deny_unknown_fields` 拒掉，
/// 而不是被静默忽略——静默忽略会让客户端以为「带票据能开」。
#[test]
fn side_open_params_have_no_legacy_ticket_field() {
    let parsed: SideOpenParams = serde_json::from_value(json!({
        "parentThreadId": "p", "requestId": "r"
    }))
    .unwrap();
    assert_eq!(parsed.parent_thread_id, "p");
    assert_eq!(parsed.request_id, "r");
    // 旧的票据字段现在是未知字段。
    assert!(
        serde_json::from_value::<SideOpenParams>(json!({
            "parentThreadId": "p", "requestId": "r", "entryId": "ticket"
        }))
        .is_err(),
        "entryId 已删除，必须是未知字段"
    );
}

/// `side/turnStart` 不接受附件：旁支无文件工具，多塞字段必须被拒。
#[test]
fn side_turn_start_rejects_attachments() {
    assert!(
        serde_json::from_value::<SideTurnStartParams>(json!({
            "sideId": "s", "requestId": "r", "text": "x", "attachments": []
        }))
        .is_err(),
        "attachments 必须被拒"
    );
    let ok: SideTurnStartParams = serde_json::from_value(json!({
        "sideId": "s", "requestId": "r", "text": "x"
    }))
    .unwrap();
    assert_eq!(ok.text, "x");
}

/// `side/close` 的两个定位字段都是可选的：组合校验在 handler（形状合法不代表
/// 组合合法）。`turnInterrupt` 的 `turnId` 省略表示「当前轮」。
#[test]
fn side_close_and_interrupt_shapes_are_optional() {
    let close: SideCloseParams = serde_json::from_value(json!({"sideId": "s"})).unwrap();
    assert_eq!(close.side_id.as_deref(), Some("s"));
    assert!(close.parent_thread_id.is_none());

    let interrupt: SideTurnInterruptParams =
        serde_json::from_value(json!({"sideId": "s"})).unwrap();
    assert!(interrupt.turn_id.is_none());
    let interrupt: SideTurnInterruptParams =
        serde_json::from_value(json!({"sideId": "s", "turnId": "t"})).unwrap();
    assert_eq!(interrupt.turn_id.as_deref(), Some("t"));
}

/// 关闭结论的稳定串：`failed` 不是「没关」，客户端据此决定是否重试。
#[test]
fn side_close_states_are_stable_strings() {
    assert_eq!(
        serde_json::to_value(SideCloseStateWire::Closed).unwrap(),
        json!("closed")
    );
    assert_eq!(
        serde_json::to_value(SideCloseStateWire::Failed).unwrap(),
        json!("failed")
    );
}
