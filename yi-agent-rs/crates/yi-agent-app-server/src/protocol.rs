//! JSON-RPC 2.0 信封与 yi-agent 协议类型。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

/// 第一层 RPC 应答 / 参数结构（原先以裸 `serde_json::json!` 拼装）。
///
/// 文件位于 `src/protocol_responses.rs`（与 `protocol.rs` 同级，故用 `#[path]`）。
/// 本模块重新导出，使调用方仍写 `crate::protocol::Xxx`。
#[path = "protocol_responses.rs"]
mod protocol_responses;
pub use protocol_responses::*;

pub const PROTOCOL_VERSION: u32 = 1;
pub const JSONRPC_VERSION: &str = "2.0";
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// 已配对遥控设备被授予的权限级。
///
/// `Ord` 从弱到强：`Observe < Control < Admin`。新配对设备默认 `Control`
/// （决策 A）。Task 3 会围绕它扩展配对/设备 RPC。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Observe,
    Control,
    Admin,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(untagged)]
pub enum RequestId {
    // 线上是 JSON 数字,与 `Str` 并列构成 `number | string`。
    #[ts(type = "number")]
    Num(i64),
    Str(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct RequestEnvelope {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    pub id: RequestId,
    pub method: String,
    #[serde(default)]
    #[ts(type = "unknown")]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ResponseEnvelope {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    pub id: RequestId,
    /// 成功响应时省略;与 `error` 互斥。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub result: Option<Value>,
    /// 错误响应时省略;与 `result` 互斥。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// 客户端 → 服务端、针对反向请求的响应(id 与请求匹配,无 `method`)。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ClientResponse {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    pub id: RequestId,
    #[serde(default)]
    #[ts(type = "unknown")]
    pub result: Option<Value>,
    #[serde(default)]
    #[ts(type = "unknown")]
    pub error: Option<Value>,
}

/// 服务端 → 客户端的反向请求(带 `id`,需要客户端回响应)。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ReverseRequest<'a> {
    pub jsonrpc: &'a str,
    pub id: String,
    pub method: &'a str,
    #[ts(type = "unknown")]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct RpcError {
    // JSON-RPC 错误码,线上是 JSON 数字。
    #[ts(type = "number")]
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "unknown")]
    pub data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(msg: impl Into<String>) -> Self {
        Self::new(-32700, msg)
    }
    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::new(-32600, msg)
    }
    pub fn method_not_found(m: &str) -> Self {
        Self::new(-32601, format!("method not found: {m}"))
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(-32602, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(-32603, msg)
    }
    /// 一次性配对码无效(不存在/已用/已过期),用于帧级 `pair/redeem`。与「无
    /// token」的说法一致,不泄露码是否存在。
    pub fn invalid_pairing_code() -> Self {
        Self::new(-32001, "invalid or expired pairing code")
    }
    pub fn not_initialized() -> Self {
        Self::new(-32010, "server not initialized")
    }
    pub fn unknown_thread(id: &str) -> Self {
        Self::new(-32011, format!("unknown thread: {id}"))
    }
    pub fn turn_in_progress(id: &str) -> Self {
        Self::new(-32012, format!("turn already in progress: {id}"))
    }
    /// `turn/interject` arrived when no turn was active. Distinct from
    /// `-32012`: that one means "a turn is busy", this one means "there is
    /// nothing to fold into".
    pub fn not_running() -> Self {
        Self::new(-32013, "no turn is running".to_string())
    }
    /// The client's [`Scope`] is below what the method requires.
    ///
    /// Distinct from `method_not_found`: the method exists and the caller is
    /// authenticated, it is simply not allowed to run *this* method on *its*
    /// connection. The required scope is in the message so a UI can explain it.
    pub fn insufficient_scope(required: Scope) -> Self {
        Self::new(-32014, format!("insufficient scope: requires {required:?}"))
    }
    /// A `model/*` write named a model the catalog does not contain.
    ///
    /// Same shape as [`RpcError::side`]: the numeric code is a coarse fallback,
    /// `data.code = "model_not_found"` is the stable vocabulary the UI branches on
    /// (`desktop/src/lib/models.ts`).
    pub fn model_not_found(name: &str) -> Self {
        Self {
            code: -32025,
            message: format!("model not found: {name}"),
            data: Some(serde_json::json!({ "code": "model_not_found" })),
        }
    }

    /// 客户端的上下文锚点已失效：该会话在它不知情时被 `/clear`，它手上持有的是
    /// 服务端**不存在**的内容，其可见上下文与服务端实际上下文结构性不一致。
    ///
    /// 与 `model_not_found` 同族：数值码只是粗粒度兜底，
    /// `data.code` 才是 UI 分支的稳定词汇。注意「锚点落后但仍在」**不是**本错误
    /// ——落后是两端并存的正常形状（spec §7.2）。
    pub fn stale_context(thread_id: &str) -> Self {
        Self {
            code: -32026,
            message: format!("context anchor is stale for thread: {thread_id}"),
            data: Some(serde_json::json!({ "code": "stale_context" })),
        }
    }

    /// A `model/upsert` payload failed validation (empty name, unknown provider,
    /// empty url/model). Numeric code stays in the `invalid_params` family;
    /// `data.code` gives the caller a stable reason.
    pub fn invalid_model(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
            data: Some(serde_json::json!({ "code": "invalid_model" })),
        }
    }

    /// 保存模型前的一次连接测试失败。
    ///
    /// 与 `invalid_model` 共用 `-32602` 族(都属于"调用方给的配置不能用"),
    /// 但 `data.code` 是 UI 分支用的稳定词汇:它要把"连通性失败"和"字段非法"
    /// 说成两件事,否则用户会被引导去改字段而不是查网络/密钥。
    pub fn model_test_failed(reason: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: format!("connection test failed: {}", reason.into()),
            data: Some(serde_json::json!({ "code": "model_test_failed" })),
        }
    }

    /// 整台机器还没有可用模型(清单无默认条目,也没有显式注入)。
    ///
    /// 数值码自成一族:这不是参数错误,UI 应把用户导向设置/引导,而不是让他
    /// 去改当前这次调用的参数。
    pub fn model_not_configured(reasons: &[String]) -> Self {
        Self {
            code: -32027,
            message: "no model is configured; finish model setup first".to_string(),
            data: Some(serde_json::json!({
                "code": "model_not_configured",
                "reasons": reasons,
            })),
        }
    }

    /// The thread's writer lock is already held by another yi-agent process
    /// (e.g. CLI, Feishu channel, or another desktop instance).
    ///
    /// Uses a dedicated code (`-32028`) and `data.code = "thread_busy"` so
    /// clients can explain that the thread is open elsewhere in read-only mode
    /// instead of falling back to a generic "runtime not ready" activation
    /// error.
    pub fn thread_busy(message: impl Into<String>) -> Self {
        Self {
            code: -32028,
            message: message.into(),
            data: Some(serde_json::json!({ "code": "thread_busy" })),
        }
    }

    /// A side-conversation failure, carrying a stable `data.reason`.
    ///
    /// Same family shape as [`RpcError::side`]: the numeric code is a
    /// coarse fallback, `data.reason` is the vocabulary the UI branches on. Codes
    /// live in `-3203x`/`-3204x`, which the table above does not use; the test
    /// `side_error_codes_are_unique_and_stable` pins that claim.
    ///
    /// Four reasons deliberately reuse an existing code rather than inventing a new
    /// one, because they are the same failure a caller already knows:
    /// `invalid_params` (-32602), `turn_in_progress` (-32012),
    /// `insufficient_scope` (-32014) and `unknown_thread` (-32011).
    pub fn side(error: &yi_agent_runtime::side_conversation::SideError) -> Self {
        use yi_agent_runtime::side_conversation::SideErrorReason as R;
        let code = match error.reason {
            R::SideNotFound => -32031,
            R::ParentNotStarted => -32032,
            R::SideLimit => -32033,
            R::SnapshotTooLarge => -32034,
            R::SourceChanged => -32035,
            R::SideClosing => -32036,
            R::SideCreating => -32037,
            R::NotOwner => -32038,
            R::SideBusy => -32039,
            R::ParentChanging => -32040,
            R::RequestLimit => -32041,
            R::ResourceLimit => -32042,
            R::TurnFailed => -32043,
            R::Cancelled => -32044,
            R::InvalidParams => -32602,
            R::TurnInProgress => -32012,
            R::InsufficientScope => -32014,
            R::UnknownThread => -32011,
        };
        Self {
            code,
            message: error.message.clone(),
            data: Some(serde_json::json!({ "reason": error.reason_str() })),
        }
    }

    /// One `turn/start` image input could not be turned into a content block
    /// (an explicit `{type:"image", path}` that is missing, undecodable,
    /// oversized or not a regular file).
    ///
    /// Numeric code stays in the `invalid_params` family; `data.code` gives the
    /// client a stable discriminator so it can say *which* image was refused
    /// instead of substring-matching the human message. A stalled image upload
    /// (`{type:"uploaded_image"}` whose `uploadId` is unknown/expired) is **not**
    /// reported here — the server drops it and runs the turn (see
    /// `prepare_turn_core`), because that failure is retry-proof on the client.
    pub fn invalid_image(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
            data: Some(serde_json::json!({ "code": "invalid_image" })),
        }
    }
}

/// Why a turn could not delegate, in the shape the client can act on.
///
/// A stable `code` plus a human `reason`: the client branches on the code (retry
/// next turn vs. this conversation is closed) and shows the reason, so no client
/// has to parse a sentence.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct DelegationFailurePayload {
    pub code: String,
    pub reason: String,
}

