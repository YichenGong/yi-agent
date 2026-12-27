//! Tool trait and registry.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::message::ContentBlock;

/// Output stream type for tool streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Streaming events emitted by `Tool::call_stream`.
#[derive(Debug, Clone)]
pub enum ToolEvent {
    /// Incremental output from the tool process.
    OutputDelta { stream: OutputStream, text: String },
    /// Process exited with optional code (None = killed).
    Exit { code: Option<i32> },
    /// Watchdog killed the process (no output within expected window).
    Timeout,
    /// A stream was truncated at the output cap.
    Truncated {
        stream: OutputStream,
        skipped_bytes: usize,
    },
    /// The `sleep` tool started waiting (persistent mode only).
    SleepStarted {
        seconds: u64,
        reason: Option<String>,
    },
    /// The `sleep` tool finished waiting (timer elapsed or woken by interjection).
    SleepEnded {
        elapsed_seconds: u64,
        reason: Option<String>,
        woken_by_user: bool,
    },
}

/// Result of tool execution, fed back to the LLM.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolResult {
    pub content: Vec<ContentBlock>,
    pub is_error: bool,
}

impl ToolResult {
    /// Success: single text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text(text.into())],
            is_error: false,
        }
    }

    /// Error: text with "error: " prefix + is_error=true.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text(format!("error: {}", text.into()))],
            is_error: true,
        }
    }

    /// Multiple content blocks, not an error.
    pub fn with_content(content: Vec<ContentBlock>) -> Self {
        Self {
            content,
            is_error: false,
        }
    }
}

/// Metadata describing a tool's non-behavioral properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolMetadata {
    pub source: ToolSource,
    pub requires_confirmation: bool,
    pub read_only: bool,
    pub version: Option<String>,
}

/// Where a tool comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolSource {
    #[default]
    Builtin,
    Mcp {
        server_name: String,
    },
    Extension {
        name: String,
    },
}

/// Tool schema passed to the LLM.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// All tools (builtin, MCP, plugins) implement this.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn schema(&self) -> Value;
    fn description(&self) -> &str;
    async fn call(&self, args: Value) -> ToolResult;
    fn metadata(&self) -> ToolMetadata {
        ToolMetadata::default()
    }

    /// Automatic retries are opt-in per tool. Runtime policy never infers
    /// retryability from an error string or tool name.
    fn retryable(&self) -> bool {
        false
    }

    /// The OS sandbox mode this tool currently enforces, when it runs commands
    /// under one. `None` for tools that are not sandboxed (the default). Used
    /// by tests to observe that a live YOLO switch drives the effective mode.
    fn sandbox_mode(&self) -> Option<&'static str> {
        None
    }

    /// Streaming variant. Default implementation just calls `call` with no stream events.
    /// Tools that produce incremental output should override this.
    async fn call_stream(
        &self,
        args: Value,
        _tx: tokio::sync::mpsc::Sender<ToolEvent>,
    ) -> ToolResult {
        self.call(args).await
    }
}

