use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

use crate::process::manager::{
    MAX_READ_WAIT_SEC, OnExitPolicy, ProcessManager, ProcessSelector, ProcessStartOptions,
};

const DEFAULT_READ_MAX_BYTES: usize = 64 * 1024;

/// The `command` field's description, naming the shell the host actually uses.
fn command_description(is_windows: bool) -> &'static str {
    if is_windows {
        "PowerShell command to run as a managed background process."
    } else {
        "Shell command to run as a managed background process."
    }
}

pub struct ProcessStartTool {
    manager: Arc<ProcessManager>,
}

impl ProcessStartTool {
    pub fn new(manager: Arc<ProcessManager>) -> Self {
        Self { manager }
    }
}

#[derive(Debug, Deserialize)]
struct ProcessStartArgs {
    command: String,
    name: Option<String>,
    cwd: Option<PathBuf>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    on_exit: OnExitPolicy,
    ready_pattern: Option<String>,
    ready_timeout_sec: Option<u64>,
    /// 严格 boolean：缺省为 false。`serde(default)` 只在**字段不存在**时给默认值，
    /// 显式的 `"true"` / `null` / `1` 仍会被 serde 拒绝（类型不符），这正是要的。
    #[serde(default)]
    prevent_idle_sleep: bool,
}

#[async_trait]
impl Tool for ProcessStartTool {
    fn name(&self) -> &str {
        "process_start"
    }

    fn description(&self) -> &str {
        "Start a managed background process and optionally wait for readiness output."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": command_description(cfg!(windows))
                },
                "name": {
                    "type": "string",
                    "description": "Optional unique human-friendly process name. Empty strings and whitespace-only names are treated as omitted."
                },
                "cwd": {
                    "type": "string",
                    "description": "Optional working directory, absolute or relative to the workspace root."
                },
                "env": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Optional environment variables to set for the process."
                },
                "on_exit": {
                    "type": "string",
                    "enum": ["kill", "keep"],
                    "default": "kill",
                    "description": "Shutdown policy for this process when the agent exits."
                },
                "ready_pattern": {
                    "type": "string",
                    "description": "Optional stdout/stderr substring that marks the process ready. An empty string is treated as omitted; nonempty whitespace patterns are preserved."
                },
                "ready_timeout_sec": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Seconds to wait for ready_pattern before returning with a warning."
                },
                "prevent_idle_sleep": {
                    "type": "boolean",
                    "default": false,
                    "description": "Request idle-sleep protection for finite background work while the owning app-server session is alive. Default false; do not enable for persistent servers/watchers. Independent of readiness and on_exit. Other entrypoints only retain this intent; they do not own a sleep assertion."
                }
            },
            "required": ["command"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: ProcessStartArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(err) => return ToolResult::error(format!("invalid arguments: {err}")),
        };

        let opts = ProcessStartOptions {
            command: args.command,
            name: args.name,
            cwd: args.cwd,
            env: args.env,
            on_exit: args.on_exit,
            ready_pattern: args.ready_pattern,
            ready_timeout_sec: args.ready_timeout_sec,
            prevent_idle_sleep: args.prevent_idle_sleep,
        };

        match self.manager.start(opts).await {
            Ok(result) => json_result(&result),
            Err(err) => ToolResult::error(err),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: true,
            read_only: false,
            version: None,
        }
    }
}

pub struct ProcessListTool {
    manager: Arc<ProcessManager>,
}

