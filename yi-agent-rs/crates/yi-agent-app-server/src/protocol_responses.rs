//! 第一层响应类型：`app-server` 自有、原先以裸 `serde_json::json!` 拼装的应答体。
//!
//! 本模块只做两件事：
//! 1. 给这些线上形状一个强类型**源头**（字段名 / casing / 可选语义写在这里）。
//! 2. `#[derive(TS)]` 导出到 `desktop/src/lib/generated/`，由 `just bindings-check` 保护。
//!
//! ## 与既有 `protocol.rs` 的分工
//!
//! `protocol.rs` 是 JSON-RPC 信封、通知与请求参数的家；本模块是「RPC 应答 / 参数结构」
//! 的家，由 `protocol.rs` 统一 `pub use`，调用方仍写 `crate::protocol::Xxx`。
//!
//! ## 线格式零破坏性变更（本模块的最高约束）
//!
//! 每个字段的 serde 标注都对应既有 `json!` 输出的**逐字节**形状：
//! - 服务端**总是**发出的键（哪怕值是 `null`）→ 不加 `skip_serializing_if`；
//! - 服务端**仅在存在时**发出的键（`role` / `avatar` / `error` / 压缩统计 / `prompt_total_tokens`
//!   / `pinned` / `etag` / `running_subagents`）→ 加 `skip_serializing_if = "Option::is_none"`；
//! - `i64` / `u64` / `usize` 一律显式 `#[ts(type = "number")]`（默认会生成 `bigint`）。
//!
//! ## 可选性（TS 的 `?`）为什么用 `Option<T>` 而不是 `#[ts(optional)]` on 非 Option
//!
//! ts-rs 11 的 `#[ts(optional)]` **要求字段类型本身是 `Option<T>`**（宏在编译期对字段类型
//! 做 `T: IsOption` 断言，否则直接编译失败）。因此「运行时总会发、但 TS 里应当是 `?`」的
//! 字段，本模块用 `Option<T>` 承载、**在构造时恒为 `Some(..)`** —— serde 对 `Some(x)`
//! 的序列化与裸 `x` 逐字节相同，从而同时满足「线上字节不变」与「TS 可选」。

use serde::Serialize;
use ts_rs::TS;

use crate::protocol::{AgentChild, AgentTraceRow, ThreadStatus};

/// `thread/status` 里 `permission_mode` 的线上取值。
///
/// 镜像 `crate::thread_store::ThreadMode`（lowercase enum）但显式实现 `TS`，供
/// `ThreadSummary::permission_mode` 以 `#[ts(inline)]` 内联成字面量联合
/// `"normal" | "yolo"`（与 `desktop/src/lib/threadPermissionMode.ts` 的 `ThreadMode` 同形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum ThreadModeWire {
    Normal,
    Yolo,
}

impl From<crate::thread_store::ThreadMode> for ThreadModeWire {
    fn from(mode: crate::thread_store::ThreadMode) -> Self {
        match mode {
            crate::thread_store::ThreadMode::Normal => Self::Normal,
            crate::thread_store::ThreadMode::Yolo => Self::Yolo,
        }
    }
}

/// 一条持久化的会话摘要（`thread/list` / `thread/listAll` 的成员项）。
///
/// 必须与 `server/thread_index.rs::thread_summary_json_with_status` 的既有输出逐键一致：
/// 除 `role` / `avatar` 外每个键都常发（缺失值为 `null`）。字段的可选性（TS `?`）对齐
/// 既有 `desktop/src/lib/protocol.ts` 的 `ThreadSummary`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadSummary {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    // 必填且可空：`title: string | null`。
    pub title: Option<String>,
    // 常发；`?` 只为对齐旧客户端「缺省按 normal 读」。内联成字面量联合。
    #[ts(as = "Option<ThreadModeWire>")]
    #[ts(optional)]
    #[ts(inline)]
    pub permission_mode: crate::thread_store::ThreadMode,
    #[ts(as = "Option<ThreadStatus>")]
    #[ts(optional)]
    pub status: ThreadStatus,
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub pinned: bool,
    // 常发（缺失即 null），TS 侧 `?`。值为 String 时可选；null 原样发出。
    #[ts(optional)]
    pub driver_project: Option<String>,
    #[ts(optional)]
    pub driver_ref: Option<String>,
    #[ts(optional = nullable)]
    pub model_ref: Option<String>,
    #[ts(optional = nullable)]
    pub tag: Option<String>,
    // 常发数字；TS 侧 `?: number | null`。
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub content_epoch: Option<u64>,
    #[ts(optional = nullable)]
    pub last_item_id: Option<String>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_read_at: Option<i64>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_completed_at: Option<i64>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_input_at: Option<i64>,
    // 仅合法组长发送该键。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub role: Option<String>,
    // 仅已设置头像时发送该键。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub avatar: Option<String>,
}