/// Registry of tools keyed by name.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool. If a tool with the same name already exists, it is replaced.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Remove a tool by name, returning it if present.
    pub fn remove(&mut self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.remove(name)
    }

    /// Names of all registered tools.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .map(|t| ToolSchema {
                name: t.name().to_string(),
                description: t.description().to_string(),
                input_schema: t.schema(),
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoTool;

    #[async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn schema(&self) -> Value {
            serde_json::json!({"type": "object", "properties": {"msg": {"type": "string"}}})
        }
        fn description(&self) -> &str {
            "Echoes input"
        }
        async fn call(&self, args: Value) -> ToolResult {
            ToolResult::text(args.to_string())
        }
    }

    #[test]
    fn tool_result_text_constructor() {
        let r = ToolResult::text("hello");
        assert!(!r.is_error);
        assert_eq!(r.content.len(), 1);
    }

    #[test]
    fn tool_result_error_constructor() {
        let r = ToolResult::error("boom");
        assert!(r.is_error);
        match &r.content[0] {
            ContentBlock::Text(s) => assert!(s.starts_with("error:")),
            _ => panic!("expected Text"),
        }
    }

    #[test]
    fn tool_result_with_content() {
        let blocks = vec![
            ContentBlock::Text("a".into()),
            ContentBlock::Text("b".into()),
        ];
        let r = ToolResult::with_content(blocks);
        assert!(!r.is_error);
        assert_eq!(r.content.len(), 2);
    }

    #[test]
    fn registry_register_and_get() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(EchoTool));
        assert_eq!(reg.len(), 1);
        assert!(reg.get("echo").is_some());
        assert!(reg.get("nonexistent").is_none());
    }

    #[test]
    fn registry_schemas() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(EchoTool));
        let schemas = reg.schemas();
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0].name, "echo");
        assert_eq!(schemas[0].description, "Echoes input");
    }

    #[tokio::test]
    async fn tool_call_returns_result() {
        let tool = EchoTool;
        let result = tool.call(serde_json::json!({"msg": "hi"})).await;
        assert!(!result.is_error);
    }

    #[test]
    fn tool_metadata_default() {
        let tool = EchoTool;
        let meta = tool.metadata();
        assert_eq!(meta.source, ToolSource::Builtin);
        assert!(!meta.requires_confirmation);
        assert!(!meta.read_only);
        assert!(meta.version.is_none());
    }

    #[test]
    fn registry_replaces_same_name_tool() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(EchoTool));
        assert_eq!(reg.len(), 1);

        // Register a different tool with the same name — should replace, not add.
        reg.register(Arc::new(EchoTool));
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn registry_is_empty() {
        let reg = ToolRegistry::new();
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn registry_remove_by_name() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(EchoTool));
        assert!(reg.remove("echo").is_some());
        assert!(reg.get("echo").is_none());
        assert!(reg.remove("echo").is_none());
    }

    #[test]
    fn registry_multiple_tools_schemas() {
        struct ToolA;
        #[async_trait]
        impl Tool for ToolA {
            fn name(&self) -> &str {
                "a"
            }
            fn schema(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            fn description(&self) -> &str {
                "Tool A"
            }
            async fn call(&self, _: Value) -> ToolResult {
                ToolResult::text("a")
            }
        }
        struct ToolB;
        #[async_trait]
        impl Tool for ToolB {
            fn name(&self) -> &str {
                "b"
            }
            fn schema(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            fn description(&self) -> &str {
                "Tool B"
            }
            async fn call(&self, _: Value) -> ToolResult {
                ToolResult::text("b")
            }
        }

        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(ToolA));
        reg.register(Arc::new(ToolB));
        let schemas = reg.schemas();
        assert_eq!(schemas.len(), 2);
        // BTreeMap keeps keys sorted — "a" before "b"
        assert_eq!(schemas[0].name, "a");
        assert_eq!(schemas[1].name, "b");
    }

    #[test]
    fn tool_source_mcp_variant() {
        let source = ToolSource::Mcp {
            server_name: "fs".into(),
        };
        assert_eq!(
            source,
            ToolSource::Mcp {
                server_name: "fs".into()
            }
        );
        assert_ne!(source, ToolSource::Builtin);
    }

    #[test]
    fn tool_source_extension_variant() {
        let source = ToolSource::Extension {
            name: "my-plugin".into(),
        };
        assert_eq!(
            source,
            ToolSource::Extension {
                name: "my-plugin".into()
            }
        );
        assert_ne!(source, ToolSource::Builtin);
    }

    #[test]
    fn tool_metadata_with_custom_fields() {
        let meta = ToolMetadata {
            source: ToolSource::Mcp {
                server_name: "remote".into(),
            },
            requires_confirmation: true,
            read_only: false,
            version: Some("1.0.0".into()),
        };
        assert_eq!(
            meta.source,
            ToolSource::Mcp {
                server_name: "remote".into()
            }
        );
        assert!(meta.requires_confirmation);
        assert!(!meta.read_only);
        assert_eq!(meta.version, Some("1.0.0".into()));
    }

    #[tokio::test]
    async fn tool_result_error_content_has_error_prefix() {
        let r = ToolResult::error("disk full");
        match &r.content[0] {
            ContentBlock::Text(s) => {
                assert!(s.contains("error:"));
                assert!(s.contains("disk full"));
            }
            _ => panic!("expected Text"),
        }
    }
}