impl ProcessListTool {
    pub fn new(manager: Arc<ProcessManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for ProcessListTool {
    fn name(&self) -> &str {
        "process_list"
    }

    fn description(&self) -> &str {
        "List managed background processes."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn call(&self, _args: Value) -> ToolResult {
        json_result(&self.manager.list())
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

pub struct ProcessReadTool {
    manager: Arc<ProcessManager>,
}

impl ProcessReadTool {
    pub fn new(manager: Arc<ProcessManager>) -> Self {
        Self { manager }
    }
}

#[derive(Debug, Deserialize)]
struct ProcessReadArgs {
    process_id: Option<String>,
    name: Option<String>,
    cursor: Option<u64>,
    max_bytes: Option<usize>,
    #[serde(default)]
    wait_sec: Option<u64>,
}

#[async_trait]
impl Tool for ProcessReadTool {
    fn name(&self) -> &str {
        "process_read"
    }

    fn description(&self) -> &str {
        "Read buffered stdout and stderr from a managed background process. Provide exactly one nonblank process_id or name. Omit the other field; empty strings and whitespace-only values are treated as omitted. Set wait_sec to block until new output appears, the process exits, or wait_sec elapses."
    }

    fn schema(&self) -> Value {
        process_selector_schema(serde_json::json!({
            "cursor": {
                "type": "integer",
                "minimum": 0,
                "description": "Optional output cursor returned by a previous process_read call."
            },
            "max_bytes": {
                "type": "integer",
                "minimum": 1,
                "default": DEFAULT_READ_MAX_BYTES,
                "description": "Maximum bytes to return from each stream. Defaults to 64 KiB."
            },
            "wait_sec": {
                "type": "integer",
                "minimum": 0,
                "maximum": MAX_READ_WAIT_SEC,
                "default": 0,
                "description": "Optional blocking wait in seconds (0-300, default 0). With 0 the call returns immediately. With a positive value the call blocks until new output arrives after cursor, the process exits, or wait_sec expires, and then returns the same result shape as a non-blocking read."
            }
        }))
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: ProcessReadArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(err) => return ToolResult::error(format!("invalid arguments: {err}")),
        };
        let selector = match selector_from_args(args.process_id, args.name) {
            Ok(selector) => selector,
            Err(err) => return ToolResult::error(err),
        };
        let max_bytes = args.max_bytes.unwrap_or(DEFAULT_READ_MAX_BYTES);
        if max_bytes == 0 {
            return ToolResult::error("max_bytes must be greater than 0");
        }

        let wait_sec = args.wait_sec.unwrap_or(0).min(MAX_READ_WAIT_SEC);
        match self
            .manager
            .read_wait(
                selector,
                args.cursor,
                max_bytes,
                Duration::from_secs(wait_sec),
            )
            .await
        {
            Ok(result) => json_result(&result),
            Err(err) => ToolResult::error(err),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

pub struct ProcessKillTool {
    manager: Arc<ProcessManager>,
}

impl ProcessKillTool {
    pub fn new(manager: Arc<ProcessManager>) -> Self {
        Self { manager }
    }
}

#[derive(Debug, Deserialize)]
struct ProcessKillArgs {
    process_id: Option<String>,
    name: Option<String>,
}

#[async_trait]
impl Tool for ProcessKillTool {
    fn name(&self) -> &str {
        "process_kill"
    }

    fn description(&self) -> &str {
        "Kill a managed background process. Provide exactly one nonblank process_id or name. Omit the other field; empty strings and whitespace-only values are treated as omitted."
    }

    fn schema(&self) -> Value {
        process_selector_schema(serde_json::json!({}))
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: ProcessKillArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(err) => return ToolResult::error(format!("invalid arguments: {err}")),
        };
        let selector = match selector_from_args(args.process_id, args.name) {
            Ok(selector) => selector,
            Err(err) => return ToolResult::error(err),
        };

        match self.manager.kill(selector).await {
            Ok(()) => ToolResult::text("killed"),
            Err(err) => ToolResult::error(err),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: true,
            read_only: false,
            version: None,
        }
    }
}

fn selector_from_args(
    process_id: Option<String>,
    name: Option<String>,
) -> Result<ProcessSelector, String> {
    // Providers may fill unused optional string fields with blank placeholders.
    // Count only nonblank selectors, without rewriting meaningful names or ids.
    let process_id = process_id.filter(|value| !value.trim().is_empty());
    let name = name.filter(|value| !value.trim().is_empty());
    match (process_id, name) {
        (Some(process_id), None) => Ok(ProcessSelector::Id(process_id)),
        (None, Some(name)) => Ok(ProcessSelector::Name(name)),
        (None, None) => Err("exactly one of process_id or name is required".to_string()),
        (Some(_), Some(_)) => Err("provide exactly one of process_id or name".to_string()),
    }
}

fn process_selector_schema(extra_properties: Value) -> Value {
    let mut properties = serde_json::json!({
        "process_id": {
            "type": "string",
            "description": "Optional managed process id returned by process_start or process_list. Provide exactly one of process_id or name; omit name when using process_id. Empty strings and whitespace-only values are treated as omitted."
        },
        "name": {
            "type": "string",
            "description": "Optional unique managed process name. Provide exactly one of process_id or name; omit process_id when using name. Empty strings and whitespace-only values are treated as omitted."
        }
    });
    if let (Some(base), Some(extra)) = (properties.as_object_mut(), extra_properties.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }

    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": []
    })
}

fn json_result<T: serde::Serialize>(value: &T) -> ToolResult {
    match serde_json::to_string_pretty(value) {
        Ok(json) => ToolResult::text(json),
        Err(err) => ToolResult::error(format!("failed to serialize result: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::Value;
    use tempfile::TempDir;
    use yi_agent_core::{ContentBlock, Tool};

    use crate::process::manager::ProcessManager;

    use super::{ProcessKillTool, ProcessListTool, ProcessReadTool, ProcessStartTool};

    fn text(result: &yi_agent_core::ToolResult) -> &str {
        match &result.content[0] {
            ContentBlock::Text(text) => text,
            _ => panic!("expected text content"),
        }
    }

    fn sleep_30() -> &'static str {
        if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        }
    }

    fn ready_then_sleep(word: &str, secs: u32) -> String {
        if cfg!(windows) {
            format!("[Console]::Out.Write('{word}'); Start-Sleep -Seconds {secs}")
        } else {
            format!("printf {word}; sleep {secs}")
        }
    }

    #[tokio::test]
    async fn process_tools_start_list_read_kill() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let start = ProcessStartTool::new(manager.clone());
        let list = ProcessListTool::new(manager.clone());
        let read = ProcessReadTool::new(manager.clone());
        let kill = ProcessKillTool::new(manager);

        let started = start
            .call(serde_json::json!({
                "command": ready_then_sleep("ready", 2),
                "name": "dev-server",
                "ready_pattern": "ready",
                "ready_timeout_sec": 2
            }))
            .await;
        assert!(!started.is_error, "{}", text(&started));
        let start_json: Value = serde_json::from_str(text(&started)).unwrap();
        let process_id = start_json["process_id"].as_str().unwrap().to_string();

        let listed = list.call(serde_json::json!({})).await;
        assert!(!listed.is_error, "{}", text(&listed));
        assert!(text(&listed).contains("dev-server"));

        let read_result = read.call(serde_json::json!({ "name": "dev-server" })).await;
        assert!(!read_result.is_error, "{}", text(&read_result));
        assert!(text(&read_result).contains("ready"));

        let killed = kill
            .call(serde_json::json!({ "process_id": process_id }))
            .await;
        assert!(!killed.is_error, "{}", text(&killed));
        assert_eq!(text(&killed), "killed");
    }

    #[tokio::test]
    async fn process_start_ignores_blank_optional_strings() {
        for name in ["", " \t\n", " named process "] {
            let temp = TempDir::new().unwrap();
            let manager = ProcessManager::new(temp.path().to_path_buf());
            let start = ProcessStartTool::new(manager.clone());
            let read = ProcessReadTool::new(manager.clone());
            let result = start.call(serde_json::json!({
                "command": sleep_30(), "name": name, "ready_pattern": "", "ready_timeout_sec": 0,
            })).await;
            if result.is_error {
                manager.shutdown().await.unwrap();
                panic!("blank optional fields should be omitted: {}", text(&result));
            }
            let output: Value = serde_json::from_str(text(&result)).unwrap();
            let args = if name == " named process " {
                serde_json::json!({"name": name, "process_id": ""})
            } else {
                serde_json::json!({"process_id": output["process_id"], "name": name})
            };
            let readable = read.call(args).await;
            manager.shutdown().await.unwrap();
            assert!(!readable.is_error, "{}", text(&readable));
            assert_eq!(
                output["ready"], false,
                "empty readiness pattern must not mark ready"
            );
            assert_eq!(output["status"]["state"], "running");
            assert!(output["start_warning"].is_null());
            if name == " named process " {
                assert_eq!(output["name"], name, "preserve meaningful spaces in names");
            } else {
                assert!(
                    output["name"].is_null(),
                    "blank name should be absent: {output}"
                );
            }
        }
    }

    #[tokio::test]
    async fn process_start_rejects_overflowing_readiness_timeout_before_spawn() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let start = ProcessStartTool::new(manager.clone());
        let attempt =
            tokio::spawn(async move {
                start.call(serde_json::json!({
                "command": sleep_30(), "ready_pattern": "never", "ready_timeout_sec": u64::MAX,
            })).await
            })
            .await;
        let processes = manager.list();
        manager.shutdown().await.unwrap();
        let result = attempt.expect("overflowing timeout must return an error, not panic");
        assert!(result.is_error, "{}", text(&result));
        assert!(
            text(&result).contains("ready_timeout_sec"),
            "{}",
            text(&result)
        );
        assert!(
            processes.is_empty(),
            "invalid timeout must not spawn a child"
        );
    }

    #[tokio::test]
    async fn process_read_rejects_zero_max_bytes() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let read = ProcessReadTool::new(manager);

        let result = read
            .call(serde_json::json!({
                "process_id": "proc_1",
                "max_bytes": 0
            }))
            .await;

        assert!(result.is_error);
        assert!(text(&result).contains("max_bytes must be greater than 0"));
    }

    #[tokio::test]
    async fn process_selector_argument_contract() {
        // 每种合法 kill 输入各用独立 manager/进程，不复用已终止实例。
        for kill_case in [
            "name",
            "id",
            "name-with-null",
            "id-with-null",
            "name-with-empty",
            "id-with-empty",
            "name-with-whitespace",
            "id-with-whitespace",
        ] {
            let temp = TempDir::new().unwrap();
            let manager = ProcessManager::new(temp.path().to_path_buf());
            let start = ProcessStartTool::new(manager.clone());
            let read = ProcessReadTool::new(manager.clone());
            let kill = ProcessKillTool::new(manager.clone());
            let started = start
                .call(serde_json::json!({
                    "command": ready_then_sleep("selector-ready", 30),
                    "name": "selector-contract",
                    "ready_pattern": "selector-ready",
                    "ready_timeout_sec": 5
                }))
                .await;
            assert!(!started.is_error, "{}", text(&started));
            let started_json: Value = serde_json::from_str(text(&started)).unwrap();
            assert_eq!(started_json["ready"], true);
            let id = started_json["process_id"].as_str().unwrap().to_owned();

            let valid_reads = [
                serde_json::json!({"process_id": id}),
                serde_json::json!({"name": "selector-contract"}),
                serde_json::json!({"process_id": id, "name": null}),
                serde_json::json!({"name": "selector-contract", "process_id": null}),
                serde_json::json!({"process_id": id, "name": ""}),
                serde_json::json!({"name": "selector-contract", "process_id": "", "cursor": 0, "max_bytes": 18000}),
                serde_json::json!({"process_id": id, "name": " \t\n"}),
                serde_json::json!({"name": "selector-contract", "process_id": " \t\n"}),
            ];
            for args in valid_reads {
                let result = read.call(args).await;
                assert!(!result.is_error, "{}", text(&result));
                let output: Value = serde_json::from_str(text(&result)).unwrap();
                assert_eq!(output["process_id"], id);
                assert_eq!(output["stdout"], "selector-ready");
            }

            // want 是手工选择的错误类别；不从被测函数计算期望。
            let invalid = [
                (serde_json::json!({}), "exactly one"),
                (
                    serde_json::json!({"process_id": null, "name": null}),
                    "exactly one",
                ),
                (
                    serde_json::json!({"process_id": id, "name": "selector-contract"}),
                    "exactly one",
                ),
                (
                    serde_json::json!({"process_id": " \t\n", "name": ""}),
                    "exactly one",
                ),
                (
                    serde_json::json!({"process_id": "", "name": " \t\n"}),
                    "exactly one",
                ),
                (
                    serde_json::json!({"process_id": "", "name": ""}),
                    "exactly one",
                ),
                (serde_json::json!({"process_id": ""}), "exactly one"),
                (serde_json::json!({"name": ""}), "exactly one"),
                (serde_json::json!({"process_id": " \t\n"}), "exactly one"),
                (serde_json::json!({"name": " \t\n"}), "exactly one"),
                (
                    serde_json::json!({"process_id": 7, "name": "selector-contract"}),
                    "invalid arguments",
                ),
                (
                    serde_json::json!({"process_id": id, "name": false}),
                    "invalid arguments",
                ),
                (
                    serde_json::json!({"process_id": "missing-process"}),
                    "process not found",
                ),
                (
                    serde_json::json!({"name": "missing-process"}),
                    "process not found",
                ),
            ];
            for (args, want) in invalid {
                let before = manager
                    .list()
                    .into_iter()
                    .find(|p| p.process_id == id)
                    .unwrap();
                let read_result = read.call(args.clone()).await;
                assert!(read_result.is_error, "read accepted {args}");
                assert!(text(&read_result).contains(want), "{}", text(&read_result));
                let kill_result = kill.call(args.clone()).await;
                assert!(kill_result.is_error, "kill accepted {args}");
                assert!(text(&kill_result).contains(want), "{}", text(&kill_result));
                let after = manager
                    .list()
                    .into_iter()
                    .find(|p| p.process_id == id)
                    .unwrap();
                assert_eq!(
                    after.status, before.status,
                    "invalid kill changed status: {args}"
                );
                assert_eq!(after.pid, before.pid);
                assert_eq!(after.ready, before.ready);
                let still_readable = read.call(serde_json::json!({"process_id": id})).await;
                assert!(!still_readable.is_error, "{}", text(&still_readable));
                let output: Value = serde_json::from_str(text(&still_readable)).unwrap();
                assert_eq!(output["stdout"], "selector-ready");
            }

            let kill_args = match kill_case {
                "name" => serde_json::json!({"name": "selector-contract"}),
                "id" => serde_json::json!({"process_id": id}),
                "name-with-null" => {
                    serde_json::json!({"name": "selector-contract", "process_id": null})
                }
                "id-with-null" => serde_json::json!({"process_id": id, "name": null}),
                "name-with-empty" => {
                    serde_json::json!({"name": "selector-contract", "process_id": ""})
                }
                "id-with-empty" => serde_json::json!({"process_id": id, "name": ""}),
                "name-with-whitespace" => {
                    serde_json::json!({"name": "selector-contract", "process_id": " \t\n"})
                }
                "id-with-whitespace" => serde_json::json!({"process_id": id, "name": " \t\n"}),
                _ => unreachable!(),
            };
            let killed = kill.call(kill_args).await;
            assert!(!killed.is_error, "{}", text(&killed));
            let snapshot = manager
                .list()
                .into_iter()
                .find(|p| p.process_id == id)
                .unwrap();
            assert_eq!(
                snapshot.status,
                crate::process::manager::ProcessStatus::Killed
            );
            manager.shutdown().await.unwrap();
        }
    }

    #[test]
    fn process_selector_schema_contract() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(ProcessReadTool::new(manager.clone())),
            Box::new(ProcessKillTool::new(manager)),
        ];
        for tool in tools {
            let schema = tool.schema();
            assert_eq!(schema["type"], "object", "{}", tool.name());
            assert_eq!(schema["required"], serde_json::json!([]), "{}", tool.name());
            assert!(
                tool.description().contains("exactly one"),
                "{}",
                tool.name()
            );
            assert!(tool.description().contains("Omit"), "{}", tool.name());
            assert!(
                tool.description().contains("empty string"),
                "{}",
                tool.name()
            );
            for (field, other) in [("process_id", "name"), ("name", "process_id")] {
                assert_eq!(schema["properties"][field]["type"], "string");
                let description = schema["properties"][field]["description"]
                    .as_str()
                    .expect("field description");
                assert!(description.contains("Optional"), "{}.{field}", tool.name());
                assert!(description.contains("omit"), "{}.{field}", tool.name());
                assert!(description.contains(other), "{}.{field}", tool.name());
            }
            for key in ["oneOf", "anyOf", "allOf", "not", "enum", "const"] {
                assert!(schema.get(key).is_none(), "{}: {key}", tool.name());
            }
        }
    }

