use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::fs::path_util::resolve_and_check_roots;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

pub struct EditTool {
    ctx: Arc<ToolsContext>,
}

impl EditTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self { ctx }
    }
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
}

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Edit a file by replacing a unique old_string with new_string. Fails if old_string matches 0 or 2+ times."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "old_string": { "type": "string", "description": "Unique text to find" },
                "new_string": { "type": "string", "description": "Text to replace with" }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: EditArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        if args.old_string.is_empty() {
            return ToolsError::EditFailed {
                reason: "old_string is empty".into(),
            }
            .into();
        }
        if args.old_string == args.new_string {
            return ToolsError::EditFailed {
                reason: "old_string equals new_string".into(),
            }
            .into();
        }

        let resolved = match resolve_and_check_roots(self.ctx.roots(), &args.path) {
            Ok(p) => p,
            Err(e) => return e.into(),
        };

        match edit_file(&resolved, &args.old_string, &args.new_string) {
            Ok(()) => ToolResult::text(format!("edited {}: replaced 1 occurrence", args.path)),
            Err(e) => e.into(),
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

fn edit_file(path: &std::path::Path, old_string: &str, new_string: &str) -> Result<(), ToolsError> {
    if !path.exists() {
        return Err(ToolsError::NotFound(path.to_path_buf()));
    }

    let content = std::fs::read_to_string(path)?;

    // Windows 编辑器保存的文件是 CRLF,而模型给的 old/new_string 基本是 LF。
    // 先按主导行尾把两侧都归一成 LF 再做匹配与替换,最后按原文件主导行尾还原。
    let uses_crlf = dominant_line_ending_is_crlf(&content);
    let normalized_content = if uses_crlf {
        content.replace("\r\n", "\n")
    } else {
        content.clone()
    };
    let normalized_old = normalize_newlines(old_string);
    let normalized_new = normalize_newlines(new_string);

    let count = normalized_content.matches(&normalized_old).count();
    match count {
        0 => Err(ToolsError::EditFailed {
            reason: "old_string not found".into(),
        }),
        1 => {
            let replaced = normalized_content.replacen(&normalized_old, &normalized_new, 1);
            let new_content = if uses_crlf {
                replaced.replace('\n', "\r\n")
            } else {
                replaced
            };
            crate::fs::write::write_file_atomic(path, new_content.as_bytes())?;
            Ok(())
        }
        n => Err(ToolsError::EditFailed {
            reason: format!("old_string matched {} times, must be unique", n),
        }),
    }
}

/// True when CRLF pairs outnumber bare LF newlines.
fn dominant_line_ending_is_crlf(content: &str) -> bool {
    let crlf = content.matches("\r\n").count();
    let lf_total = content.matches('\n').count();
    let lf_only = lf_total.saturating_sub(crlf);
    crlf > lf_only
}

fn normalize_newlines(text: &str) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_tool(tmp: &TempDir) -> EditTool {
        EditTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    #[tokio::test]
    async fn edit_handles_core_file_cases() {
        // edit: unique match, then no match / multiple matches / empty / same all error.
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("file.txt"), "hello world").unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "path": "file.txt",
                "old_string": "hello",
                "new_string": "goodbye"
            }))
            .await;
        assert!(!result.is_error, "unique edit must succeed: {result:?}");
        assert_eq!(
            fs::read_to_string(tmp.path().join("file.txt")).unwrap(),
            "goodbye world"
        );

        for (name, initial, old_string, new_string) in [
            ("no_match", "hello world", "missing", "x"),
            ("multiple_matches", "foo foo foo", "foo", "bar"),
            ("empty_old_string", "hi", "", "x"),
            ("same_strings", "hi", "hi", "hi"),
        ] {
            let tmp = TempDir::new().unwrap();
            fs::write(tmp.path().join("file.txt"), initial).unwrap();
            let result = make_tool(&tmp)
                .call(serde_json::json!({
                    "path": "file.txt",
                    "old_string": old_string,
                    "new_string": new_string
                }))
                .await;
            assert!(result.is_error, "edit case {name} must be an error");
        }
    }

    #[tokio::test]
    async fn edit_preserves_dominant_line_ending() {
        struct Case {
            name: &'static str,
            file: &'static str,
            initial: &'static str,
            old_string: &'static str,
            new_string: &'static str,
            expected: &'static str,
        }
        let cases = [
            // Windows 编辑器保存的 CRLF 文件:模型给的 old/new_string 是 LF。
            // 匹配前把两侧归一成 LF,写回前再还原原文件的主导行尾。
            Case {
                name: "crlf_file_with_lf_strings",
                file: "win.txt",
                initial: "alpha\r\nbeta\r\ngamma\r\n",
                old_string: "alpha\nbeta",
                new_string: "alpha\nBETA\nbeta",
                expected: "alpha\r\nBETA\r\nbeta\r\ngamma\r\n",
            },
            // 模型也会回传原文里的 CRLF:归一化后仍能唯一匹配。
            Case {
                name: "crlf_old_string_matches_crlf_file",
                file: "win.txt",
                initial: "one\r\ntwo\r\n",
                old_string: "one\r\ntwo",
                new_string: "one\r\nTWO",
                expected: "one\r\nTWO\r\n",
            },
            Case {
                name: "lf_file_keeps_lf",
                file: "unix.txt",
                initial: "a\nb\n",
                old_string: "b",
                new_string: "B",
                expected: "a\nB\n",
            },
        ];
        for case in cases {
            let tmp = TempDir::new().unwrap();
            fs::write(tmp.path().join(case.file), case.initial).unwrap();
            let tool = make_tool(&tmp);
            let result = tool
                .call(serde_json::json!({
                    "path": case.file,
                    "old_string": case.old_string,
                    "new_string": case.new_string
                }))
                .await;
            assert!(
                !result.is_error,
                "{}: edit must succeed: {result:?}",
                case.name
            );
            assert_eq!(
                fs::read_to_string(tmp.path().join(case.file)).unwrap(),
                case.expected,
                "{}: original line endings must be preserved",
                case.name
            );
            let leftovers: Vec<String> = fs::read_dir(tmp.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n != case.file)
                .collect();
            assert!(
                leftovers.is_empty(),
                "{}: atomic write must not leave temp files: {leftovers:?}",
                case.name
            );
        }
    }

    // ---- edit 严格拒绝 read_only_roots / `~/` 逃逸 ----

    fn edit_tool_with_read_only_skills(primary: &TempDir, skills: &TempDir) -> EditTool {
        EditTool::new(Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        ))
    }

    /// `read_only_roots` 绝不能进入 `edit` 的根集：原文件必须原样保留。
    #[tokio::test]
    async fn edit_rejects_path_inside_read_only_root() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let target = skills.path().join("ref.md");
        fs::write(&target, "original content").unwrap();
        let tool = edit_tool_with_read_only_skills(&primary, &skills);

        let result = tool
            .call(serde_json::json!({
                "path": target.to_string_lossy(),
                "old_string": "original",
                "new_string": "hacked"
            }))
            .await;

        assert!(result.is_error, "got: {result:?}");
        assert!(
            format!("{result:?}").contains("escapes root"),
            "got: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "original content",
            "edit must not modify a file inside a read-only root"
        );
    }

    /// `~/` 路径展开后落在根集之外必须被拒，且**不得**在工作区里建字面 `~` 目录。
    #[tokio::test]
    async fn edit_rejects_tilde_path_outside_roots_without_creating_literal_tilde_dir() {
        let Some(home) = yi_agent_paths::os_home() else {
            return; // 无 HOME 时 `~/` 不展开，这条断言不适用。
        };
        let dir_name = "yi-agent-tools-edit-tilde-nonexistent";
        assert!(
            !home.join(dir_name).exists(),
            "test home subdir must not exist: {}",
            home.join(dir_name).display()
        );

        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let tool = edit_tool_with_read_only_skills(&primary, &skills);

        let result = tool
            .call(serde_json::json!({
                "path": format!("~/{dir_name}/foo.md"),
                "old_string": "a",
                "new_string": "b"
            }))
            .await;

        assert!(result.is_error, "got: {result:?}");
        assert!(
            format!("{result:?}").contains("escapes root"),
            "got: {result:?}"
        );
        assert!(
            !primary.path().join("~").exists(),
            "edit must not create a literal `~` directory in the workspace"
        );
        assert!(
            !home.join(dir_name).exists(),
            "edit must not create directories under the real home"
        );
    }
}
