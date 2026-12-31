use std::path::PathBuf;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// 一张卡片 = 一个需求 = 一对 spec + plan 文件。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CardId(pub String);

impl CardId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl std::fmt::Display for CardId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 卡片种类。缺省（含旧状态文件）为实现卡。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    #[default]
    Implementation,
    /// 只做分支合并，不跑会话、不写代码。
    Merge,
}

/// 卡片状态。
///
/// 这里**不再**记录「谁在占并发槽位」——并发按宿主上报的活会话计（见
/// `yi_agent_kanban_runner::service`），与卡片状态解耦。一张卡被标了
/// `Done` 但会话还开着，它仍然占名额，因为它确实还在烧 token。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardState {
    /// 已决定要做，但 spec/plan 还没写出来；不进会话。
    PreQueued,
    Queued,
    Running,
    NeedsYou,
    AwaitingMerge,
    /// 用户已确认合并，等本项目的合并名额。只有 `merge-request` 能把卡置到这里，
    /// 也只有它意味着「可以合」。daemon 在名额空时把它推进到 `Running` 并追一回合。
    MergeQueued,
    Failed,
    Done,
    Cancelled,
}

impl CardState {
    /// 终态：不再有任何自动推进。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            CardState::Done | CardState::Failed | CardState::Cancelled
        )
    }

    /// 状态迁移合法性。
    ///
    /// 写状态的是**模型**（`yi-agent kanban state`），它有上下文；整张迁移表
    /// 只会在正当场景上挡住它（历史上就有「卡还在 queued 但活儿已经做完」）。
    /// 唯一保留的规则是**终态不可复活**：那是一条承诺，复活它等于让看板撒谎。
    pub fn can_transition_to(self, next: CardState) -> bool {
        !self.is_terminal() && self != next
    }
}

/// 队列中的一张卡片。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: CardId,
    pub spec_path: PathBuf,
    pub plan_path: PathBuf,
    pub state: CardState,
    pub enqueued_at: DateTime<Local>,
    /// 排序键：越小越靠前。手动插队会把它压到当前最小值之下（因此可为负）。
    pub order: i64,
    /// 该卡片会话要跑在哪个 worktree。入队时为 `None`；插件在启动前用
    /// `git worktree add` 预建好目录再填入。旧状态文件没有此字段 → 反序列化为 `None`。
    #[serde(default)]
    pub workdir: Option<PathBuf>,
    /// 该卡片启动后 daemon 给它的根任务 id。用它向 daemon 查这张卡片跑完没有，
    /// 完成的卡片让出并发名额。旧状态文件没有此字段 → 反序列化为 `None`。
    #[serde(default)]
    pub task_id: Option<String>,
    /// 卡片会话在 app-server 里的 thread id。启动后回填。
    #[serde(default)]
    pub thread_id: Option<String>,
    /// 提出这张卡的**讨论会话**。与 `thread_id`（跑这张卡的执行会话）语义不同，
    /// 故不复用后者：`thread_id` 会被调度器的 `mark_running` 覆写成执行会话，
    /// 复用它会让溯源线在提升/开跑时断掉。旧 board.json 缺此字段 → `None`。
    #[serde(default)]
    pub origin_thread_id: Option<String>,
    /// 卡片种类；旧状态文件没有此字段 → 实现卡。
    #[serde(default)]
    pub kind: CardKind,
    /// 合并卡的源分支。
    #[serde(default)]
    pub source_ref: Option<String>,
    /// 合并卡的目标分支。
    #[serde(default)]
    pub base_ref: Option<String>,
    /// 自动派生时指向配对的实现卡。
    #[serde(default)]
    pub origin_card: Option<CardId>,
    /// 已归档：隐藏但仍保留在 board.json 里。旧状态文件缺字段 → false。
    #[serde(default)]
    pub archived: bool,
    /// 进入终态（done/failed/cancelled）的时刻；供宽限期自动归档判断。
    #[serde(default)]
    pub terminal_at: Option<DateTime<Local>>,
    /// 这张卡**为什么**落到当前状态：启动失败时就是宿主回报的 `error`
    /// （spec §4.6「失败 → 卡 `failed`（原因取 `error`）」）。
    ///
    /// 落盘并经 `list` 暴露，人才答得出「这张卡为什么失败」——只写日志的话，
    /// 重启一次就没有任何地方能查。旧状态文件没有此字段 → `None`。
    #[serde(default)]
    pub detail: Option<String>,
    /// 展示标题。预排队卡在创建时定下；正式卡为 `None`（标题由 spec_path 派生）。
    #[serde(default)]
    pub title: Option<String>,
    /// 进入合并队列的时刻。FIFO 的唯一依据；退出队列即清空。
    /// 旧状态文件没有此字段 → `None`。
    #[serde(default)]
    pub merge_queued_at: Option<DateTime<Local>>,
    /// 手动置顶合并队列的优先级：越小越靠前（可为负），`None` 表示未置顶。
    /// 退队或重新入队时清空；旧版 board.json 缺失此字段时默认 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_priority: Option<i64>,
    /// 本卡启动前必须已进入 `Done`（开发完成并合入）的同项目前置卡片 ID 列表。
    ///
    /// 顺序稳定且无重复；阻塞态一律从它**实时派生**，不新增 `CardState` 枚举值——
    /// 多一个状态就多一处要级联更新的地方，而「在等谁」本来就能从这张表算出来。
    ///
    /// 空表不落盘：绝大多数卡没有依赖，`skip_serializing_if` 让旧形状完全不变。
    /// 旧版 board.json 缺失此字段时反序列化为空数组。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<CardId>,
    /// 用户在自动合并开启期间手动取消合并后置 `true`，daemon 不再自动将其拉回合并队列。
    /// 手动再次请求合并或重新进入 `Running` 开发后清零。旧版 board.json 缺失时默认 `false`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_merge_opt_out: bool,
}