    #[test]
    fn process_selector_schemas_are_openai_compatible() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(ProcessReadTool::new(manager.clone())),
            Box::new(ProcessKillTool::new(manager)),
        ];

        for tool in tools {
            let schema = tool.schema();
            assert_eq!(schema["type"], "object", "{}", tool.name());
            for keyword in ["oneOf", "anyOf", "allOf", "enum", "const", "not"] {
                assert!(
                    schema.get(keyword).is_none(),
                    "{} contains {keyword}",
                    tool.name()
                );
            }
        }
    }

    #[test]
    fn process_tool_metadata_matches_permissions() {
        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());

        let start = ProcessStartTool::new(manager.clone()).metadata();
        assert!(start.requires_confirmation);
        assert!(!start.read_only);

        let list = ProcessListTool::new(manager.clone()).metadata();
        assert!(!list.requires_confirmation);
        assert!(list.read_only);

        let read = ProcessReadTool::new(manager.clone()).metadata();
        assert!(!read.requires_confirmation);
        assert!(read.read_only);

        let kill = ProcessKillTool::new(Arc::clone(&manager)).metadata();
        assert!(kill.requires_confirmation);
        assert!(!kill.read_only);
    }

    #[test]
    fn process_start_schema_describes_the_platform_shell() {
        let tool = ProcessStartTool::new(ProcessManager::new(std::env::temp_dir()));
        let schema = tool.schema();
        let description = schema["properties"]["command"]["description"]
            .as_str()
            .expect("command description");
        let expected_platform = if cfg!(windows) {
            "PowerShell command"
        } else {
            "Shell command"
        };
        assert!(
            description.starts_with(expected_platform),
            "got {description}"
        );
        assert_eq!(description, super::command_description(cfg!(windows)));
        assert!(super::command_description(true).starts_with("PowerShell command"));
        assert!(super::command_description(false).starts_with("Shell command"));
    }

    #[tokio::test]
    async fn process_read_tool_schema_exposes_wait_sec_and_clamps_high_values() {
        use std::time::Duration;

        use crate::process::manager::{MAX_READ_WAIT_SEC, ProcessSelector};

        let temp = TempDir::new().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let start = ProcessStartTool::new(manager.clone());
        let read = ProcessReadTool::new(manager.clone());

        let schema = read.schema();
        let wait = &schema["properties"]["wait_sec"];
        assert_eq!(wait["type"], "integer", "schema: {schema}");
        assert_eq!(wait["minimum"], 0, "schema: {schema}");
        assert_eq!(wait["maximum"], MAX_READ_WAIT_SEC, "schema: {schema}");
        assert_eq!(wait["default"], 0, "schema: {schema}");
        assert!(
            wait["description"]
                .as_str()
                .is_some_and(|text| text.contains("wait_sec") || text.contains("wait")),
            "schema description must explain the blocking wait: {schema}"
        );
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "wait_sec"),
            "wait_sec must stay optional: {schema}"
        );
        assert!(
            read.description().contains("wait_sec"),
            "description must mention wait_sec: {}",
            read.description()
        );

        let start_result = start
            .call(serde_json::json!({
                "command": ready_then_sleep("ready-token", 30),
                "name": "ready"
            }))
            .await;
        assert!(
            !start_result.is_error,
            "start failed: {}",
            text(&start_result)
        );
        let process_id = manager
            .list()
            .first()
            .expect("started process is registered")
            .process_id
            .clone();
        let mut waited = Duration::ZERO;
        loop {
            let snapshot = manager
                .read(ProcessSelector::Id(process_id.clone()), Some(0), 4096)
                .await
                .unwrap();
            if snapshot.stdout.contains("ready-token") {
                break;
            }
            assert!(waited < Duration::from_secs(5), "no output appeared");
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += Duration::from_millis(20);
        }

        let omitted = read
            .call(serde_json::json!({ "process_id": process_id, "cursor": 0 }))
            .await;
        let zero = read
            .call(serde_json::json!({
                "process_id": process_id,
                "cursor": 0,
                "wait_sec": 0
            }))
            .await;
        assert!(!omitted.is_error, "{}", text(&omitted));
        assert!(!zero.is_error, "{}", text(&zero));
        assert_eq!(
            text(&zero),
            text(&omitted),
            "wait_sec: 0 must behave exactly like an omitted wait_sec"
        );

        // A far out-of-range value must be clamped instead of overflowing or
        // sleeping; with output already buffered the call still returns at once.
        let huge = read
            .call(serde_json::json!({
                "process_id": process_id,
                "cursor": 0,
                "wait_sec": u64::MAX
            }))
            .await;
        assert!(!huge.is_error, "{}", text(&huge));
        assert_eq!(text(&huge), text(&omitted));

        manager.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod sleep_hardening_tests {
    use serde_json::json;
    use yi_agent_core::Tool;

    use super::{ProcessStartArgs, ProcessStartTool};
    use crate::process::manager::ProcessManager;

    /// B1：schema 暴露一个**可选**、默认 false 的严格 boolean。
    #[test]
    fn sleep_hardening_schema_exposes_explicit_boolean() {
        let tool = ProcessStartTool::new(ProcessManager::new(std::env::temp_dir()));
        let schema = tool.schema();
        assert_eq!(
            schema["properties"]["prevent_idle_sleep"]["type"],
            "boolean"
        );
        assert_eq!(schema["properties"]["prevent_idle_sleep"]["default"], false);
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "prevent_idle_sleep"),
            "the intent must stay optional"
        );
    }

    /// B1：省略 / false / true 分别是 false / false / true。
    #[test]
    fn sleep_hardening_omitted_false_true_deserialize_as_expected() {
        let omitted: ProcessStartArgs =
            serde_json::from_value(json!({ "command": "sleep 1" })).unwrap();
        assert!(!omitted.prevent_idle_sleep);

        let explicit_false: ProcessStartArgs =
            serde_json::from_value(json!({ "command": "sleep 1", "prevent_idle_sleep": false }))
                .unwrap();
        assert!(!explicit_false.prevent_idle_sleep);

        let explicit_true: ProcessStartArgs =
            serde_json::from_value(json!({ "command": "sleep 1", "prevent_idle_sleep": true }))
                .unwrap();
        assert!(explicit_true.prevent_idle_sleep);
    }

    /// B1：非 boolean 一律拒绝，而不是被宽松地转成 true/false。
    #[test]
    fn sleep_hardening_non_boolean_is_rejected() {
        for bad in [json!("true"), json!(null), json!(1)] {
            let parsed: Result<ProcessStartArgs, _> = serde_json::from_value(json!({
                "command": "sleep 1",
                "prevent_idle_sleep": bad,
            }));
            assert!(
                parsed.is_err(),
                "prevent_idle_sleep={bad} must be rejected, not coerced"
            );
        }
    }
}