impl ThreadSummary {
    /// 从盘上 meta 构造线上摘要。与旧 `thread_summary_json_with_status` 同源：
    /// 状态由调用方给（`thread/listAll` 用快照，`thread/list` 用实时表）。
    pub(crate) fn from_meta(m: &crate::thread_store::ThreadMeta, status: ThreadStatus) -> Self {
        Self {
            thread_id: m.thread_id.clone(),
            cwd: m.cwd.clone(),
            model: m.model.clone(),
            created_at: m.created_at,
            updated_at: m.updated_at,
            title: m.title.clone(),
            permission_mode: m.permission_mode,
            status,
            pinned: m.pin_seq.is_some(),
            driver_project: m.driver_project.clone(),
            driver_ref: m.driver_ref.clone(),
            model_ref: m.model_ref.clone(),
            tag: m.tag.clone(),
            content_epoch: Some(m.content_epoch),
            last_item_id: m.last_item_id.clone(),
            last_read_at: Some(m.last_read_at),
            last_completed_at: Some(m.last_completed_at),
            last_input_at: Some(m.last_input_at),
            // 与旧实现一致：只有**合法**组长才发该键（排除卡片 worktree 里的假组长）。
            role: crate::thread_store::is_lead_meta(m).then(|| "lead".to_string()),
            avatar: m.avatar.clone(),
        }
    }
}

/// `thread/listAll` 的一个目录分组。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGroup {
    pub workspace: String,
    pub exists: bool,
    pub threads: Vec<ThreadSummary>,
    // 常发（数组）；`?` 只为对齐旧服务端「缺省视为无分组」。
    #[ts(as = "Option<Vec<SessionGroup>>")]
    #[ts(optional)]
    pub groups: Vec<SessionGroup>,
}

/// 一个 workspace 内的会话分组（纯视图层）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct SessionGroup {
    pub id: String,
    pub name: String,
    pub description: String,
    pub thread_ids: Vec<String>,
}

/// `thread/listAll` 命中 `ifNoneMatch` 时的分支：只回 `unchanged: true`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ListAllUnchanged {
    #[ts(type = "true")]
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub etag: Option<String>,
}

/// `thread/listAll` 的完整列表分支（`unchanged` 缺省或 false）。
///
/// 运行时仍由 `list_all.rs` 以 `serde_json::Value` 组装并据此计算 ETag（见 spec §3.1：
/// 强制走本结构有 ETag 漂移风险，故仅作为导出的契约形状 + 等价测试锚点）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ListAllFull {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "false")]
    pub unchanged: Option<bool>,
    pub groups: Vec<WorkspaceGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pinned: Option<Vec<ThreadSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub running_subagents: Option<usize>,
}

/// `thread/listAll` 的应答体：命中条件请求 → `unchanged`，否则 → 全量。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(untagged)]
pub enum ListAllResponse {
    Unchanged(ListAllUnchanged),
    Full(ListAllFull),
}

/// `workspace/list` 的单项。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct Workspace {
    pub path: String,
    pub exists: bool,
    /// 该目录被关联到的主根（canonical 绝对路径）；`null` / 缺省 = 顶层目录。
    #[ts(optional = nullable)]
    pub linked_to: Option<String>,
}

/// `thread/clear` 的参数（camelCase 请求参数）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadClearParams {
    pub thread_id: String,
}

/// `thread/clear` 的结果：空对象 `{}`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadClearResult {}

/// `thread/compact` 的参数（camelCase 请求参数）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactParams {
    pub thread_id: String,
}

/// `thread/compact` 的状态三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCompactStatus {
    Compacted,
    NotReduced,
    Failed,
}

