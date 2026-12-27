use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::fs::path_util::resolve_for_write_roots;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

/// Write `bytes` to `path` atomically: write a sibling temp file, copy the
/// destination's permissions when it already exists, then replace the
/// destination with `yi_agent_paths::fs_atomic::replace_file_atomic`.
///
/// 原地 `fs::write` 会截断后重写:并发读者能看到半写状态,Windows 上杀软/索引器
/// 持有句柄时还能直接失败。同目录 rename 让替换要么全成要么全败。
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let dir = parent.unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp = dir.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let existing_permissions = std::fs::metadata(path).ok().map(|m| m.permissions());

    let write_result = std::fs::write(&tmp, bytes).and_then(|()| {
        if let Some(perms) = existing_permissions {
            std::fs::set_permissions(&tmp, perms)?;
        }
        Ok(())
    });
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }

    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)
}

pub struct WriteTool {
    ctx: Arc<ToolsContext>,
}

impl WriteTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self { ctx }
    }
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Create or overwrite a file in the workspace. Parent directories are created automatically."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: WriteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        let resolved = match resolve_for_write_roots(self.ctx.roots(), &args.path) {
            Ok(p) => p,
            Err(e) => return e.into(),
        };

        // Create parent dirs if needed.
        if let Some(parent) = resolved.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return ToolsError::Io(e).into();
        }

        let bytes = args.content.as_bytes();
        if let Err(e) = write_file_atomic(&resolved, bytes) {
            return ToolsError::Io(e).into();
        }

        ToolResult::text(format!("wrote {} bytes to {}", bytes.len(), args.path))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_tool(tmp: &TempDir) -> WriteTool {
        WriteTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    #[tokio::test]
    async fn write_new_file() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "out.txt", "content": "hello"}))
            .await;
        assert!(!result.is_error);
        let written = fs::read_to_string(tmp.path().join("out.txt")).unwrap();
        assert_eq!(written, "hello");
    }

    #[tokio::test]
    async fn write_creates_parent_dirs() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "path": "sub/dir/file.txt",
                "content": "nested"
            }))
            .await;
        assert!(!result.is_error);
        let written = fs::read_to_string(tmp.path().join("sub/dir/file.txt")).unwrap();
        assert_eq!(written, "nested");
    }

    #[tokio::test]
    async fn write_overwrites_existing() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("file.txt"), "old").unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "file.txt", "content": "new"}))
            .await;
        assert!(!result.is_error);
        let written = fs::read_to_string(tmp.path().join("file.txt")).unwrap();
        assert_eq!(written, "new");
    }

    /// `write` 必须走同目录临时文件 + 原子替换(rename),不能原地截断:
    /// 原地写会让并发读者(另一轮 driver、编辑器)看到半写状态,Windows 上
    /// 还可能与杀软/索引器抢句柄失败。rename 替换会换掉 inode,据此判定。
    #[cfg(unix)]
    #[tokio::test]
    async fn write_replaces_file_atomically_without_leaving_temp_files() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file.txt");
        fs::write(&path, "old").unwrap();
        let before = fs::metadata(&path).unwrap().ino();

        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "file.txt", "content": "new"}))
            .await;
        assert!(!result.is_error);

        let after = fs::metadata(&path).unwrap().ino();
        assert_ne!(
            before, after,
            "write must replace via rename, not truncate in place"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");

        let names: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["file.txt".to_string()], "temp file leaked");
    }

    /// 原子替换不能顺手把原文件的权限位改回 0644。
    #[cfg(unix)]
    #[tokio::test]
    async fn write_preserves_existing_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("secret.sh");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "secret.sh", "content": "new"}))
            .await;
        assert!(!result.is_error);

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "existing permissions must survive the replace");
    }
}