/// 服务端 → 客户端通知(无 id)。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(tag = "method", content = "params")]
pub enum Notification {
    #[serde(rename = "thread/started")]
    ThreadStarted {
        thread_id: String,
        cwd: String,
        model: String,
        /// 该会话选中的清单条目显示名(`None`＝跟随全局默认)。`model` 是解析后的
        /// 生效串,`model_ref` 是用户在清单里选中的那一条,客户端据此回显。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_ref: Option<String>,
    },
    /// The requesting client's correlated transcript replay is complete.
    /// Runtime activation can still be in progress; this grants no tool authority.
    #[serde(rename = "thread/historyReady")]
    ThreadHistoryReady {
        thread_id: String,
        request_token: String,
    },
    #[serde(rename = "turn/started")]
    TurnStarted {
        thread_id: String,
        turn_id: String,
        /// 本轮开始时刻（墙钟 epoch 毫秒），与落盘的 `started_at` 同源。
        ///
        /// 可选：旧服务端不发这个字段，客户端退回自己的墙钟（实时计时仍可工作），
        /// 不构成破坏性协议变更。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number | null")]
        started_at: Option<i64>,
    },
    #[serde(rename = "thread/status/updated")]
    ThreadStatusUpdated {
        thread_id: String,
        status: ThreadStatus,
    },
    /// Whether this turn may delegate, announced once the daemon confirmed it.
    ///
    /// Carries **no capability**: it is a status fact, not a credential, and the
    /// client only needs to know whether `spawn_agent` will work this turn. `ready`
    /// is `true` only after `begin` was confirmed, so a client never shows
    /// "delegation ready" for a turn the daemon never opened.
    #[serde(rename = "thread/delegationStatus/updated")]
    DelegationStatusUpdated {
        thread_id: String,
        turn_id: String,
        ready: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<DelegationFailurePayload>,
    },
    /// 该会话的生效模型已切换:driver 重建成功后发出。
    ///
    /// `model` 是**解析后的生效串**(清单条目的 `model` 字段),而非用户选中的
    /// 显示名(`model_ref`)——客户端据此显示"当前跑在哪个真实模型上"。
    #[serde(rename = "thread/modelChanged")]
    ModelChanged { thread_id: String, model: String },
    /// 该会话的权限模式（自主权）已切换。
    ///
    /// 与 `thread/modelChanged` 并列：模式与模型都是会话元数据，切换后必须让
    /// **所有**客户端（桌面 + 手机）立即刷新各自的 mode chip，否则一端改了
    /// YOLO、另一端停在旧值。它只带模式、不带正文。
    #[serde(rename = "thread/permissionModeChanged")]
    PermissionModeChanged {
        thread_id: String,
        // `ThreadMode` 在 `thread_store.rs`,不在本模块的导出清单里;这里只标注它
        // 的线上形状(`#[serde(rename_all = "lowercase")]` 的外部标签)。
        #[ts(type = "\"normal\" | \"yolo\"")]
        mode: crate::thread_store::ThreadMode,
    },
    /// 某会话的**共享已读水位**已推进（任一端读过它）。
    ///
    /// 这是「手机点开、桌面蓝点同时消失」的唯一通道：未读由
    /// `last_completed_at > last_read_at` 派生，一端标记已读后必须让其余端
    /// 立刻合入新水位。与 `thread/modelChanged` / `thread/permissionModeChanged`
    /// 同族——都是会话元数据，只带时间戳、不带正文。
    ///
    /// 两个值一起发：客户端只需按 `max` 合入，就能在没有额外请求的情况下重算
    /// 「还该不该亮蓝点」，不必再拉一次 `thread/listAll`。
    #[serde(rename = "thread/readStateChanged")]
    ReadStateChanged {
        thread_id: String,
        // 线上是 JSON 数字（epoch 毫秒）。与 `RequestId::Num` / `RpcError::code`
        // 同一口径：`i64` 在本项目一律显式标注为 `number`，否则 ts-rs 会生成
        // `bigint`，而 wire 上来的、以及与 `Date.now()` 比较的都是普通 number。
        #[ts(type = "number")]
        last_read_at: i64,
        #[ts(type = "number")]
        last_completed_at: i64,
    },
    /// 某个旁支 item 的当前完整版本(幂等 upsert,不是文本增量)。
    ///
    /// **只定向发给打开它的那条连接**(`BroadcastHub::reply`),不经过
    /// `broadcast_for` / `thread/subscribe`:旁支是单端私有会话,另一条连接
    /// 看不到它、也不该被它的帧污染订阅窗口。
    #[serde(rename = "side/itemUpdated")]
    SideItemUpdated {
        #[serde(flatten)]
        payload: SideItemUpdatedNotification,
    },
    /// 一轮旁支对话真正结束,带最终状态、错误与累计用量。
    ///
    /// 与 `side/itemUpdated` 同路定向投递。它**不**在关闭后补发:排空的回合
    /// 不会产生本帧。
    #[serde(rename = "side/turnCompleted")]
    SideTurnCompleted {
        #[serde(flatten)]
        payload: SideTurnCompletedNotification,
    },
    /// 旁支已关闭,**终态**。
    ///
    /// 定向投递,且投递本身套 `SIDE_CLOSED_NOTIFY_BUDGET` 超时:连接已死时
    /// 不能因为这一帧把资源释放拖住。收到它就丢弃该 side 的本地内容。
    #[serde(rename = "side/closed")]
    SideClosed {
        #[serde(flatten)]
        payload: SideClosedNotification,
    },
    /// 该会话的 reasoning effort 覆盖已切换（或清除）。
    ///
    /// 与 `thread/modelChanged` / `thread/permissionModeChanged` 并列：effort 是
    /// 会话元数据，切换后必须让**所有**客户端立即刷新各自的 effort 控件，否则
    /// 一端改了、另一端停在旧值。`effort: None` ＝ 已清除覆盖（回落条目默认）。
    #[serde(rename = "thread/reasoningEffortChanged")]
    ReasoningEffortChanged {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// 该会话的跨轮 CoT 保留开关已切换。
    ///
    /// 与 `thread/reasoningEffortChanged` 并列：开关同为会话元数据，切换后必须让
    /// **所有**客户端（桌面 + 手机）立即刷新各自的控件，否则一端改了、另一端停在
    /// 旧值。它只带布尔开关、不带正文。
    #[serde(rename = "thread/preserveThinkingChanged")]
    PreserveThinkingChanged { thread_id: String, preserve: bool },
    /// 某模型条目的 reasoning effort 能力探测完成。
    ///
    /// 与 `thread/*` 那族**不同**：能力是机器级清单属性（`models.json`），不属于
    /// 任何一条会话，故 `thread_key()` 恒为 `None`，所有客户端都要刷新——否则
    /// 一端刚探测完、另一端仍按旧能力平铺档位。
    ///
    /// **直接携带权威结果**：能力就是几个短字符串，客户端就地落笔即可，不必再付
    /// 一次全量 `model/list`。`None` = 条目已删或探测结果作废。
    ///
    /// 线上形状见 `desktop/src/lib/models.ts` 的 `ReasoningCapabilities`：
    ///
    /// ```jsonc
    /// { "chat": { "supported": ["low"], "probed_at": 1, "error": null } }
    /// ```
    ///
    /// 用 `#[ts(type = "unknown")]` 而不是导入 runtime 类型：`ReasoningCapabilities`
    /// 定义在 `yi-agent-runtime`，那里不依赖 ts-rs，协议层也不该为它引入反向依赖。
    /// `limits` 同理（同一个类型层面的事实，不是复制粘贴）。
    ///
    /// `limits` 是**同一轮探测的另一半结论**（单请求图片张数上限），与
    /// `reasoning_capabilities` 同帧送达：分开发会让 UI 短暂停在「能力已刷新、
    /// 上限仍未知」的错配状态。`None` = 尚未探测，键省略——「省略」与「已探测但
    /// 无结论」在线上形状上必须能区分。
    ///
    /// 字段上不写 doc 注释：ts-rs 会把字段注释原样搬进生成的联合类型，把
    /// `Notification.ts` 撑成一段没法读的注释块。
    #[serde(rename = "model/capabilitiesChanged")]
    ModelCapabilitiesChanged {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "unknown")]
        reasoning_capabilities: Option<yi_agent_runtime::models::ReasoningCapabilities>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "unknown")]
        limits: Option<yi_agent_runtime::models::ModelLimits>,
    },
    /// 该会话的标题已变（LLM 首轮生成成功写入）。
    ///
    /// 与 `thread/modelChanged` 同族：标题是会话元数据，变更后必须让**所有**
    /// 客户端（桌面 + 手机）立即刷新侧栏，否则首轮结束生成的标题要等到一次
    /// **无关的**列表刷新才可见（`turn/completed` 早于标题落盘发出，桌面端在
    /// 那一刻重拉只能拿到兜底截断标题）。
    ///
    /// **直接携带权威标题字符串**（而非「该重拉了」的提示）：标题就是一个小
    /// 字符串，客户端就地落笔即可，不必再付一次全量 `thread/listAll`。
    #[serde(rename = "thread/titleChanged")]
    TitleChanged { thread_id: String, title: String },
    /// 该会话的颜色标签已变（`thread/setTag`）。
    ///
    /// 与 `thread/titleChanged` 同族：标签是会话元数据，变更后必须让**所有**客户端
    /// 立即刷新侧栏色点。**直接携带权威值**（`None` = 已清除），客户端就地落笔，
    /// 不必重拉全量 `thread/listAll`。
    #[serde(rename = "thread/tagChanged")]
    TagChanged {
        thread_id: String,
        tag: Option<String>,
    },
    /// 该会话的自定义头像已变（`thread/setAvatar`）。
    ///
    /// 与 `thread/tagChanged` 同族：直接携带权威值（`None` = 恢复默认），客户端
    /// 就地落笔，不必重拉 `thread/listAll`。`thread_key()` 按会话路由。
    ///
    /// **投递层级是 `Content`（spec §5.1）**，不是 `List`：侧栏是内容层订阅者，
    /// 自己的会话行必然在窗口内；把它拔到 `List` 会让未订阅该会话的远端也收一帧
    /// 用不上的头像变更。`thread_key()` 与 `TagChanged` 保持一致（`Some`），故只
    /// 发给关心这条会话的连接。
    #[serde(rename = "thread/avatarChanged")]
    AvatarChanged {
        thread_id: String,
        avatar: Option<String>,
    },
    /// 某 workspace 的会话分组已变（`thread/group/*`）。
    ///
    /// 与 `thread/tagChanged` **不同族**：分组属于一个目录而不是某条会话，故
    /// `thread_key()` 为 `None`。同时也不带分组正文——一个目录的组表可能很大，
    /// 客户端收到后重拉 `thread/listAll` 更省事；而 `Delivery::List` 恒推，
    /// 恰好匹配「列表要实时」。
    #[serde(rename = "thread/groupsChanged")]
    GroupsChanged { workspace: String },
    /// 会话列表**结构**发生变化（删除、分叉、置顶/重排、工作区增删）。
    ///
    /// 与 `thread/groupsChanged` 同族：它描述的是整份列表的结构，不属于任何一条
    /// 会话，故 `thread_key()` 为 `None`。与 `thread/titleChanged`、
    /// `thread/tagChanged` 的「就地落笔」不同，这里没有比整份列表更小的权威值
    /// （谁能看见哪一行取决于分组、置顶区与工作区集合），故只作为「该重拉了」的
    /// 提示，客户端收到后重拉 `thread/listAll`；而 `Delivery::List` 恒推，恰好
    /// 匹配「远端订阅客户端也必须立刻看到」。
    #[serde(rename = "thread/listChanged")]
    ListChanged {},
    /// 非致命运行期告知（通道回退 / effort 降级），状态栏级一行提示。
    ///
    /// 与 `turn/retry` 同为**内容层**（按 thread 路由）：它描述的是某条会话这一次
    /// 运行走了哪条路，而不是会话元数据，窗口外的会话无需因此刷新控件。
    #[serde(rename = "thread/notice")]
    Notice {
        thread_id: String,
        // `NoticeLevel` 在 `yi-agent-core`,同上:只标注线上形状(外部标签,原样变体名)。
        #[ts(type = "\"Info\" | \"Warn\"")]
        level: yi_agent_core::NoticeLevel,
        text: String,
    },
    /// 归一化的思维链增量（两个端点都映射到它），展示用。
    ///
    /// 与 `item/delta` 同为内容层：它是仅展示的正文流，绝不回灌进后续轮次
    /// （见 core 的 `AgentEvent::ReasoningDelta` 文档）。
    #[serde(rename = "thread/reasoningDelta")]
    ReasoningDelta {
        thread_id: String,
        text: String,
        // `ReasoningKind` 同上:线上是外部标签的变体名。
        #[ts(type = "\"Content\" | \"Summary\"")]
        kind: yi_agent_core::ReasoningKind,
    },
    #[serde(rename = "item/started")]
    ItemStarted { thread_id: String, item: Item },
    #[serde(rename = "item/delta")]
    ItemDelta {
        thread_id: String,
        item_id: String,
        delta: String,
    },
    #[serde(rename = "item/completed")]
    ItemCompleted { thread_id: String, item: Item },
    /// 回放期批量下发历史 item：一次一帧，替代逐条 `item/completed`。
    /// 仅在 `thread/resume` 的历史回放期使用；实时流不带此方法。
    #[serde(rename = "items/completed")]
    ItemsCompleted { thread_id: String, items: Vec<Item> },
    #[serde(rename = "turn/completed")]
    TurnCompleted {
        thread_id: String,
        turn_id: String,
        status: TurnStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<String>,
        /// 本轮完成时刻（epoch 毫秒），与落盘的 `last_completed_at` **同源**。
        ///
        /// 客户端收到本帧会立刻重拉 `thread/listAll`，而那一次落盘**排在广播
        /// 之后**（广播在 driver 的流消费处，落盘在 `persist_and_finish_turn`），
        /// 于是列表里的 `last_completed_at` 可能仍是旧值。自带权威时间戳让客户端
        /// 按 `max` 合入即可收敛，无需再造一套「哪个来源更权威」的机制。
        ///
        /// 可选：旧服务端不发这个字段，客户端退回自己的墙钟（只会多亮一次蓝点，
        /// 不会漏），故不必为一个「更好一点」的时间戳把线协议变成破坏性变更。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number | null")]
        completed_at: Option<i64>,
        /// 本轮开始时刻（epoch 毫秒），与 `turn/started.started_at` 同源。
        ///
        /// 可选：旧服务端不发这个字段，客户端退回 `turn/started` 或墙钟。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number | null")]
        started_at: Option<i64>,
        /// 本轮耗时（毫秒），优先取单调时钟差以防墙钟回拨。
        ///
        /// 可选：旧服务端不发这个字段，客户端按 `completed_at - started_at`
        /// 饱和兜底；永不出现负值。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        #[ts(type = "number | null")]
        duration_ms: Option<u64>,
    },
    /// Mid-turn user messages the server could not consume, handed back so the
    /// client can restore them to the input box. Carries the `tag` ids, because
    /// those are what the client minted and therefore knows about.
    #[serde(rename = "turn/interjectionsReturned")]
    InterjectionsReturned {
        thread_id: String,
        turn_id: String,
        items: Vec<String>,
    },
    /// Mid-turn message injected by a server-side caller (such as `lead_send_message`)
    /// rather than typed in the local composer. Clients that render optimistic bubbles
    /// on submit use this frame to display the queued message immediately; it will be
    /// claimed and replaced when `item/started` / `item/completed` arrives.
    #[serde(rename = "turn/interjectionQueued")]
    InterjectionQueued {
        thread_id: String,
        turn_id: String,
        interjection_id: String,
        text: String,
    },
    #[serde(rename = "turn/retry")]
    TurnRetry {
        thread_id: String,
        turn_id: String,
        attempt: u16,
        max: u16,
        /// Why the turn is being retried: `"idle_stall"` or `"request_timeout"`.
        cause: String,
    },
    /// 用量更新通知。
    ///
    /// `input_tokens` 等四个字段是**本轮最后一次 provider 调用**的快照（Anthropic
    /// 把一次调用拆成 `message_start` 的 input/cache 与 `message_delta` 的 output，
    /// 翻译层按字段合并），上下文占用据此计算。
    ///
    /// `total_*` 是该 thread 的**累计**用量（已落盘轮次 + 本轮已结束调用 + 当前调用），
    /// 每收到一次 provider 用量事件都会重算并推送，故界面上的累计数字会随每次调用增长。
    #[serde(rename = "thread/tokenUsage/updated")]
    TokenUsage {
        thread_id: String,
        model: String,
        input_tokens: u32,
        output_tokens: u32,
        cache_creation_input_tokens: u32,
        cache_read_input_tokens: u32,
        /// 本轮最后一次调用的**完整 prompt 总量**（上下文占用口径）。
        ///
        /// 与 `input_tokens` 的区别只在 Anthropic 原生通道：后者不含缓存命中。
        /// 客户端用它算「上下文还剩多少」，用 `input_tokens` 算钱。
        prompt_total_tokens: u32,
        #[ts(type = "number")]
        total_input_tokens: u64,
        #[ts(type = "number")]
        total_output_tokens: u64,
        #[ts(type = "number")]
        total_cache_creation_input_tokens: u64,
        #[ts(type = "number")]
        total_cache_read_input_tokens: u64,
        /// 本会话所有 subagent 的累计，**不并入** `total_*`。
        ///
        /// 与主会话是两组独立的数：`/usage` 与展开面板要分开呈现，合并会让
        /// 「主 Agent 自己花了多少」无从得知。恒为具体数字，没有 subagent 时是 0。
        #[ts(type = "number")]
        subagent_input_tokens: u64,
        #[ts(type = "number")]
        subagent_output_tokens: u64,
        #[ts(type = "number")]
        subagent_cache_read_tokens: u64,
    },
    /// 一条子 agent 轨迹行,推给订阅了该 thread 那个任务的客户端。
    #[serde(rename = "agent/trace/event", rename_all = "camelCase")]
    AgentTraceEvent {
        thread_id: String,
        task_id: String,
        row: AgentTraceRow,
    },
    /// 该 thread 的子 agent 列表发生了变化,整表推给客户端就地替换。
    ///
    /// 推整表而非增量:列表是模型可能在任何时刻改变的小集合(每次 spawn 一个
    /// 新行),整表让客户端无需对账顺序,也让"错过一帧"不会留下永久残影。
    #[serde(rename = "agent/children/updated", rename_all = "camelCase")]
    AgentChildrenUpdated {
        thread_id: String,
        children: Vec<AgentChild>,
    },
    /// 全局运行中的 subagent 总数发生变化（跨所有已挂载项目 daemon 汇总）。
    ///
    /// 走 `Delivery::List` 恒推：侧栏底部走马灯需要全局实时总数，与客户端当前
    /// 打开或订阅了哪条会话无关。
    #[serde(rename = "agent/runningCount/updated", rename_all = "camelCase")]
    AgentRunningCountUpdated {
        #[ts(type = "number")]
        count: usize,
    },
    /// 该 thread 的某个受管进程状态发生了变化。
    ///
    /// 只由 `Started / Ready / Exited / Killed` 触发，**不含 `Output`**：stdout
    /// 是高频流，只在用户打开详情时经 `process/read` 增量拉取，不灌进事件通道。
    /// 客户端收到本通知即重拉 `process/list` — 它是**提示刷新**，不是权威数据。
    #[serde(rename = "process/updated")]
    ProcessUpdated {
        thread_id: String,
        process_id: String,
        /// `ProcessStatus` 的 serde 标签：starting / running / ready / exited /
        /// killed / failed_to_start。
        state: String,
    },
    /// 某次审批已被**任一**客户端处理;其余客户端据此关闭弹窗。
    ///
    /// 广播而非定向,因为发起审批的 turn 属于共享的 app-server,而等待的
    /// 设备可能不止一台:谁先答谁生效,其余设备需要知道「这个弹窗已经没用了」。
    #[serde(rename = "item/toolCall/approvalResolved")]
    ToolCallApprovalResolved {
        perm_id: String,
        by: String,
        decision: String,
    },
    /// 桌面端 UI 偏好（当前只有主题）发生变化。
    ///
    /// 只由 `ThemeHandle` 的广播触发；客户端收到即把 `data-theme` 换成新值。
    #[serde(rename = "ui/settings/updated")]
    UiSettingsUpdated { theme: String },
    /// 运行期设置已提交（本宿主或观察到的其他进程），供客户端失效重读。
    ///
    /// **全局**帧：设置是宿主级，与任何 thread 无关。`changed_keys` 为空时表示
    /// 「状态可能变了但没有逻辑设置改变」——健康状态的翻转正是这样通知的，
    /// 客户端据此重新 read 并读取 `health`，而不是从本帧推断健康值。
    ///
    /// 刻意不带任何设置取值：提示词等字段属于用户内容，通知会进日志与转发通道。
    /// `revision` 只用于同版本去重，客户端**不得**把它的大小当作跨进程提交顺序。
    #[serde(rename = "settings/changed")]
    SettingsChanged {
        revision: String,
        changed_keys: Vec<String>,
    },
    /// 颜色标签的显示名（颜色 id → 名称）已变。
    ///
    /// **全局**帧：标签名是对所有会话生效的宿主级偏好，与任何 thread 上下文无关。
    /// **携带用户覆盖的权威映射**（可能只含被改的键），客户端与自己的默认名表合并
    /// 后即可渲染。
    ///
    /// 为什么独立成一条而不是挤进 `ui/settings/updated`：后者由主题 watcher 从
    /// 主题广播通道泵出（`server.rs` 的 `pump_theme_notifications`），语义是「主题
    /// 变了」；标签名只经 `ui/settings/write` 变更、没有 watcher。塞进去会让该通知
    /// 时而带 `tag_names` 时而不带（watcher 路径没有它），语义含混。
    #[serde(rename = "ui/tagNames/updated")]
    TagNamesUpdated {
        // ts-rs 默认把 `BTreeMap<String, String>` 渲染成 `{ [key in string]?: string }`
        // （值可 `undefined`），比线上更宽：serde 序列化该 map 的值恒为字符串，
        // 线上的形状是 `Record<string, string>`。显式标注复现线上形状（同 §3.2 对
        // `u64`/`Option` 的处理），否则前端按 `Record<string, string>` 消费会报窄化错误。
        #[ts(type = "Record<string, string>")]
        tag_names: std::collections::BTreeMap<String, String>,
    },
    /// 界面语言偏好已变（`auto` / `zh-CN` / `en`）。
    ///
    /// **全局**帧：语言是宿主级偏好，对所有会话生效，与任何 thread 上下文无关。
    ///
    /// 为什么独立成一条而不是挤进 `ui/settings/updated`：后者只由主题 watcher
    /// 泵出，语义是「主题变了」；语言只经 `ui/settings/write` 变更、没有 watcher。
    /// 塞进去会让该通知时而带 `language` 时而不带，语义含混（与 `TagNamesUpdated`
    /// 同理）。
    #[serde(rename = "ui/language/updated")]
    LanguageUpdated { language: String },
    // ---- 推理速度遥测（偏好 `inference_telemetry_enabled` 门控）----
    //
    // 四条都**不落盘**：`.jsonl` / SQLite / `.partial.json` / `replay_history`
    // 均不写入，重连后不重放。它们只是右栏实时仪表的数据流，属于纯展示层。
    // 服务端只在偏好打开时才产出（见 `Translator` 的 gate），默认关闭
    // （`ui/settings/read` 缺省返回 `false`），故仅在用户启用后推送。
    /// 单次 provider 调用的开始帧，带服务端量出的 prefill 估算。
    #[serde(rename = "thread/inference/started")]
    InferenceStarted {
        thread_id: String,
        #[ts(type = "number")]
        call_seq: u32,
        model: String,
        #[ts(type = "number")]
        prefill_est: u32,
    },
    /// 工具调用入参的流式 JSON 分片，**只**由 `DecodeDelta` 转发。
    ///
    /// 正文与思考不在此通道重复：它们继续走既有的 `item/delta` 与
    /// `thread/reasoningDelta`，本帧只补上「这段解码属于第几次调用」。
    #[serde(rename = "thread/inference/decodeDelta")]
    InferenceDecodeDelta {
        thread_id: String,
        #[ts(type = "number")]
        call_seq: u32,
        text: String,
    },
    /// 单次 provider 调用的结束帧：真实 TTFT、纯解码耗时与总耗时。
    #[serde(rename = "thread/inference/completed")]
    InferenceCompleted {
        thread_id: String,
        #[ts(type = "number")]
        call_seq: u32,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        input_tokens: Option<u64>,
        /// 本次请求实际需要 prefill 计算的未命中缓存 token 数
        /// （`prompt_total_tokens - cache_read_input_tokens`）。
        /// `Some(0)` 表示 100% 命中缓存，与未上报 usage 的 `None` 区分。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        prefill_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        output_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number")]
        ttft_ms: Option<u64>,
        #[ts(type = "number")]
        decode_ms: u64,
        #[ts(type = "number")]
        total_ms: u64,
        aborted: bool,
    },
    /// 单次工具执行耗时（不含权限审批等待）。
    #[serde(rename = "thread/inference/toolTiming")]
    InferenceToolTiming {
        thread_id: String,
        call_id: String,
        name: String,
        #[ts(type = "number")]
        duration_ms: u64,
    },
    /// 实时预览台：本会话新增了一个文件落盘快照节点（spec §3.3）。
    ///
    /// 只在 `live_preview` 开启且某次 `write` / `edit` 成功落盘后才发；开关关着
    /// 时这条通道永不产生帧，前端也就不该为它注册任何监听。
    #[serde(rename = "preview/snapshotAdded")]
    PreviewSnapshotAdded {
        thread_id: String,
        step: PreviewStepWire,
    },
    /// 某会话的 persistent mode 开/关已切换（`thread/setPersistentMode` 或总开关
    /// 关闭后的自动退场）。
    ///
    /// 与 `thread/permissionModeChanged` 同族（`Delivery::List`，`thread_key` 为
    /// 该会话）：运行期临时态，不落盘，切换后所有客户端需立即同步控件。
    #[serde(rename = "thread/persistentModeChanged", rename_all = "camelCase")]
    ThreadPersistentModeChanged { thread_id: String, enabled: bool },
    /// `sleep` 工具开始休眠（persistent mode 开启时可达）。
    ///
    /// 内容层（`Delivery::Content`），按会话路由；客户端据此显示「休眠中」徽章。
    /// 字段按线协议约定使用 camelCase；可选 `reason` 缺省时不出现。
    #[serde(rename = "turn/sleepStarted", rename_all = "camelCase")]
    TurnSleepStarted {
        thread_id: String,
        turn_id: String,
        #[ts(type = "number")]
        seconds: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<String>,
    },
    /// `sleep` 工具结束休眠（定时到期或被用户插话提前唤醒）。
    ///
    /// 与 `turn/sleepStarted` 成对；客户端用 `wokenByUser` 区分「用户插话唤醒」
    /// 与「自然到期」，并在 `turn/completed` 时兜底清除休眠态。
    #[serde(rename = "turn/sleepEnded", rename_all = "camelCase")]
    TurnSleepEnded {
        thread_id: String,
        turn_id: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
        woken_by_user: bool,
    },
    #[serde(rename = "error")]
    Error { message: String },
}