/// `thread/compact` 的应答体。
///
/// 四个统计字段是**增量**的：只有 `compacted` 且服务端较新时才有，故全部
/// `skip_serializing_if` + 可选。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactResult {
    #[ts(inline)]
    pub status: ThreadCompactStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub before_messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub after_messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub before_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub after_tokens: Option<u64>,
}

/// `thread/diff/read` 的 `commit` / `path` 分支应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct DiffTextResult {
    pub unified_diff: String,
    pub truncated: bool,
}

/// `agent/children/list` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct AgentChildrenListResult {
    pub children: Vec<AgentChild>,
}

/// `agent/trace/read` 与 `agent/trace/watch` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceSnapshotResult {
    pub rows: Vec<AgentTraceRow>,
    // 与 `read_task_trace` 的 `i64` 返回值同型：不引入任何数值转换，字节不变。
    #[ts(type = "number")]
    pub high_water_id: i64,
}

/// `agent/cancel/preview` 的应答体：确认取消所需的 token 与它的有效期。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentCancelPreviewResult {
    pub confirmation_token: String,
    pub task_ids: Vec<String>,
    #[ts(type = "number")]
    pub expires_in_secs: u64,
}

/// 一轮落盘用量（`thread/readItems` / `thread/resume` 的 `usage` 字段）。
///
/// 镜像 `thread_store::turns::TurnUsage`（snake_case）。`cache_*` 缺省按 0；
/// `prompt_total_tokens` 缺失即省略。运行期 `read_items_result` 仍直接序列化
/// `TurnUsage`；本结构是导出的契约形状，二者由等价测试锁定（附录 A4）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireUsage {
    pub model: String,
    // 常发且 protocol.ts 标为必填。
    #[ts(type = "number")]
    pub input_tokens: u32,
    #[ts(type = "number")]
    pub output_tokens: u32,
    // 常发但 protocol.ts 标 `?`（旧数据可缺，读侧按 0）。
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_creation_input_tokens: Option<u32>,
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_read_input_tokens: Option<u32>,
    // 缺失即省略，protocol.ts 标 `?`。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub prompt_total_tokens: Option<u32>,
}

impl From<&crate::thread_store::TurnUsage> for WireUsage {
    fn from(u: &crate::thread_store::TurnUsage) -> Self {
        Self {
            model: u.model.clone(),
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cache_creation_input_tokens: Some(u.cache_creation_input_tokens),
            cache_read_input_tokens: Some(u.cache_read_input_tokens),
            prompt_total_tokens: u.prompt_total_tokens,
        }
    }
}

/// 会话累计用量（线形状，snake_case）。镜像 `thread_store::turns::UsageTotals`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireTotals {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    // 常发（缺失即 0）；`?` 仅供旧数据「只发前两项」时仍能读。
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_read_input_tokens: Option<u64>,
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_creation_input_tokens: Option<u64>,
}

impl From<&crate::thread_store::UsageTotals> for WireTotals {
    fn from(t: &crate::thread_store::UsageTotals) -> Self {
        Self {
            input_tokens: t.input_tokens,
            output_tokens: t.output_tokens,
            cache_read_input_tokens: Some(t.cache_read_input_tokens),
            cache_creation_input_tokens: Some(t.cache_creation_input_tokens),
        }
    }
}

/// 会话内所有 subagent 的累计用量（线形状，snake_case）。
///
/// 注意键名是 `cache_read_tokens`（不是 `cache_read_input_tokens`），与
/// `read_items_result` 的既有输出一致。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireSubagentTotals {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub cache_read_tokens: u64,
}

