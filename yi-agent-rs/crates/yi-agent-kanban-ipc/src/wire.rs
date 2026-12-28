use serde::{Deserialize, Serialize};

/// 插件说的协议版本。**必须与宿主的 `yi-agent-store::ipc::PROTOCOL_VERSION` 同步**。
///
/// 插件零 `yi-agent-*` 依赖，协议只能手写复刻，版本号也只能手抄——这正是它
/// 曾经停在 1、而宿主已到 2 的原因：daemon 严格拒绝版本不匹配，于是"建会话"
/// 这条路从 v2 起一直是断的，卡片永远停在 queued。
///
/// 宿主的 `wire` 形状（信封字段、命令/回复变体）在两版之间**没有变**，
/// 变版本号只是为了拒绝旧 daemon 时给出清晰错误而非解析错误。
/// 版本号的单一对照物是 `contracts/fixtures/ipc-protocol.json`：
/// 宿主与插件各自读同一份公共夹具，侧改一侧而没同步就会测试失败。
pub const PROTOCOL_VERSION: u32 = 4;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub protocol_version: u32,
    pub request_id: String,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    CreateAutonomousSession {
        objective: String,
        workdir: String,
    },
    ListTaskSummaries {
        session_id: Option<String>,
        active_only: bool,
    },
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<serde_json::Value>,
    pub result: Reply,
}