impl Notification {
    /// 该通知所属的 thread；`None`＝全局帧（主题/错误/审批已处理），恒放行。
    pub(crate) fn thread_key(&self) -> Option<&str> {
        match self {
            Notification::ThreadStarted { thread_id, .. }
            | Notification::ThreadHistoryReady { thread_id, .. }
            | Notification::TurnStarted { thread_id, .. }
            | Notification::ThreadStatusUpdated { thread_id, .. }
            | Notification::DelegationStatusUpdated { thread_id, .. }
            | Notification::ModelChanged { thread_id, .. }
            | Notification::PermissionModeChanged { thread_id, .. }
            | Notification::ReadStateChanged { thread_id, .. }
            | Notification::ReasoningEffortChanged { thread_id, .. }
            | Notification::PreserveThinkingChanged { thread_id, .. }
            | Notification::TitleChanged { thread_id, .. }
            | Notification::TagChanged { thread_id, .. }
            | Notification::AvatarChanged { thread_id, .. }
            | Notification::Notice { thread_id, .. }
            | Notification::ReasoningDelta { thread_id, .. }
            | Notification::ItemStarted { thread_id, .. }
            | Notification::ItemDelta { thread_id, .. }
            | Notification::ItemCompleted { thread_id, .. }
            | Notification::ItemsCompleted { thread_id, .. }
            | Notification::TurnCompleted { thread_id, .. }
            | Notification::InterjectionsReturned { thread_id, .. }
            | Notification::InterjectionQueued { thread_id, .. }
            | Notification::TurnRetry { thread_id, .. }
            | Notification::TokenUsage { thread_id, .. }
            | Notification::AgentTraceEvent { thread_id, .. }
            | Notification::AgentChildrenUpdated { thread_id, .. }
            | Notification::ProcessUpdated { thread_id, .. }
            | Notification::InferenceStarted { thread_id, .. }
            | Notification::InferenceDecodeDelta { thread_id, .. }
            | Notification::InferenceCompleted { thread_id, .. }
            | Notification::InferenceToolTiming { thread_id, .. }
            | Notification::PreviewSnapshotAdded { thread_id, .. }
            | Notification::ThreadPersistentModeChanged { thread_id, .. }
            | Notification::TurnSleepStarted { thread_id, .. }
            | Notification::TurnSleepEnded { thread_id, .. } => Some(thread_id),
            // Side notifications are **directed** (`hub.reply` to the owner), so
            // their thread key is never consulted by a broadcast filter. Reporting
            // the parent here keeps the frame categorised as content if it ever
            // reaches a key-based path, without making it depend on one.
            Notification::SideItemUpdated { payload } => Some(&payload.side_id),
            Notification::SideTurnCompleted { payload } => Some(&payload.side_id),
            Notification::SideClosed { payload } => Some(&payload.side_id),
            Notification::ToolCallApprovalResolved { .. }
            | Notification::UiSettingsUpdated { .. }
            | Notification::SettingsChanged { .. }
            | Notification::TagNamesUpdated { .. }
            | Notification::LanguageUpdated { .. }
            | Notification::ModelCapabilitiesChanged { .. }
            | Notification::GroupsChanged { .. }
            | Notification::ListChanged {}
            | Notification::AgentRunningCountUpdated { .. }
            | Notification::Error { .. } => None,
        }
    }
}