impl From<crate::protocol::SubagentTotals> for WireSubagentTotals {
    fn from(t: crate::protocol::SubagentTotals) -> Self {
        Self {
            input_tokens: t.input,
            output_tokens: t.output,
            cache_read_tokens: t.cache_read,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(id: &str) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: id.to_string(),
            cwd: "/w".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 2,
            title: Some("t".into()),
            permission_mode: crate::thread_store::ThreadMode::Yolo,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    /// 普通会话：`role` / `avatar` 两个键不出现，其余键全部出现（缺失为 null）。
    #[test]
    fn thread_summary_plain_matches_legacy_shape() {
        let m = meta("t1");
        let v = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Idle)).unwrap();
        assert!(v.get("role").is_none(), "普通会话不得发 role");
        assert!(v.get("avatar").is_none(), "未设头像不得发 avatar");
        for key in [
            "thread_id",
            "cwd",
            "model",
            "created_at",
            "updated_at",
            "title",
            "permission_mode",
            "status",
            "pinned",
            "driver_project",
            "driver_ref",
            "model_ref",
            "tag",
            "content_epoch",
            "last_item_id",
            "last_read_at",
            "last_completed_at",
            "last_input_at",
        ] {
            assert!(v.get(key).is_some(), "缺关键键: {key}");
        }
        assert_eq!(v["permission_mode"], json!("yolo"));
        assert_eq!(v["status"], json!("idle"));
        assert_eq!(v["pinned"], json!(false));
        assert_eq!(v["content_epoch"], json!(0));
        assert_eq!(v["title"], json!("t"));
        assert_eq!(v["model_ref"], json!(null));
    }