/// 响应结果。用 `Reply` 而非 `Result` 以免与 `std::result::Result` 冲突。
/// `Other` 兜住未来新增的变体，使插件不会因 daemon 升级而解析失败。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type")]
pub enum Reply {
    AutonomousSessionCreated {
        session_id: String,
        root_task_id: String,
    },
    TaskSummaries {
        tasks: Vec<TaskSummary>,
    },
    Status {
        high_water_event_id: i64,
    },
    Error {
        code: String,
        message: Option<String>,
    },
    Other {
        value: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub task_id: String,
    pub state: String,
    pub is_root: bool,
}

impl<'de> Deserialize<'de> for Reply {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        let value = serde_json::Value::deserialize(deserializer)?;
        let tag = value
            .get("type")
            .and_then(|tag| tag.as_str())
            .ok_or_else(|| D::Error::custom("reply is missing its `type` tag"))?
            .to_owned();
        match tag.as_str() {
            "AutonomousSessionCreated" => {
                #[derive(Deserialize)]
                struct Shape {
                    session_id: String,
                    root_task_id: String,
                }
                let shape: Shape = serde_json::from_value(value).map_err(D::Error::custom)?;
                Ok(Reply::AutonomousSessionCreated {
                    session_id: shape.session_id,
                    root_task_id: shape.root_task_id,
                })
            }
            "TaskSummaries" => {
                #[derive(Deserialize)]
                struct Shape {
                    tasks: Vec<TaskSummary>,
                }
                let shape: Shape = serde_json::from_value(value).map_err(D::Error::custom)?;
                Ok(Reply::TaskSummaries { tasks: shape.tasks })
            }
            "Status" => {
                #[derive(Deserialize)]
                struct Shape {
                    high_water_event_id: i64,
                }
                let shape: Shape = serde_json::from_value(value).map_err(D::Error::custom)?;
                Ok(Reply::Status {
                    high_water_event_id: shape.high_water_event_id,
                })
            }
            "Error" => {
                let code = value
                    .get("code")
                    .and_then(|code| code.as_str())
                    .unwrap_or("Internal")
                    .to_owned();
                let message = value
                    .get("message")
                    .and_then(|message| message.as_str())
                    .map(str::to_owned);
                Ok(Reply::Error { code, message })
            }
            _ => Ok(Reply::Other { value }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表驱动用例：`(case 名, 驱动闭包)`，失败消息必须带上 case 名。
    type CaseFn = (&'static str, fn(&str));

    /// 与宿主共用的 IPC 协议版本契约（公共夹具，宿主 `yi-agent-store` 读同一份）。
    const IPC_CONTRACT: &str = include_str!("../../../contracts/fixtures/ipc-protocol.json");

    #[test]
    fn the_plugin_speaks_the_version_the_shared_contract_declares() {
        let contract: serde_json::Value =
            serde_json::from_str(IPC_CONTRACT).expect("契约必须是合法 JSON");
        let declared = contract["protocolVersion"]
            .as_u64()
            .expect("契约必须声明 protocolVersion") as u32;
        assert_eq!(
            declared, PROTOCOL_VERSION,
            "契约说 {declared}、插件说 {PROTOCOL_VERSION}：daemon 会拒绝插件的每一个请求"
        );
    }

    #[test]
    fn wire_payloads_match_the_daemon_shape() {
        let cases: &[CaseFn] = &[
            ("create_request_uses_the_daemons_tag", |name| {
                let envelope = RequestEnvelope {
                    protocol_version: PROTOCOL_VERSION,
                    request_id: "1".into(),
                    command: Command::CreateAutonomousSession {
                        objective: "implement the plan".into(),
                        workdir: "/tmp/worktree".into(),
                    },
                };
                let json = serde_json::to_string(&envelope).unwrap();
                assert_eq!(
                    json,
                    format!(
                        r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"1","command":{{"type":"CreateAutonomousSession","objective":"implement the plan","workdir":"/tmp/worktree"}}}}"#
                    ),
                    "case `{name}`"
                );
            }),
            ("task_summaries_request_serializes_both_fields", |name| {
                let envelope = RequestEnvelope {
                    protocol_version: PROTOCOL_VERSION,
                    request_id: "2".into(),
                    command: Command::ListTaskSummaries {
                        session_id: None,
                        active_only: false,
                    },
                };
                let json = serde_json::to_string(&envelope).unwrap();
                assert_eq!(
                    json,
                    format!(
                        r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"2","command":{{"type":"ListTaskSummaries","session_id":null,"active_only":false}}}}"#
                    ),
                    "case `{name}`"
                );
            }),
            ("create_response_round_trips", |name| {
                let json = format!(
                    r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"1","result":{{"type":"AutonomousSessionCreated","session_id":"s1","root_task_id":"t1"}}}}"#
                );
                let envelope: ResponseEnvelope = serde_json::from_str(&json).unwrap();
                assert_eq!(
                    envelope.protocol_version, PROTOCOL_VERSION,
                    "case `{name}`: protocol_version"
                );
                assert_eq!(envelope.request_id, "1", "case `{name}`: request_id");
                assert_eq!(
                    envelope.result,
                    Reply::AutonomousSessionCreated {
                        session_id: "s1".into(),
                        root_task_id: "t1".into(),
                    },
                    "case `{name}`: result"
                );
                let back: ResponseEnvelope =
                    serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
                assert_eq!(
                    back, envelope,
                    "case `{name}`: re-serialized form decodes equally"
                );
            }),
            ("task_summaries_response_round_trips", |name| {
                let json = format!(
                    r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"2","result":{{"type":"TaskSummaries","tasks":[{{"task_id":"t1","state":"running","is_root":true}}]}}}}"#
                );
                let envelope: ResponseEnvelope = serde_json::from_str(&json).unwrap();
                assert_eq!(
                    envelope.result,
                    Reply::TaskSummaries {
                        tasks: vec![TaskSummary {
                            task_id: "t1".into(),
                            state: "running".into(),
                            is_root: true,
                        }],
                    },
                    "case `{name}`: result"
                );
                let back: ResponseEnvelope =
                    serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
                assert_eq!(
                    back, envelope,
                    "case `{name}`: re-serialized form decodes equally"
                );
            }),
            ("error_response_round_trips", |name| {
                let json = format!(
                    r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"3","result":{{"type":"Error","code":"InvalidState","message":"workdir does not exist: /nope"}}}}"#
                );
                let envelope: ResponseEnvelope = serde_json::from_str(&json).unwrap();
                assert_eq!(
                    envelope.result,
                    Reply::Error {
                        code: "InvalidState".into(),
                        message: Some("workdir does not exist: /nope".into()),
                    },
                    "case `{name}`: result"
                );
                let back: ResponseEnvelope =
                    serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
                assert_eq!(
                    back, envelope,
                    "case `{name}`: re-serialized form decodes equally"
                );
            }),
        ];
        for (name, run) in cases {
            run(name);
        }
    }

    #[test]
    fn an_unknown_reply_variant_decodes_as_other_instead_of_failing() {
        // 前向兼容：daemon 新增变体不应让插件解析崩溃。
        let json = format!(
            r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":"4","result":{{"type":"SomethingBrandNew","x":1}}}}"#
        );
        let envelope: ResponseEnvelope = serde_json::from_str(&json).unwrap();
        assert!(matches!(envelope.result, Reply::Other { .. }));
    }
}