/// 该通知的投递层级（S2）：决定 `write_notification` 用哪个广播键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// 全局帧：主题/错误/审批已处理。恒推。
    Global,
    /// 列表层：会话存在与状态，外加**回合结束**。**恒推**（列表要实时，与订阅无关）。
    ///
    /// `TurnCompleted` 刻意留在列表层：它是未读蓝点**唯一**的驱动（前端
    /// `ThreadView.unread` 只在 `turn/completed` 且非当前会话时置位），而落库的
    /// `ThreadSummary` 并不带未读位，`thread/listAll` 无从补齐。远程客户端只订阅
    /// 寥寥几条暖会话，若把它当内容层过滤，窗口外跑完的会话就永远不亮蓝点——用户
    /// 以为「还没跑完」。它只带状态/错误、不带正文，故恒推不违背「内容按需订阅」。
    List,
    /// 内容层：会话正文流。按 `thread_key()` 过滤。
    Content,
}

impl Notification {
    /// 该通知的投递层级。见 [`Delivery`]。
    pub(crate) fn delivery(&self) -> Delivery {
        match self {
            Notification::ThreadStarted { .. }
            | Notification::ThreadStatusUpdated { .. }
            | Notification::ModelChanged { .. }
            | Notification::PermissionModeChanged { .. }
            | Notification::ThreadPersistentModeChanged { .. }
            | Notification::ReasoningEffortChanged { .. }
            | Notification::PreserveThinkingChanged { .. }
            | Notification::TitleChanged { .. }
            | Notification::TagChanged { .. }
            | Notification::AvatarChanged { .. }
            | Notification::GroupsChanged { .. }
            | Notification::ListChanged {}
            | Notification::ReadStateChanged { .. }
            | Notification::AgentRunningCountUpdated { .. }
            | Notification::TurnCompleted { .. } => Delivery::List,
            Notification::UiSettingsUpdated { .. }
            | Notification::SettingsChanged { .. }
            | Notification::TagNamesUpdated { .. }
            | Notification::LanguageUpdated { .. }
            | Notification::ModelCapabilitiesChanged { .. }
            | Notification::Error { .. }
            | Notification::ToolCallApprovalResolved { .. } => Delivery::Global,
            _ => Delivery::Content,
        }
    }
}

/// 一个子任务的累计用量。
///
/// 只带展示要用的三项：input / output / cache read。cache write 不在用户口径内，
/// 故既不记账也不传输。恒为具体数字（不是 Optional）：没有用量的子任务就是三个 0，
/// 客户端用 `> 0` 判断是否值得展示。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentChildUsage {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub cache_read_tokens: u64,
}

/// 一个会话里所有子任务的用量之和。
///
/// 与 [`AgentChildUsage`] 同形状但用途不同：后者是「一个子任务」的量，本类型是
/// 「整个会话」的合计。不直接复用前者，是因为合计值还要参与 `/clear` 基线相减。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SubagentTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
}

impl SubagentTotals {
    /// 逐项饱和相减，供 `/clear` 基线扣减用。
    ///
    /// 用饱和而非直接减：基线来自同一条数据流，理论上不会超过当前值，但 daemon
    /// 重启 / 任务被清理都可能让它短暂倒挂——此时报 0 好过 panic 或回绕成天文数字。
    pub(crate) fn saturating_sub(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_sub(other.input),
            output: self.output.saturating_sub(other.output),
            cache_read: self.cache_read.saturating_sub(other.cache_read),
        }
    }
}

/// 一条子 agent 的列表项。字段沿用 JSON-RPC 的 camelCase。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentChild {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_step: Option<String>,
    /// The task's parent, absent for a top-level child. Lets a client walk the
    /// tree it was handed without a second request, so the detail's drill-down
    /// lists exactly the task's own children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// 该子任务的累计用量。`serde(default)` 让老 daemon 不回该字段时读出全零。
    #[serde(default)]
    pub usage: AgentChildUsage,
    /// 该子任务的角色（`explore` / `plan` / `coding` / `review` / `chore`），用于模型路由。
    ///
    /// `serde(default)` + `skip_serializing_if`：老 daemon 不回时读成 `None`，
    /// 没指定角色时不发这个键——老客户端因此看不到任何新字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_role: Option<String>,
    /// worker 实际解析出的模型名（条目名），`start_worker` 回填后才会有值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 一条轨迹行,原样透传 daemon 的 `IpcTraceRow`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceRow {
    // daemon 的持久化行号,线上是 JSON 数字。
    #[ts(type = "number")]
    pub event_id: i64,
    pub task_id: String,
    pub kind: String,
    pub payload_json: String,
}

/// 服务端 → 客户端通知的 JSON-RPC 2.0 信封。
///
/// `Notification` 自身只带 `method` / `params`,缺 `jsonrpc` 字段;发到线上
/// 前需经本信封补齐 `"jsonrpc":"2.0"`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct NotificationEnvelope<'a> {
    pub jsonrpc: &'a str,
    #[serde(flatten)]
    pub notification: &'a Notification,
}

impl<'a> NotificationEnvelope<'a> {
    pub fn new(notification: &'a Notification) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            notification,
        }
    }
}

// ---------------------------------------------------------------------------
// 旁支会话的线上类型（spec §5.2）。
//
// 只有 4 个方法 + 3 个定向通知。请求参数 camelCase + `deny_unknown_fields`，
// 响应字段 snake_case。数值一律 `#[ts(type = "number")]`：ts-rs 见到 `u64` 会
// 生成 `bigint`，而线上是普通 JSON number。
// ---------------------------------------------------------------------------

/// 本协议版本**支持**旁支协议（不是「当前启用」）。
///
/// 实际下发值由 `side_gate` 决定：能力位是逐宿主、逐时刻的判定，常量只声明
/// 协议存在。客户端只看 `capabilities.side_conversation_v2`。
pub const SIDE_CONVERSATION_V2: bool = true;

/// `side/open` 的参数。
///
/// `requestId` 是幂等键：同一 (owner, requestId) 重复 open 返回同一个 side，
/// 换一个 requestId 而该父已有旁支则是 `side_busy`。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SideOpenParams {
    pub parent_thread_id: String,
    pub request_id: String,
}

/// `side/open` 的响应。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideOpenResult {
    pub side_id: String,
    pub parent_thread_id: String,
    pub status: SideStatusWire,
    pub model: String,
    pub usage: SideUsageWire,
}

/// `side/turnStart` 的参数。
///
/// 没有 `attachments`：旁支不接受任何文件，多塞字段会被 `deny_unknown_fields`
/// 拒掉，而不是被静默忽略。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SideTurnStartParams {
    pub side_id: String,
    pub request_id: String,
    pub text: String,
}

/// `side/turnStart` 的响应。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideTurnStartResult {
    pub side_id: String,
    pub turn_id: String,
}

/// `side/turnInterrupt` 的参数。
///
/// `turnId` 可选：省略即中断当前轮（若没有当前轮则是无害的幂等操作）。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SideTurnInterruptParams {
    pub side_id: String,
    #[serde(default)]
    #[ts(optional)]
    pub turn_id: Option<String>,
}

/// `side/close` 的参数：`sideId` 与 `parentThreadId` 至少给一个。
///
/// 组合校验在 `rpc/side.rs`：形状合法不代表组合合法。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SideCloseParams {
    #[serde(default)]
    #[ts(optional)]
    pub side_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub parent_thread_id: Option<String>,
}