    /// **线格式快照守卫**：普通会话的完整 JSON 必须逐键等于旧
    /// `thread_summary_json_with_status` 的字面输出（含键序——它决定 ETag）。
    #[test]
    fn thread_summary_plain_full_wire_snapshot() {
        let m = meta("t1");
        let typed = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Idle)).unwrap();
        let legacy = json!({
            "thread_id": "t1",
            "cwd": "/w",
            "model": "m",
            "model_ref": null,
            "created_at": 1,
            "updated_at": 2,
            "last_input_at": 0,
            "title": "t",
            "permission_mode": "yolo",
            "pinned": false,
            "driver_project": null,
            "driver_ref": null,
            "tag": null,
            "status": "idle",
            "content_epoch": 0,
            "last_item_id": null,
            "last_read_at": 0,
            "last_completed_at": 0,
        });
        assert_eq!(typed, legacy);
        // ETag 的输入就是 `serde_json::to_vec(payload)`：字节必须完全一致。
        assert_eq!(
            serde_json::to_vec(&typed).unwrap(),
            serde_json::to_vec(&legacy).unwrap(),
            "ETag 输入字节必须不变"
        );
    }

    /// 组长 + 头像变体：两个键出现。
    #[test]
    fn thread_summary_lead_and_avatar_emit_optional_keys() {
        let mut m = meta("lead");
        m.role = Some("lead".into());
        m.avatar = Some("🧭".into());
        let v = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Running)).unwrap();
        assert_eq!(v["role"], json!("lead"));
        assert_eq!(v["avatar"], json!("🧭"));
    }

    #[test]
    fn session_group_uses_camel_case_thread_ids() {
        let g = SessionGroup {
            id: "g".into(),
            name: "n".into(),
            description: "d".into(),
            thread_ids: vec!["a".into()],
        };
        assert_eq!(
            serde_json::to_value(&g).unwrap(),
            json!({"id":"g","name":"n","description":"d","threadIds":["a"]})
        );
    }

    #[test]
    fn workspace_emits_linked_to_null_when_absent() {
        let w = Workspace {
            path: "/p".into(),
            exists: true,
            linked_to: None,
        };
        assert_eq!(
            serde_json::to_value(&w).unwrap(),
            json!({"path":"/p","exists":true,"linked_to":null})
        );
    }

    #[test]
    fn list_all_unchanged_branch() {
        let r = ListAllResponse::Unchanged(ListAllUnchanged {
            unchanged: true,
            etag: Some("v1:abc".into()),
        });
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"unchanged":true,"etag":"v1:abc"})
        );
    }

    #[test]
    fn list_all_full_branch_matches_json_shape() {
        let full = ListAllFull {
            unchanged: None,
            groups: vec![WorkspaceGroup {
                workspace: "/w".into(),
                exists: true,
                threads: vec![],
                groups: vec![],
            }],
            pinned: Some(vec![]),
            etag: Some("v1:abc".into()),
            running_subagents: Some(2),
        };
        let v = serde_json::to_value(ListAllResponse::Full(full)).unwrap();
        assert_eq!(
            v,
            json!({"groups":[{"workspace":"/w","exists":true,"threads":[],"groups":[]}],"pinned":[],"etag":"v1:abc","running_subagents":2})
        );
        assert!(v.get("unchanged").is_none(), "full 分支不得发 unchanged");
    }

    #[test]
    fn thread_compact_variants() {
        let compacted = ThreadCompactResult {
            status: ThreadCompactStatus::Compacted,
            error: None,
            before_messages: Some(6),
            after_messages: Some(2),
            before_tokens: Some(600),
            after_tokens: Some(200),
        };
        assert_eq!(
            serde_json::to_value(&compacted).unwrap(),
            json!({"status":"compacted","beforeMessages":6,"afterMessages":2,"beforeTokens":600,"afterTokens":200})
        );

        let not_reduced = ThreadCompactResult {
            status: ThreadCompactStatus::NotReduced,
            error: None,
            before_messages: None,
            after_messages: None,
            before_tokens: None,
            after_tokens: None,
        };
        assert_eq!(
            serde_json::to_value(&not_reduced).unwrap(),
            json!({"status":"not_reduced"})
        );

        let failed = ThreadCompactResult {
            status: ThreadCompactStatus::Failed,
            error: Some("boom".into()),
            before_messages: None,
            after_messages: None,
            before_tokens: None,
            after_tokens: None,
        };
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({"status":"failed","error":"boom"})
        );
    }

    #[test]
    fn diff_text_result_uses_camel_case() {
        let d = DiffTextResult {
            unified_diff: "x".into(),
            truncated: false,
        };
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            json!({"unifiedDiff":"x","truncated":false})
        );
    }

    #[test]
    fn agent_results_match_wire_keys() {
        let trace = AgentTraceSnapshotResult {
            rows: vec![],
            high_water_id: 7,
        };
        assert_eq!(
            serde_json::to_value(&trace).unwrap(),
            json!({"rows":[],"highWaterId":7})
        );
        let cancel = AgentCancelPreviewResult {
            confirmation_token: "tok".into(),
            task_ids: vec!["a".into()],
            expires_in_secs: 60,
        };
        assert_eq!(
            serde_json::to_value(&cancel).unwrap(),
            json!({"confirmationToken":"tok","taskIds":["a"],"expiresInSecs":60})
        );
        let children = AgentChildrenListResult { children: vec![] };
        assert_eq!(
            serde_json::to_value(&children).unwrap(),
            json!({"children":[]})
        );
    }

    /// `WireUsage` / `WireTotals` 与 store 侧的既有序列化逐字段相等（附录 A4）。
    #[test]
    fn wire_usage_and_totals_match_store_json() {
        let usage = crate::thread_store::TurnUsage {
            model: "m".into(),
            input_tokens: 1,
            output_tokens: 2,
            cache_creation_input_tokens: 3,
            cache_read_input_tokens: 4,
            prompt_total_tokens: Some(10),
        };
        assert_eq!(
            serde_json::to_value(WireUsage::from(&usage)).unwrap(),
            serde_json::to_value(&usage).unwrap(),
            "WireUsage 必须与 TurnUsage 的既有序列化逐字段相等"
        );

        // prompt_total_tokens 为 None 时两者都省略该键。
        let usage_none = crate::thread_store::TurnUsage {
            prompt_total_tokens: None,
            ..crate::thread_store::TurnUsage {
                model: "m".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                prompt_total_tokens: None,
            }
        };
        assert_eq!(
            serde_json::to_value(WireUsage::from(&usage_none)).unwrap(),
            serde_json::to_value(&usage_none).unwrap()
        );

        let totals = crate::thread_store::UsageTotals {
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 30,
            cache_read_input_tokens: 40,
        };
        assert_eq!(
            serde_json::to_value(WireTotals::from(&totals)).unwrap(),
            serde_json::to_value(totals).unwrap(),
            "WireTotals 必须与 UsageTotals 的既有序列化逐字段相等"
        );

        let sub = crate::protocol::SubagentTotals {
            input: 1,
            output: 2,
            cache_read: 3,
        };
        assert_eq!(
            serde_json::to_value(WireSubagentTotals::from(sub)).unwrap(),
            json!({"input_tokens":1,"output_tokens":2,"cache_read_tokens":3})
        );
    }

    #[test]
    fn thread_clear_result_is_empty_object() {
        assert_eq!(
            serde_json::to_value(ThreadClearResult {}).unwrap(),
            json!({})
        );
    }
}