/// `skip_serializing_if` 谓词：`false` 不落盘，旧形状保持不变。
fn is_false(value: &bool) -> bool {
    !*value
}

impl Card {
    /// 入队：记下时刻，FIFO 靠它排序；新入队清除任何旧的手动置顶优先级。
    pub fn mark_merge_queued(&mut self, at: DateTime<Local>) {
        self.merge_queued_at = Some(at);
        self.merge_priority = None;
    }

    /// 退队：时刻与置顶优先级一并清掉，免得退队后又被当成高优先候选。
    pub fn clear_merge_queued(&mut self) {
        self.merge_queued_at = None;
        self.merge_priority = None;
    }

    /// 退回队列时原样恢复入队时刻与置顶优先级（例如 busy 退队不掉顺位）。
    pub fn restore_merge_queued(&mut self, at: Option<DateTime<Local>>, priority: Option<i64>) {
        self.merge_queued_at = at;
        self.merge_priority = priority;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表驱动用例：`(case 名, 驱动闭包)`，失败消息必须带上 case 名。
    type CaseFn = (&'static str, fn(&str));

    /// 旧版 `board.json` 缺字段时必须正常反序列化并回落到默认值，不得整份解析失败。
    /// 每条 case 的断言消息都带 case 名，失败时能直接定位是哪一类旧文件。
    #[test]
    fn legacy_board_json_without_new_fields_defaults_safely() {
        const BASE_CARD: &str = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
        let cases: &[CaseFn] = &[
            (
                "archive/detail/title/origin_thread/depends_on omitted",
                |name| {
                    let card: Card = serde_json::from_str(BASE_CARD).unwrap();
                    assert!(!card.archived, "case `{name}`: archived 必须回 false");
                    assert_eq!(
                        card.terminal_at, None,
                        "case `{name}`: terminal_at 必须回 None"
                    );
                    assert_eq!(card.detail, None, "case `{name}`: detail 必须回 None");
                    assert_eq!(card.title, None, "case `{name}`: title 必须回 None");
                    assert_eq!(
                        card.origin_thread_id, None,
                        "case `{name}`: origin_thread_id 必须回 None"
                    );
                    assert!(
                        card.depends_on.is_empty(),
                        "case `{name}`: depends_on 必须回空表"
                    );
                    let serialized = serde_json::to_string(&card).unwrap();
                    assert!(
                        !serialized.contains("depends_on"),
                        "case `{name}`: 空依赖不得落盘: {serialized}"
                    );
                },
            ),
            ("kind/source_ref/origin_card omitted", |name| {
                let json = r#"{"cards":[{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md",
                    "state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}],
                    "next_order":1}"#;
                let board: crate::board::Board = serde_json::from_str(json).unwrap();
                let card = board.get(&CardId::new("a")).unwrap();
                assert_eq!(
                    card.kind,
                    CardKind::Implementation,
                    "case `{name}`: kind 必须回实现卡"
                );
                assert_eq!(
                    card.source_ref, None,
                    "case `{name}`: source_ref 必须回 None"
                );
                assert_eq!(
                    card.origin_card, None,
                    "case `{name}`: origin_card 必须回 None"
                );
            }),
            ("merge_queued_at omitted reads as not queued", |name| {
                let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"awaiting_merge","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
                let card: Card = serde_json::from_str(json).unwrap();
                assert_eq!(
                    card.merge_queued_at, None,
                    "case `{name}`: 旧 board.json 无 merge 队列字段必须读作 None"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    /// 判词、依赖与合并队列时间都要落盘：daemon 重启后仍答得出「为什么失败 / 在等谁」。
    #[test]
    fn card_payload_fields_survive_a_serialization_round_trip() {
        const BASE_CARD: &str = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
        let cases: &[CaseFn] = &[
            ("detail", |name| {
                let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"failed","enqueued_at":"2026-10-01T00:00:00+08:00","order":0,"detail":"worktree not found"}"#;
                let card: Card = serde_json::from_str(json).unwrap();
                assert_eq!(
                    card.detail.as_deref(),
                    Some("worktree not found"),
                    "case `{name}`: detail must decode"
                );
                let back: Card =
                    serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
                assert_eq!(
                    back.detail.as_deref(),
                    Some("worktree not found"),
                    "case `{name}`: detail must round-trip"
                );
            }),
            ("depends_on", |name| {
                let json = r#"{"id":"b","spec_path":"b.spec.md","plan_path":"b.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":1,"depends_on":["a"]}"#;
                let card: Card = serde_json::from_str(json).unwrap();
                assert_eq!(
                    card.depends_on,
                    vec![CardId::new("a")],
                    "case `{name}`: depends_on must decode"
                );
                let back: Card =
                    serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
                assert_eq!(
                    back.depends_on,
                    vec![CardId::new("a")],
                    "case `{name}`: depends_on must round-trip"
                );
            }),
            ("merge_queued_at mark and clear", |name| {
                use chrono::TimeZone;
                let mut card: Card = serde_json::from_str(BASE_CARD).unwrap();
                card.mark_merge_queued(Local.with_ymd_and_hms(2026, 10, 31, 9, 0, 0).unwrap());
                let mut back: Card =
                    serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
                assert!(
                    back.merge_queued_at.is_some(),
                    "case `{name}`: merge_queued_at must round-trip"
                );
                back.clear_merge_queued();
                assert_eq!(
                    back.merge_queued_at, None,
                    "case `{name}`: clear_merge_queued must reset it"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    #[test]
    fn any_non_terminal_state_may_move_to_any_other() {
        use CardState::*;
        let live = [PreQueued, Queued, Running, NeedsYou, AwaitingMerge];
        for from in live {
            for to in live {
                if from == to {
                    assert!(
                        !from.can_transition_to(to),
                        "{from:?} -> {to:?} must be rejected"
                    );
                } else {
                    assert!(
                        from.can_transition_to(to),
                        "{from:?} -> {to:?} must be allowed"
                    );
                }
            }
            assert!(from.can_transition_to(Done), "{from:?} -> Done");
            assert!(from.can_transition_to(Failed), "{from:?} -> Failed");
            assert!(from.can_transition_to(Cancelled), "{from:?} -> Cancelled");
        }
        // 预排队卡可以提升为 Queued（同一张迁移表的具体入口）。
        assert!(PreQueued.can_transition_to(Queued));
    }

    /// 终态是给用户的承诺：复活一张 done 的卡等于让看板撒谎。
    #[test]
    fn a_terminal_state_never_revives() {
        use CardState::*;
        for from in [Done, Failed, Cancelled] {
            for to in [
                PreQueued,
                Queued,
                Running,
                NeedsYou,
                AwaitingMerge,
                Done,
                Failed,
                Cancelled,
            ] {
                assert!(
                    !from.can_transition_to(to),
                    "{from:?} -> {to:?} must be rejected"
                );
            }
        }
    }

    #[test]
    fn terminal_states_are_done_failed_cancelled() {
        assert!(CardState::Done.is_terminal());
        assert!(CardState::Failed.is_terminal());
        assert!(CardState::Cancelled.is_terminal());
        assert!(!CardState::AwaitingMerge.is_terminal());
        assert!(!CardState::NeedsYou.is_terminal());
    }

    #[test]
    fn merge_queued_is_a_distinct_state_that_is_not_terminal() {
        assert_ne!(CardState::MergeQueued, CardState::AwaitingMerge);
        assert!(!CardState::MergeQueued.is_terminal());
        assert!(CardState::AwaitingMerge.can_transition_to(CardState::MergeQueued));
        assert!(CardState::MergeQueued.can_transition_to(CardState::AwaitingMerge));
    }

    #[test]
    fn auto_merge_opt_out_defaults_false_and_skips_serializing_when_false() {
        const BASE: &str = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"awaiting_merge","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
        let mut card: Card = serde_json::from_str(BASE).unwrap();
        assert!(!card.auto_merge_opt_out);
        let serialized = serde_json::to_string(&card).unwrap();
        assert!(!serialized.contains("auto_merge_opt_out"));

        card.auto_merge_opt_out = true;
        let serialized_true = serde_json::to_string(&card).unwrap();
        assert!(serialized_true.contains(r#""auto_merge_opt_out":true"#));
        let roundtripped: Card = serde_json::from_str(&serialized_true).unwrap();
        assert!(roundtripped.auto_merge_opt_out);
    }

    #[test]
    fn merge_priority_defaults_to_none_and_omits_when_unset() {
        let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"merge_queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
        let card: Card = serde_json::from_str(json).unwrap();
        assert_eq!(card.merge_priority, None);
        let serialized = serde_json::to_string(&card).unwrap();
        assert!(
            !serialized.contains("merge_priority"),
            "None merge_priority must not be serialized: {serialized}"
        );
    }

    #[test]
    fn merge_priority_round_trips_and_clears_with_queue_helpers() {
        let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"merge_queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0,"merge_priority":-2}"#;
        let mut card: Card = serde_json::from_str(json).unwrap();
        assert_eq!(card.merge_priority, Some(-2));
        let back: Card = serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
        assert_eq!(back.merge_priority, Some(-2));

        let now = chrono::Local::now();
        card.mark_merge_queued(now);
        assert_eq!(card.merge_queued_at, Some(now));
        assert_eq!(card.merge_priority, None);

        card.restore_merge_queued(Some(now), Some(-3));
        assert_eq!(card.merge_queued_at, Some(now));
        assert_eq!(card.merge_priority, Some(-3));

        card.clear_merge_queued();
        assert_eq!(card.merge_queued_at, None);
        assert_eq!(card.merge_priority, None);
    }
}