/// 一次关闭的结论。
///
/// `failed` 不是「没关」：它表示 runner 没能证明排空（资源仍被隔离占位），
/// 客户端可以重试；`closed` 才是终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum SideCloseStateWire {
    Closed,
    Failed,
}

/// `side/close` 的响应。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideCloseResult {
    pub state: SideCloseStateWire,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
}

/// 旁支生命周期的线上镜像。
///
/// runtime 的 `SideStatus` 刻意不依赖 ts-rs（桌面绑定生成器属于宿主层）。这里
/// 镜像一份，并由 [`SideStatusWire::from_runtime`] 的**穷尽 match** 保证同步：
/// runtime 新增一个变体，那个 match 就不再编译，不会被静默落下。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum SideStatusWire {
    Creating,
    Idle,
    Running,
    Failed,
    Closing,
    Closed,
}

impl SideStatusWire {
    /// 见类型文档：这个 match 是镜像与 runtime 同步的**唯一**保证。
    pub fn from_runtime(status: yi_agent_runtime::side_conversation::SideStatus) -> Self {
        use yi_agent_runtime::side_conversation::SideStatus as S;
        match status {
            S::Creating => Self::Creating,
            S::Idle => Self::Idle,
            S::Running => Self::Running,
            S::Failed => Self::Failed,
            S::Closing => Self::Closing,
            S::Closed => Self::Closed,
        }
    }
}

/// 旁支累计用量（线上形状）。
///
/// 逐项抄 runtime 的 `SideTokenTotals`，不借 `TokenUsage`：后者是**单次回复**的
/// `u32` 计数，拿它装旁支终身的累计量既会丢精度、也会把「这一轮」和「这一生」
/// 混成一个数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideTokenTotalsWire {
    #[ts(type = "number")]
    pub input: u64,
    #[ts(type = "number")]
    pub output: u64,
    #[ts(type = "number")]
    pub cache_creation: u64,
    #[ts(type = "number")]
    pub cache_read: u64,
    #[ts(type = "number")]
    pub reasoning: u64,
}

impl SideTokenTotalsWire {
    pub fn from_runtime(t: &yi_agent_runtime::side_conversation::SideTokenTotals) -> Self {
        Self {
            input: t.input,
            output: t.output,
            cache_creation: t.cache_creation,
            cache_read: t.cache_read,
            reasoning: t.reasoning,
        }
    }
}

/// 旁支用量：数字 + 「这些数字可不可信」。
///
/// `complete == false` 表示至少有一轮没有拿到供应商的最终用量（被取消或被中止）。
/// 把缺数报成 0 是撒谎，所以标志位跟数字一起走。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideUsageWire {
    pub total: SideTokenTotalsWire,
    pub complete: bool,
}

impl SideUsageWire {
    pub fn from_runtime(u: &yi_agent_runtime::side_conversation::SideUsage) -> Self {
        Self {
            total: SideTokenTotalsWire::from_runtime(&u.total),
            complete: u.complete,
        }
    }
}

/// `side/itemUpdated` 的载荷：某个旁支 item 的当前完整版本（幂等 upsert）。
///
/// 客户端按 `item.id` 整体替换；重复收到同一版本是 no-op，不会追加重复文本。
/// 丢帧**不能**被当成增量成功——缺号要全量对账。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideItemUpdatedNotification {
    pub side_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub item: Item,
}

/// `side/turnCompleted` 的载荷：一轮旁支对话真正结束。
///
/// 发布顺序是契约：先 flush 该轮所有 item 更新，再发本帧，最后才允许下一轮
/// 受理。客户端据此把 `running` 复位并开放下一次发送。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideTurnCompletedNotification {
    pub side_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub turn_id: String,
    pub status: SideStatusWire,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    pub usage: SideUsageWire,
}

/// `side/closed` 的载荷：旁支已关闭，**终态**。
///
/// 收到它就丢弃该 side 的本地内容。普通更新不得复活已关闭的 side。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct SideClosedNotification {
    pub side_id: String,
    pub parent_thread_id: String,
    /// `CloseReason::as_str()` 的稳定串。
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Completed,
    Interrupted,
    Failed,
}

/// thread 级实时状态。`failed` 刻意缺席：失败是事件不是状态，失败后 thread
/// 立刻回 `Idle`；"失败未读"由前端从 `turn/completed.params.status` 自行表达。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    AwaitingApproval,
}

// ---- `/context` 的线上类型（`thread/context/read` 响应） --------------------
//
// 与 `yi_agent_core::context_status` 平行的一份 wire 结构：`yi-agent-core` 不引
// `ts-rs`，故 `TS` derive 只能留在这层。字段与 core 同名同值，缺省 snake_case
// （响应风格；camelCase 只用于请求参数）。`ThreadContextStatus::from_core` 逐字段
// 搬运，任何一侧加字段都会在这里显式体现，不会静默漏字段。

/// 总占用来源（`Measured` = 上一轮实测；`Estimated` = 本地分段估算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSourceWire {
    Measured,
    Estimated,
}

/// 一个「数量 + token」的组成桶。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ContextBucketWire {
    pub tokens: u32,
    pub count: u32,
}

/// 助手消息桶：额外记录 thinking 部分的 token（它是 `tokens` 的子集）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct AssistantContextBucketWire {
    pub tokens: u32,
    pub thinking_tokens: u32,
    pub count: u32,
}

/// 七个互不重叠的组成桶。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ContextBreakdownWire {
    pub system_prompt_tokens: u32,
    pub builtin_tools: ContextBucketWire,
    pub mcp_tools: ContextBucketWire,
    pub user_messages: ContextBucketWire,
    pub assistant_messages: AssistantContextBucketWire,
    pub tool_activity: ContextBucketWire,
    pub images: ContextBucketWire,
}

/// `thread/context/read` 的响应：`ContextStatus` 全部字段 + `is_cold`。
///
/// `is_cold = true` 表示该会话不在内存（冷态持久化会话），快照由落盘历史 +
/// 生效模型配置现算，`used_source` 必然为 `estimated`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadContextStatus {
    pub model: String,
    pub used_tokens: u32,
    pub used_source: ContextUsageSourceWire,
    pub estimated_total_tokens: u32,
    pub context_window: u32,
    pub context_window_is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub compact_threshold: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub compact_ratio: Option<u32>,
    pub remaining_to_window: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remaining_to_compact: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_max_images: Option<u32>,
    pub preserve_thinking: bool,
    pub message_count: u32,
    pub breakdown: ContextBreakdownWire,
    pub is_cold: bool,
}

impl ThreadContextStatus {
    /// 把 core 的快照搬成 wire 形状。`is_cold` 由调用方按「是否活跃会话」决定。
    pub(crate) fn from_core(status: yi_agent_core::ContextStatus, is_cold: bool) -> Self {
        let b = status.breakdown;
        Self {
            model: status.model,
            used_tokens: status.used_tokens,
            used_source: match status.used_source {
                yi_agent_core::ContextUsageSource::Measured => ContextUsageSourceWire::Measured,
                yi_agent_core::ContextUsageSource::Estimated => ContextUsageSourceWire::Estimated,
            },
            estimated_total_tokens: status.estimated_total_tokens,
            context_window: status.context_window,
            context_window_is_default: status.context_window_is_default,
            compact_threshold: status.compact_threshold,
            compact_ratio: status.compact_ratio,
            remaining_to_window: status.remaining_to_window,
            remaining_to_compact: status.remaining_to_compact,
            request_max_images: status.request_max_images,
            preserve_thinking: status.preserve_thinking,
            message_count: status.message_count,
            breakdown: ContextBreakdownWire {
                system_prompt_tokens: b.system_prompt_tokens,
                builtin_tools: ContextBucketWire {
                    tokens: b.builtin_tools.tokens,
                    count: b.builtin_tools.count,
                },
                mcp_tools: ContextBucketWire {
                    tokens: b.mcp_tools.tokens,
                    count: b.mcp_tools.count,
                },
                user_messages: ContextBucketWire {
                    tokens: b.user_messages.tokens,
                    count: b.user_messages.count,
                },
                assistant_messages: AssistantContextBucketWire {
                    tokens: b.assistant_messages.tokens,
                    thinking_tokens: b.assistant_messages.thinking_tokens,
                    count: b.assistant_messages.count,
                },
                tool_activity: ContextBucketWire {
                    tokens: b.tool_activity.tokens,
                    count: b.tool_activity.count,
                },
                images: ContextBucketWire {
                    tokens: b.images.tokens,
                    count: b.images.count,
                },
            },
            is_cold,
        }
    }
}

/// 一条消息附带的文档（只带元数据与 in-root 路径，**不带内容**）。
///
/// `path` 相对工作区根，形如 `.yi-agent/attachments/<thread_id>/<hash>-<name>`；
/// 服务端在起 turn 前把用户选中的文件复制到该位置，工具据此读取。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct Attachment {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub mime: Option<String>,
    // 文件字节数;线上是 JSON 数字(远小于 2^53)。
    #[ts(type = "number")]
    pub size: u64,
}

/// 对工作区内一张图片的引用——**只带路径与元数据，绝不含 base64 字节**。
///
/// `Item` 会随每条通知下发,而传输帧上限为 1 MiB;内联图片字节日志会把帧撑爆。
/// 服务端在起 turn 前把用户选中的图片复制到 `.yi-agent/attachments/<thread_id>/
/// <hash>-<name>`,客户端据此自行读取并渲染。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ImageRef {
    pub path: String,
    pub media_type: String,
    // 图片文件字节数;线上是 JSON 数字(远小于 2^53)。
    #[ts(type = "number")]
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct InlineLink {
    #[ts(type = "number")]
    pub start: usize,
    #[ts(type = "number")]
    pub end: usize,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct TextQuote {
    pub id: String,
    pub item_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Item {
    UserMessage {
        id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<InlineLink>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<TextQuote>,
    },
    AgentMessage {
        id: String,
        text: String,
    },
    ToolCall {
        id: String,
        call_id: String,
        name: String,
        #[ts(type = "unknown")]
        input: Value,
        status: ToolStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        /// 该条的 `input`/`result` 被 `thread/readItems({ compactToolCalls })` 截断过。
        ///
        /// 只为手机端首屏省流量而存在：`false` 时**整个键都不出现**
        /// （`skip_serializing_if = Not::not`），所以持久化、桌面端与老客户端看到的
        /// JSON 逐字节不变。客户端据此在展开时按需向 `thread/readItem` 取全文。
        ///
        /// TS 侧不需要 `#[ts(optional)]`：ts-rs 11 见到 `skip_serializing_if` +
        /// `serde(default)` 就自动生成 `truncated?: boolean`，而该属性只接受
        /// `Option<T>` 字段（用在 `bool` 上是编译错误）。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        /// 模型正在流式生成该工具调用的入参时已累积的估算 token 数。
        ///
        /// 仅在流式生成阶段存在（`Some(n)`）；进入实际执行与终态时恒为 `None`，
        /// `skip_serializing_if = "Option::is_none"` 保证落盘历史与完成态 JSON 逐字节不变。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generating_tokens: Option<u32>,
    },
    /// A user message that arrived mid-turn, rendered as its own bubble so it is
    /// not confused with the message that opened the turn.
    UserInterjection {
        id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<InlineLink>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<TextQuote>,
    },
    /// 一次推理的展示条目（design §6.1 的「思考」卡片）。**不携带凭证**——
    /// signature / encrypted_content 是服务端回传 API 用的协议数据，前端渲染
    /// 不需要，也不应持有（避免经客户端往返被意外改写）。
    Thinking {
        id: String,
        /// 展示用明文（`display:"omitted"` 时为空串）。
        text: String,
        /// redacted 占位（前端渲染「已加密」，无明文可展示）。
        redacted: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Completed,
    Failed,
}

/// 时间轴上的一个快照节点（spec §3.3）。字段名与顺序是与桌面端的线上契约。
///
/// 与 `preview_snapshot::PreviewStepRecord` 同形，这里单独镜像一份：协议层是
/// ts-rs 的导出根，快照模块是内部状态机，两者刻意不耦合，避免内部结构改动
/// （如新增记账字段）溢出到前端类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct PreviewStepWire {
    pub step: u32,
    #[serde(default)]
    pub turn_id: Option<String>,
    /// epoch 毫秒。与 `RequestId::Num` / `ReadStateChanged` 同一口径：`u64` 显式
    /// 标注为 `number`，否则 ts-rs 会生成 `bigint`，而前端比较的是普通 number。
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    pub files: Vec<String>,
    pub summary: String,
    pub skipped: bool,
}

impl From<crate::preview_snapshot::PreviewStepRecord> for PreviewStepWire {
    fn from(record: crate::preview_snapshot::PreviewStepRecord) -> Self {
        Self {
            step: record.step,
            turn_id: record.turn_id,
            timestamp_ms: record.timestamp_ms,
            files: record.files,
            summary: record.summary,
            skipped: record.skipped,
        }
    }
}

/// `preview/timeline` 的响应：全部步骤 + 当前检出点（`null` = LIVE）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct PreviewTimelineResult {
    pub steps: Vec<PreviewStepWire>,
    #[serde(default)]
    pub checkout_step: Option<u32>,
}

/// `preview/checkout` 的响应：检出落点 + 本次被写入/删除的文件（工作区相对路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct PreviewCheckoutResult {
    #[serde(default)]
    pub checkout_step: Option<u32>,
    pub restored_files: Vec<String>,
}

/// 一条 `Item` 的稳定 id（用于 `thread/readItems` 的 `afterItemId` 切片与前端去重）。
pub(crate) fn item_id(item: &Item) -> Option<&str> {
    match item {
        Item::UserMessage { id, .. }
        | Item::AgentMessage { id, .. }
        | Item::ToolCall { id, .. }
        | Item::UserInterjection { id, .. }
        | Item::Thinking { id, .. } => Some(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_message_quotes_roundtrip_and_backward_compat() {
        // Old JSON without `quotes` must deserialize cleanly.
        let legacy = r#"{"type":"userMessage","id":"u1","text":"hi"}"#;
        let parsed: Item = serde_json::from_str(legacy).expect("legacy item");
        match parsed {
            Item::UserMessage { quotes, .. } => assert!(quotes.is_empty()),
            other => panic!("expected UserMessage, got {other:?}"),
        }

        // Empty quotes must be omitted on serialization.
        let empty = Item::UserMessage {
            id: "u1".into(),
            text: "hi".into(),
            attachments: vec![],
            images: vec![],
            links: vec![],
            quotes: vec![],
        };
        let json = serde_json::to_string(&empty).unwrap();
        assert!(!json.contains("quotes"));

        // Non-empty quotes serialize in camelCase and omit None fields.
        let with_quote = Item::UserMessage {
            id: "u2".into(),
            text: "fix this".into(),
            attachments: vec![],
            images: vec![],
            links: vec![],
            quotes: vec![TextQuote {
                id: "q1".into(),
                item_id: "agent-1".into(),
                text: "selected excerpt".into(),
                comment: Some("make it clearer".into()),
                prefix: Some("before ".into()),
                suffix: None,
            }],
        };
        let val: serde_json::Value = serde_json::to_value(&with_quote).unwrap();
        assert_eq!(val["quotes"][0]["itemId"], "agent-1");
        assert_eq!(val["quotes"][0]["comment"], "make it clearer");
        assert!(val["quotes"][0].get("suffix").is_none());
    }

    #[test]
    fn request_envelope_parses_numeric_id() {
        let raw = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let req: RequestEnvelope = serde_json::from_str(raw).unwrap();
        assert_eq!(req.method, "initialize");
        assert!(matches!(req.id, RequestId::Num(1)));
    }

    /// `model_not_found` gets its own numeric code without renumbering the
    /// existing vocabulary; the UI only reads `data.code`.
    #[test]
    fn model_capabilities_changed_notification_carries_method_and_payload() {
        let n = Notification::ModelCapabilitiesChanged {
            name: "A".into(),
            reasoning_capabilities: Some(yi_agent_runtime::models::ReasoningCapabilities {
                chat: Some(yi_agent_runtime::models::ChannelCapability {
                    supported: vec!["low".into()],
                    probed_at: 7,
                    error: None,
                }),
                ..Default::default()
            }),
            limits: None,
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert_eq!(v["method"], "model/capabilitiesChanged");
        assert_eq!(v["params"]["name"], "A");
        assert_eq!(
            v["params"]["reasoning_capabilities"]["chat"]["supported"][0],
            "low"
        );
        // 机器级清单属性：无 thread 键，恒推。
        assert!(n.thread_key().is_none());
        assert!(matches!(n.delivery(), Delivery::Global));
    }

    /// 同一条广播还要带上图片张数上限：它是同一轮探测的另一半结论。
    ///
    /// 两半必须同帧到达——分开发会让 UI 出现「能力已刷新、上限仍是未知」的
    /// 中间态，用户看到的下拉与那颗「上限」标注来自不同时间点。
    #[test]
    fn capabilities_changed_carries_limits() {
        let n = Notification::ModelCapabilitiesChanged {
            name: "A".into(),
            reasoning_capabilities: None,
            limits: Some(yi_agent_runtime::models::ModelLimits {
                max_images: Some(10),
                probed_at: 42,
                error: None,
            }),
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert_eq!(v["params"]["limits"]["max_images"], serde_json::json!(10));
        assert_eq!(v["params"]["limits"]["probed_at"], serde_json::json!(42));
        // 尚未探测时省略该键，而不是发一个 `null`：旧客户端本来就不读它，
        // 而「省略」与「已探测但无结论」在线上形状上必须能区分。
        let none = Notification::ModelCapabilitiesChanged {
            name: "A".into(),
            reasoning_capabilities: None,
            limits: None,
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&none)).unwrap();
        assert!(
            v["params"].get("limits").is_none(),
            "an unprobed entry must omit limits: {v}"
        );
    }

    #[test]
    fn model_not_found_has_a_stable_numeric_code_and_reason() {
        let error = RpcError::model_not_found("A");
        assert_eq!(error.code, -32025);
        assert_eq!(error.data.unwrap()["code"], "model_not_found");
        // The reason string is what a caller prints, but it never leaks a key.
        assert!(error.message.contains("A"));

        let invalid = RpcError::invalid_model("provider must be anthropic or openai");
        assert_eq!(invalid.code, -32602);
        assert_eq!(invalid.data.unwrap()["code"], "invalid_model");
    }

    /// 客户端上下文锚点失效（该会话在其不知情时被 clear）。数值码取下一个空位，
    /// UI 只读 `data.code`——与 `model_not_found` 同一约定。
    #[test]
    fn stale_context_has_a_stable_numeric_code_and_reason() {
        let error = RpcError::stale_context("thread-a");
        assert_eq!(
            error.code, -32026,
            "-32026 must stay reserved for stale_context"
        );
        assert_eq!(error.data.unwrap()["code"], "stale_context");
        assert!(
            error.message.contains("thread-a"),
            "message must name the thread"
        );
    }

    /// 新码不得与既有码撞车。
    #[test]
    fn stale_context_does_not_collide_with_existing_codes() {
        assert_ne!(
            RpcError::stale_context("t").code,
            RpcError::not_initialized().code
        );
        assert_ne!(
            RpcError::stale_context("t").code,
            RpcError::unknown_thread("t").code
        );
        assert_ne!(
            RpcError::stale_context("t").code,
            RpcError::turn_in_progress("t").code
        );
        assert_ne!(
            RpcError::stale_context("t").code,
            RpcError::model_not_found("m").code
        );
    }

    /// 会话写锁被另一进程持有时返回稳定错误码与 `data.code`，供客户端区分
    /// 「其他渠道/窗口占用」与真正的运行环境激活失败。
    #[test]
    fn thread_busy_has_a_stable_numeric_code_and_reason() {
        let error = RpcError::thread_busy("会话 thread-a 正被另一个 yi-agent 实例使用");
        assert_eq!(
            error.code, -32028,
            "-32028 must stay reserved for thread_busy"
        );
        assert_eq!(error.data.unwrap()["code"], "thread_busy");
        assert!(
            error.message.contains("thread-a"),
            "message must preserve caller details"
        );
    }

    #[test]
    fn thread_busy_does_not_collide_with_existing_codes() {
        let busy = RpcError::thread_busy("busy").code;
        assert_ne!(busy, RpcError::not_initialized().code);
        assert_ne!(busy, RpcError::unknown_thread("t").code);
        assert_ne!(busy, RpcError::turn_in_progress("t").code);
        assert_ne!(busy, RpcError::model_not_found("m").code);
        assert_ne!(busy, RpcError::stale_context("t").code);
        assert_ne!(busy, RpcError::model_not_configured(&[]).code);
    }

    #[test]
    fn request_envelope_parses_string_id() {
        let raw = r#"{"jsonrpc":"2.0","id":"perm-3","method":"x","params":{}}"#;
        let req: RequestEnvelope = serde_json::from_str(raw).unwrap();
        assert!(matches!(req.id, RequestId::Str(ref s) if s == "perm-3"));
    }

    #[test]
    fn client_response_parses_reverse_request_reply() {
        let raw = r#"{"jsonrpc":"2.0","id":"perm-3","result":{"decision":"allow_once"}}"#;
        let resp: ClientResponse = serde_json::from_str(raw).unwrap();
        assert!(matches!(resp.id, RequestId::Str(ref s) if s == "perm-3"));
        assert_eq!(resp.result.as_ref().unwrap()["decision"], "allow_once");
        assert!(resp.error.is_none());
    }

    #[test]
    fn reverse_request_serializes_with_flat_envelope() {
        let reverse = ReverseRequest {
            jsonrpc: JSONRPC_VERSION,
            id: "perm-1".into(),
            method: "item/toolCall/requestApproval",
            params: serde_json::json!({"tool_name": "bash"}),
        };
        let v: Value = serde_json::to_value(&reverse).unwrap();
        assert_eq!(v["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(v["id"], "perm-1");
        assert_eq!(v["method"], "item/toolCall/requestApproval");
        assert_eq!(v["params"]["tool_name"], "bash");
        assert!(
            v.get("reverse_request").is_none(),
            "reverse request must not nest: {v}"
        );
    }

    #[test]
    fn request_envelope_params_defaults_to_null() {
        let raw = r#"{"id":7,"method":"ping"}"#;
        let req: RequestEnvelope = serde_json::from_str(raw).unwrap();
        assert!(req.params.is_null());
        assert!(req.jsonrpc.is_none());
    }

    #[test]
    fn notification_serializes_with_jsonrpc_and_method_tag() {
        let n = Notification::TurnStarted {
            thread_id: "t1".into(),
            turn_id: "u1".into(),
            started_at: None,
        };
        let v: Value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert_eq!(v["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(v["method"], "turn/started");
        assert_eq!(v["params"]["thread_id"], "t1");
        assert!(
            v.get("notification").is_none(),
            "flattened envelope must not nest under `notification`"
        );
    }

    #[test]
    fn item_serializes_with_camel_case_type_tag() {
        let item = Item::UserMessage {
            id: "i1".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        };
        let v: Value = serde_json::to_value(&item).unwrap();
        assert_eq!(v["type"], "userMessage");
        assert_eq!(v["text"], "hi");
    }

    #[test]
    fn item_tool_call_omits_none_result() {
        let item = Item::ToolCall {
            id: "i1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            input: serde_json::json!({"cmd":"ls"}),
            status: ToolStatus::Running,
            result: None,
            images: Vec::new(),
            truncated: false,
            generating_tokens: None,
        };
        let v: Value = serde_json::to_value(&item).unwrap();
        assert_eq!(v["type"], "toolCall");
        assert_eq!(v["status"], "running");
        assert!(v.get("result").is_none(), "None result must be omitted");
    }

    #[test]
    fn turn_completed_omits_none_error() {
        let n = Notification::TurnCompleted {
            thread_id: "t1".into(),
            turn_id: "u1".into(),
            status: TurnStatus::Completed,
            error: None,
            completed_at: None,
            started_at: None,
            duration_ms: None,
        };
        let v: Value = serde_json::to_value(&n).unwrap();
        assert_eq!(v["params"]["status"], "completed");
        assert!(v["params"].get("error").is_none());
    }

    #[test]
    fn token_usage_notification_includes_cache_fields() {
        let n = Notification::TokenUsage {
            thread_id: "t1".into(),
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 3,
            cache_creation_input_tokens: 100,
            cache_read_input_tokens: 200,
            prompt_total_tokens: 300,
            total_input_tokens: 1_000,
            total_output_tokens: 300,
            total_cache_creation_input_tokens: 500,
            total_cache_read_input_tokens: 700,
            subagent_input_tokens: 11,
            subagent_output_tokens: 22,
            subagent_cache_read_tokens: 33,
        };
        let v: Value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert_eq!(v["method"], "thread/tokenUsage/updated");
        assert_eq!(v["params"]["input_tokens"], 10);
        assert_eq!(v["params"]["output_tokens"], 3);
        assert_eq!(v["params"]["cache_creation_input_tokens"], 100);
        assert_eq!(v["params"]["cache_read_input_tokens"], 200);
        assert_eq!(v["params"]["prompt_total_tokens"], 300);
        assert_eq!(v["params"]["total_input_tokens"], 1_000);
        assert_eq!(v["params"]["total_output_tokens"], 300);
        // subagent 三个值走 snake_case（与其它用量字段同款），且不并入 total_*。
        assert_eq!(v["params"]["subagent_input_tokens"], 11);
        assert_eq!(v["params"]["subagent_output_tokens"], 22);
        assert_eq!(v["params"]["subagent_cache_read_tokens"], 33);
        assert_eq!(v["params"]["total_cache_creation_input_tokens"], 500);
        assert_eq!(v["params"]["total_cache_read_input_tokens"], 700);
    }

    /// 通知形状模板：构造 `Notification::X` → `to_value` → 断言 `method`、完整
    /// `params` 线上形状与投递路由（`delivery()` / `thread_key()`）。
    ///
    /// 这些变体都是「直接携带权威值」的纯形状帧，此前每条复制一份同样的断言；
    /// 收成一张表后增改变体只需改一行。`delivery()` 与 `thread_key()` 的路由
    /// 语义逐行钉住（列表层恒推 / 全局层恒推 / 内容层按 thread 过滤），改错
    /// 任一分类都会在这里失败。`None` 省略、显式 `null`、`Side*` `deny_unknown_fields`
    /// 与错误码防碰撞各有专门用例，不在此表。
    #[test]
    fn notification_wire_shapes_and_routing_match_the_table() {
        struct Case {
            name: &'static str,
            notification: Notification,
            method: &'static str,
            params: Value,
            delivery: Delivery,
            thread_key: Option<&'static str>,
        }

        let tag_names = std::collections::BTreeMap::from([("red".to_string(), "紧急".to_string())]);
        let cases = [
            Case {
                name: "thread/modelChanged",
                notification: Notification::ModelChanged {
                    thread_id: "t1".into(),
                    model: "model-b".into(),
                },
                method: "thread/modelChanged",
                params: serde_json::json!({ "thread_id": "t1", "model": "model-b" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/permissionModeChanged",
                notification: Notification::PermissionModeChanged {
                    thread_id: "t1".into(),
                    mode: crate::thread_store::ThreadMode::Yolo,
                },
                method: "thread/permissionModeChanged",
                params: serde_json::json!({ "thread_id": "t1", "mode": "yolo" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/reasoningEffortChanged",
                notification: Notification::ReasoningEffortChanged {
                    thread_id: "t1".into(),
                    effort: Some("high".into()),
                },
                method: "thread/reasoningEffortChanged",
                params: serde_json::json!({ "thread_id": "t1", "effort": "high" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/preserveThinkingChanged",
                notification: Notification::PreserveThinkingChanged {
                    thread_id: "t1".into(),
                    preserve: false,
                },
                method: "thread/preserveThinkingChanged",
                params: serde_json::json!({ "thread_id": "t1", "preserve": false }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/titleChanged",
                notification: Notification::TitleChanged {
                    thread_id: "t1".into(),
                    title: "修复登录报错".into(),
                },
                method: "thread/titleChanged",
                params: serde_json::json!({ "thread_id": "t1", "title": "修复登录报错" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/tagChanged",
                notification: Notification::TagChanged {
                    thread_id: "t1".into(),
                    tag: Some("red".into()),
                },
                method: "thread/tagChanged",
                params: serde_json::json!({ "thread_id": "t1", "tag": "red" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/avatarChanged",
                notification: Notification::AvatarChanged {
                    thread_id: "t1".into(),
                    avatar: Some("🦊".into()),
                },
                method: "thread/avatarChanged",
                params: serde_json::json!({ "thread_id": "t1", "avatar": "🦊" }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/groupsChanged",
                notification: Notification::GroupsChanged {
                    workspace: "/p".into(),
                },
                method: "thread/groupsChanged",
                params: serde_json::json!({ "workspace": "/p" }),
                delivery: Delivery::List,
                thread_key: None,
            },
            Case {
                name: "thread/listChanged",
                notification: Notification::ListChanged {},
                method: "thread/listChanged",
                params: serde_json::json!({}),
                delivery: Delivery::List,
                thread_key: None,
            },
            Case {
                name: "ui/tagNames/updated",
                notification: Notification::TagNamesUpdated { tag_names },
                method: "ui/tagNames/updated",
                params: serde_json::json!({ "tag_names": { "red": "紧急" } }),
                delivery: Delivery::Global,
                thread_key: None,
            },
            Case {
                name: "ui/language/updated",
                notification: Notification::LanguageUpdated {
                    language: "en".to_string(),
                },
                method: "ui/language/updated",
                params: serde_json::json!({ "language": "en" }),
                delivery: Delivery::Global,
                thread_key: None,
            },
            Case {
                name: "thread/notice",
                notification: Notification::Notice {
                    thread_id: "t1".into(),
                    level: yi_agent_core::NoticeLevel::Warn,
                    text: "该模型不支持所配推理档，已忽略".into(),
                },
                method: "thread/notice",
                params: serde_json::json!({
                    "thread_id": "t1",
                    "level": "Warn",
                    "text": "该模型不支持所配推理档，已忽略",
                }),
                delivery: Delivery::Content,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/reasoningDelta",
                notification: Notification::ReasoningDelta {
                    thread_id: "t1".into(),
                    text: "thinking".into(),
                    kind: yi_agent_core::ReasoningKind::Summary,
                },
                method: "thread/reasoningDelta",
                params: serde_json::json!({
                    "thread_id": "t1",
                    "text": "thinking",
                    "kind": "Summary",
                }),
                delivery: Delivery::Content,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/status/updated",
                notification: Notification::ThreadStatusUpdated {
                    thread_id: "t1".into(),
                    status: ThreadStatus::AwaitingApproval,
                },
                method: "thread/status/updated",
                params: serde_json::json!({
                    "thread_id": "t1",
                    "status": "awaiting_approval",
                }),
                delivery: Delivery::List,
                thread_key: Some("t1"),
            },
            Case {
                name: "process/updated",
                notification: Notification::ProcessUpdated {
                    thread_id: "t1".into(),
                    process_id: "proc_1".into(),
                    state: "running".into(),
                },
                method: "process/updated",
                params: serde_json::json!({
                    "thread_id": "t1",
                    "process_id": "proc_1",
                    "state": "running",
                }),
                delivery: Delivery::Content,
                thread_key: Some("t1"),
            },
            Case {
                name: "ui/settings/updated",
                notification: Notification::UiSettingsUpdated {
                    theme: "light".into(),
                },
                method: "ui/settings/updated",
                params: serde_json::json!({ "theme": "light" }),
                delivery: Delivery::Global,
                thread_key: None,
            },
            Case {
                name: "items/completed",
                notification: Notification::ItemsCompleted {
                    thread_id: "t1".to_string(),
                    items: vec![Item::UserMessage {
                        id: "user-1".to_string(),
                        text: "hi".to_string(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        links: Vec::new(),
                        quotes: Vec::new(),
                    }],
                },
                method: "items/completed",
                params: serde_json::json!({
                    "thread_id": "t1",
                    "items": [{ "type": "userMessage", "id": "user-1", "text": "hi" }],
                }),
                delivery: Delivery::Content,
                thread_key: Some("t1"),
            },
            Case {
                name: "thread/historyReady",
                notification: Notification::ThreadHistoryReady {
                    thread_id: "t1".to_string(),
                    request_token: "tok-9".to_string(),
                },
                method: "thread/historyReady",
                params: serde_json::json!({ "thread_id": "t1", "request_token": "tok-9" }),
                delivery: Delivery::Content,
                thread_key: Some("t1"),
            },
            Case {
                name: "agent/runningCount/updated",
                notification: Notification::AgentRunningCountUpdated { count: 3 },
                method: "agent/runningCount/updated",
                params: serde_json::json!({ "count": 3 }),
                delivery: Delivery::List,
                thread_key: None,
            },
        ];

        for case in &cases {
            let v: Value =
                serde_json::to_value(NotificationEnvelope::new(&case.notification)).unwrap();
            assert_eq!(v["method"], case.method, "{}: method", case.name);
            assert_eq!(v["params"], case.params, "{}: params", case.name);
            assert_eq!(
                case.notification.delivery(),
                case.delivery,
                "{}: delivery",
                case.name
            );
            assert_eq!(
                case.notification.thread_key(),
                case.thread_key,
                "{}: thread_key",
                case.name
            );
        }
    }

    /// 清覆盖(`effort: None`)时 `effort` 键必须缺省,而不是显式 `null`:
    /// 客户端据此区分「没有值」与「本次没带」——与 `model_ref` 的既有约定一致。
    #[test]
    fn cleared_reasoning_effort_omits_the_field() {
        let n = Notification::ReasoningEffortChanged {
            thread_id: "t1".into(),
            effort: None,
        };
        let v: Value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert_eq!(v["method"], "thread/reasoningEffortChanged");
        assert!(
            v["params"].get("effort").is_none(),
            "a cleared override must omit the field: {v}"
        );
    }

    /// 清除头像必须是**显式 null**，而不是键被省略：客户端读 `avatar === null`
    /// 即知「恢复默认」，靠 `undefined` 在跨端解码里并不等价。
    #[test]
    fn avatar_changed_notification_serializes_a_cleared_avatar_as_null() {
        let n = Notification::AvatarChanged {
            thread_id: "t1".into(),
            avatar: None,
        };
        let v: Value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        assert!(
            v["params"].as_object().unwrap().contains_key("avatar"),
            "avatar 键必须存在: {v}"
        );
        assert!(v["params"]["avatar"].is_null(), "清除必须是显式 null: {v}");
    }

    #[test]
    fn tag_changed_notification_serializes_a_cleared_tag_as_null() {
        let n = Notification::TagChanged {
            thread_id: "t1".into(),
            tag: None,
        };
        let v: Value = serde_json::to_value(NotificationEnvelope::new(&n)).unwrap();
        // 必须**存在且为 null**，而不是整个键被省略：前者客户端读 `tag === null`
        // 即知「清除」，后者只能靠 `undefined`，两者在跨端解码里并不等价。
        assert!(
            v["params"].as_object().unwrap().contains_key("tag"),
            "tag 键必须存在: {v}"
        );
        assert!(v["params"]["tag"].is_null(), "清除必须是显式 null: {v}");
    }

    #[test]
    fn thread_status_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(ThreadStatus::Idle).unwrap(),
            serde_json::json!("idle")
        );
        assert_eq!(
            serde_json::to_value(ThreadStatus::Running).unwrap(),
            serde_json::json!("running")
        );
        assert_eq!(
            serde_json::to_value(ThreadStatus::AwaitingApproval).unwrap(),
            serde_json::json!("awaiting_approval")
        );
    }

    #[test]
    fn user_message_attachments_round_trip() {
        let item = Item::UserMessage {
            id: "user-1".into(),
            text: "总结这份文件".into(),
            attachments: vec![Attachment {
                name: "报告.pdf".into(),
                path: ".yi-agent/attachments/t1/a1b2c3d4-报告.pdf".into(),
                mime: Some("application/pdf".into()),
                size: 1234,
            }],
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["attachments"][0]["name"], "报告.pdf");
        assert_eq!(json["attachments"][0]["size"], 1234);
        assert_eq!(serde_json::from_value::<Item>(json).unwrap(), item);
    }

    #[test]
    fn empty_attachments_are_omitted_on_the_wire() {
        // 旧前端/旧服务端兼容：没有附件时不得多出一个 null 字段。
        let item = Item::UserMessage {
            id: "u".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert!(json.get("attachments").is_none(), "got: {json}");
        // 旧线协议（缺字段）必须仍能反序列化。
        let legacy: Item =
            serde_json::from_str(r#"{"type":"userMessage","id":"u","text":"hi"}"#).unwrap();
        assert_eq!(
            legacy, item,
            "legacy wire data without `attachments` must deserialize to an empty vec"
        );
    }

    #[test]
    fn an_item_carries_image_refs_but_never_base64() {
        let item = Item::UserMessage {
            id: "user-turn-1".into(),
            text: "看图".into(),
            attachments: Vec::new(),
            images: vec![ImageRef {
                path: ".yi-agent/attachments/t1/a1b2-x.png".into(),
                media_type: "image/png".into(),
                size: 1234,
                detail: Some("high".into()),
            }],
            links: Vec::new(),
            quotes: Vec::new(),
        };
        let v = serde_json::to_value(&item).unwrap();
        assert_eq!(
            v["images"][0]["path"],
            ".yi-agent/attachments/t1/a1b2-x.png"
        );
        assert_eq!(v["images"][0]["media_type"], "image/png");
        let raw = v.to_string();
        assert!(
            !raw.contains("base64"),
            "an item must never inline image bytes: {raw}"
        );
    }

    #[test]
    fn an_item_without_images_omits_the_field() {
        let item = Item::UserMessage {
            id: "user-turn-1".into(),
            text: "hi".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        };
        assert!(serde_json::to_value(&item).unwrap().get("images").is_none());
    }

    /// thinking 展示条目**绝不**携带凭证：signature / encrypted_content 是服务端
    /// 回传 API 用的协议数据，前端渲染不需要，也不该持有（避免经客户端往返被改写）。
    /// 这条测试是「凭证不下发前端」的回归钉。
    #[test]
    fn thinking_item_serializes_without_credentials() {
        let item = Item::Thinking {
            id: "th_1".into(),
            text: "summary".into(),
            redacted: false,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["type"], "thinking");
        assert_eq!(json["id"], "th_1");
        assert_eq!(json["text"], "summary");
        assert_eq!(json["redacted"], false);
        assert!(json.get("signature").is_none(), "凭证不得下发前端");
        assert!(json.get("encrypted_content").is_none(), "凭证不得下发前端");
        let raw = json.to_string();
        assert!(
            !raw.contains("signature") && !raw.contains("encrypted_content"),
            "thinking item 的 wire 形状不得出现任何凭证字段: {raw}"
        );
    }

    /// 请求参数 camelCase，响应字段 snake_case。写反会让客户端静默读到 null。
    #[test]
    fn side_request_and_response_field_casing() {
        let params: SideTurnStartParams = serde_json::from_value(serde_json::json!({
            "sideId": "s", "requestId": "r", "text": "问题"
        }))
        .unwrap();
        assert_eq!(params.side_id, "s");
        assert_eq!(params.request_id, "r");

        let result = SideOpenResult {
            side_id: "s".into(),
            parent_thread_id: "p".into(),
            status: SideStatusWire::Idle,
            model: "m".into(),
            usage: SideUsageWire::default(),
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["parent_thread_id"], serde_json::json!("p"));
        assert_eq!(value["side_id"], serde_json::json!("s"));
        assert!(
            value.get("parentThreadId").is_none(),
            "responses are snake_case"
        );
    }

    /// 旁支问题不接受附件：多塞字段必须被拒，而不是被静默忽略。
    #[test]
    fn side_turn_start_rejects_unknown_fields() {
        let with_attachments = serde_json::json!({
            "sideId": "s",
            "requestId": "r",
            "text": "问题",
            "attachments": [],
        });
        assert!(serde_json::from_value::<SideTurnStartParams>(with_attachments).is_err());
    }

    /// `side/close` 的两个定位字段都可选，但都缺省时由 RPC 层拒绝（组合校验不在
    /// serde 里）；`turnId` 可选且缺省即「中断当前轮」。
    #[test]
    fn side_close_and_interrupt_optional_fields() {
        let close: SideCloseParams = serde_json::from_value(serde_json::json!({
            "sideId": "s"
        }))
        .unwrap();
        assert_eq!(close.side_id.as_deref(), Some("s"));
        assert!(close.parent_thread_id.is_none());

        let interrupt: SideTurnInterruptParams = serde_json::from_value(serde_json::json!({
            "sideId": "s"
        }))
        .unwrap();
        assert!(interrupt.turn_id.is_none());
    }

    /// 数值字段必须是普通 JSON number：`u64` 若不标注会变成 `bigint`，而 wire 上
    /// 来的是普通 number。
    #[test]
    fn side_turn_completed_notification_serde_shape() {
        let n = SideTurnCompletedNotification {
            side_id: "s".into(),
            seq: 9,
            turn_id: "t".into(),
            status: SideStatusWire::Idle,
            error: None,
            usage: SideUsageWire::default(),
        };
        let value = serde_json::to_value(&n).unwrap();
        assert_eq!(value["seq"], serde_json::json!(9));
        assert_eq!(value["status"], serde_json::json!("idle"));
        assert!(
            value.get("error").is_none(),
            "a successful turn omits `error`"
        );
    }

    /// 三条旁支通知必须带 `method` 与扁平化后的载荷字段（`#[serde(flatten)]`），
    /// 否则客户端读不到 `side_id` / `seq`。
    #[test]
    fn side_notifications_serialize_with_flat_payloads() {
        let cases: Vec<(Notification, &str)> = vec![
            (
                Notification::SideItemUpdated {
                    payload: SideItemUpdatedNotification {
                        side_id: "s".into(),
                        seq: 2,
                        item: Item::AgentMessage {
                            id: "i".into(),
                            text: "x".into(),
                        },
                    },
                },
                "side/itemUpdated",
            ),
            (
                Notification::SideTurnCompleted {
                    payload: SideTurnCompletedNotification {
                        side_id: "s".into(),
                        seq: 3,
                        turn_id: "t".into(),
                        status: SideStatusWire::Idle,
                        error: None,
                        usage: SideUsageWire::default(),
                    },
                },
                "side/turnCompleted",
            ),
            (
                Notification::SideClosed {
                    payload: SideClosedNotification {
                        side_id: "s".into(),
                        parent_thread_id: "p".into(),
                        reason: "user_closed".into(),
                    },
                },
                "side/closed",
            ),
        ];
        for (notification, method) in cases {
            let envelope = serde_json::to_value(NotificationEnvelope::new(&notification)).unwrap();
            assert_eq!(envelope["method"], serde_json::json!(method));
            assert_eq!(envelope["params"]["side_id"], serde_json::json!("s"));
        }
        // `side/closed` 是唯一携带父 id 的帧(客户端据此收起该父下的旁支面板)。
        let closed = serde_json::to_value(NotificationEnvelope::new(&Notification::SideClosed {
            payload: SideClosedNotification {
                side_id: "s".into(),
                parent_thread_id: "p".into(),
                reason: "parent_deleted".into(),
            },
        }))
        .unwrap();
        assert_eq!(closed["params"]["parent_thread_id"], serde_json::json!("p"));
        assert_eq!(
            closed["params"]["reason"],
            serde_json::json!("parent_deleted")
        );
    }

    #[test]
    fn interjection_queued_serializes_with_method_and_is_content_delivery() {
        let n = Notification::InterjectionQueued {
            thread_id: "thread-1".into(),
            turn_id: "turn-1".into(),
            interjection_id: "interject-turn-1-1".into(),
            text: "[来自项目组长] 补充一条约束".into(),
        };
        let v = serde_json::to_value(&n).expect("serialize");
        assert_eq!(v["method"], "turn/interjectionQueued");
        assert_eq!(v["params"]["thread_id"], "thread-1");
        assert_eq!(v["params"]["turn_id"], "turn-1");
        assert_eq!(v["params"]["interjection_id"], "interject-turn-1-1");
        assert_eq!(v["params"]["text"], "[来自项目组长] 补充一条约束");
        assert_eq!(n.thread_key(), Some("thread-1"));
        assert_eq!(n.delivery(), Delivery::Content);
    }

    /// 推理遥测四帧：都带 thread 键、都走内容层按订阅过滤，且线上方法名
    /// 与字段口径（u64 为 JSON 数字、可选字段缺省即省略）符合约定。
    #[test]
    fn inference_notifications_route_to_their_thread_as_content() {
        let started = Notification::InferenceStarted {
            thread_id: "t1".to_string(),
            call_seq: 1,
            model: "m".to_string(),
            prefill_est: 500,
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&started)).unwrap();
        assert_eq!(v["method"], serde_json::json!("thread/inference/started"));
        assert_eq!(v["params"]["call_seq"], serde_json::json!(1));
        assert_eq!(started.thread_key(), Some("t1"));
        assert_eq!(started.delivery(), Delivery::Content);

        let decode = Notification::InferenceDecodeDelta {
            thread_id: "t1".to_string(),
            call_seq: 2,
            text: "{}".to_string(),
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&decode)).unwrap();
        assert_eq!(
            v["method"],
            serde_json::json!("thread/inference/decodeDelta")
        );
        assert_eq!(decode.thread_key(), Some("t1"));
        assert_eq!(decode.delivery(), Delivery::Content);

        let completed = Notification::InferenceCompleted {
            thread_id: "t1".to_string(),
            call_seq: 2,
            model: "m".to_string(),
            input_tokens: Some(800),
            prefill_tokens: Some(0),
            output_tokens: None,
            ttft_ms: Some(90),
            decode_ms: 500,
            total_ms: 590,
            aborted: false,
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&completed)).unwrap();
        assert_eq!(v["method"], serde_json::json!("thread/inference/completed"));
        // u64 在线上必须是 JSON 数字，不是字符串。
        assert_eq!(v["params"]["total_ms"], serde_json::json!(590));
        // `None` 的可选字段必须整键省略，而不是序列化成 null。
        assert!(
            v["params"].get("output_tokens").is_none(),
            "absent optional must be omitted: {v:?}"
        );
        // 100% 命中缓存时 `Some(0)` 必须保留成数字 0（区别于未上报 usage 的省略）。
        assert_eq!(v["params"]["prefill_tokens"], serde_json::json!(0));
        assert_eq!(completed.thread_key(), Some("t1"));
        assert_eq!(completed.delivery(), Delivery::Content);

        let tool = Notification::InferenceToolTiming {
            thread_id: "t1".to_string(),
            call_id: "c1".to_string(),
            name: "edit".to_string(),
            duration_ms: 18,
        };
        let v = serde_json::to_value(NotificationEnvelope::new(&tool)).unwrap();
        assert_eq!(
            v["method"],
            serde_json::json!("thread/inference/toolTiming")
        );
        assert_eq!(v["params"]["duration_ms"], serde_json::json!(18));
        assert_eq!(tool.thread_key(), Some("t1"));
        assert_eq!(tool.delivery(), Delivery::Content);
    }
}
