//! `thread` 域的 fs 组：`thread/fs/{list,readText,writeText,readBinary,move,delete,importExternal}`。
//!
//! 除 `thread/fs/importExternal` 外，各方法都是**以 thread 的 cwd 为根的沙箱文件
//! 操作**：根只从 `threadId` 经 [`thread_cwd`] 解析，绝不信任客户端传入的根路径。
//! 所有相对路径先过 [`resolve_confined_path`]（拒绝 NUL、绝对路径、Windows 前缀、
//! `..`，再 canonicalize 并要求落在 canonical 根内），因此符号链接逃逸同样现形。
//! `thread/fs/importExternal`（要求 `Scope::Admin`）例外：它把**外部绝对路径**的
//! 文件/目录只读复制进根内，目标目录仍受 [`resolve_confined_path`] 约束，源符号
//! 链接解引用到真实目标，目录内的嵌套符号链接一律跳过。
//!
//! 错误走结构化 `error.data`（`file_too_large` / `binary_file` / `conflict` /
//! `unsupported_binary` / `already_exists`），桌面端据此渲染降级卡片与冲突提示。

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::protocol::{
    RequestEnvelope, RequestId, RpcError, ThreadFsDeleteResult, ThreadFsEntry,
    ThreadFsImportResult, ThreadFsListResult, ThreadFsMoveResult, ThreadFsReadBinaryResult,
    ThreadFsReadTextResult, ThreadFsStatBatchResult, ThreadFsStatEntry, ThreadFsStatKind,
    ThreadFsWriteTextResult,
};
use crate::rpc::{AppState, Flow};
use crate::server::thread_cwd;

/// `thread/fs/readText` 与 `thread/fs/writeText` 的单文件上限（2 MiB）。
pub(crate) const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// `thread/fs/readBinary` 可回传的文件总大小上限（32 MiB）。
pub(crate) const MAX_BINARY_BYTES: u64 = 32 * 1024 * 1024;
/// `thread/fs/readBinary` 单次回传的原始字节上限（256 KiB，base64 后约 342 KiB）。
pub(crate) const MAX_BINARY_CHUNK_BYTES: u64 = 256 * 1024;
/// `thread/fs/importExternal` 单批次可导入的条目数上限。
pub(crate) const MAX_IMPORT_ENTRIES: usize = 10_000;
/// `thread/fs/importExternal` 单批次可导入的总字节上限（512 MiB）。
pub(crate) const MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024;
/// `thread/fs/statBatch` 单批次可探测的路径数上限。
pub(crate) const MAX_STAT_BATCH_PATHS: usize = 64;
/// 工作树自动发现的上限（保持 stat 延迟有界）。
const MAX_DISCOVERED_WORKTREES: usize = 64;

/// 判定二进制类型所需的头部字节数。
///
/// `image::guess_format` 只对 `MAGIC_BYTES` 逐条 `starts_with`（png/jpeg/gif/webp
/// 的签名最长 12 字节，16 覆盖）；SVG 要看 `<svg`，给到 8 KiB 以容忍 XML 声明与
/// 注释。PDF 的 `%PDF-` 只有 5 字节。
const DETECT_BYTES: usize = 8 * 1024;

/// `already_exists` 的结构化载荷（单条：`targetPath` + `isDir`；批量：`conflicts`）。
///
/// 装箱存放：三个 `Option` 直接铺在 [`FsRpcError`] 里会让它超过 clippy
/// `result_large_err` 的 128 字节阈值（`thread/fs/*` 的每个函数都返回 `Result<_, FsRpcError>`）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct AlreadyExistsDetail {
    target_path: Option<String>,
    is_dir: Option<bool>,
    conflicts: Option<Vec<String>>,
}

/// 本组内部的错误类型：携带可选的**结构化错误码**与字段，由
/// [`FsRpcError::to_rpc_error`] 统一映射成带 `data` 的 JSON-RPC 错误。
///
/// 只做 `invalid_params`（-32602）一档：五种结构化错误都是「请求指向的文件状态
/// 不接受本次操作」，不是协议/服务端故障。`code_str()` 给单测断言用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FsRpcError {
    message: String,
    code: Option<&'static str>,
    size: Option<u64>,
    max_bytes: Option<u64>,
    current_modified_ms: Option<i64>,
    already_exists: Option<Box<AlreadyExistsDetail>>,
}

impl FsRpcError {
    /// 普通参数 / 路径 / 非普通文件错误（`data: null`）。
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            size: None,
            max_bytes: None,
            current_modified_ms: None,
            already_exists: None,
        }
    }

    /// 文件超过大小上限（`data: { code, size, maxBytes }`）。
    pub(crate) fn file_too_large(size: u64, max_bytes: u64) -> Self {
        Self {
            message: format!("file too large: {size} bytes exceeds limit of {max_bytes} bytes"),
            code: Some("file_too_large"),
            size: Some(size),
            max_bytes: Some(max_bytes),
            current_modified_ms: None,
            already_exists: None,
        }
    }

    /// 文本读取遇到 NUL 或非法 UTF-8（`data: { code, size }`）。
    pub(crate) fn binary_file(size: u64) -> Self {
        Self {
            message: format!("binary file is not readable as text ({size} bytes)"),
            code: Some("binary_file"),
            size: Some(size),
            max_bytes: None,
            current_modified_ms: None,
            already_exists: None,
        }
    }

    /// 乐观锁冲突（`data: { code, currentModifiedMs }`）。
    pub(crate) fn conflict(current_modified_ms: i64) -> Self {
        Self {
            message: format!(
                "file was modified externally (currentModifiedMs: {current_modified_ms})"
            ),
            code: Some("conflict"),
            size: None,
            max_bytes: None,
            current_modified_ms: Some(current_modified_ms),
            already_exists: None,
        }
    }

    /// 二进制类型不在 MIME 白名单内（`data: { code, size }`）。
    pub(crate) fn unsupported_binary(size: u64) -> Self {
        Self {
            message: format!("unsupported binary file type ({size} bytes)"),
            code: Some("unsupported_binary"),
            size: Some(size),
            max_bytes: None,
            current_modified_ms: None,
            already_exists: None,
        }
    }

    /// 目标已存在且 `overwrite: false`
    /// （`data: { code, targetPath, isDir }`，单条操作）。
    pub(crate) fn already_exists(target_path: String, is_dir: bool) -> Self {
        Self {
            message: format!("target already exists: {target_path}"),
            code: Some("already_exists"),
            size: None,
            max_bytes: None,
            current_modified_ms: None,
            already_exists: Some(Box::new(AlreadyExistsDetail {
                target_path: Some(target_path),
                is_dir: Some(is_dir),
                conflicts: None,
            })),
        }
    }

    /// 多条目标已存在且 `overwrite: false`
    /// （`data: { code, conflicts }`，批量操作）。
    pub(crate) fn already_exists_batch(conflicts: Vec<String>) -> Self {
        Self {
            message: format!("target already exists: {}", conflicts.join(", ")),
            code: Some("already_exists"),
            size: None,
            max_bytes: None,
            current_modified_ms: None,
            already_exists: Some(Box::new(AlreadyExistsDetail {
                target_path: None,
                is_dir: None,
                conflicts: Some(conflicts),
            })),
        }
    }

    /// 结构化错误码（测试断言用；线上只读 `to_rpc_error()` 的 `data`）。
    #[cfg(test)]
    pub(crate) fn code_str(&self) -> Option<&'static str> {
        self.code
    }

    /// 映射成线上 JSON-RPC 错误：`data` 键一律 camelCase（TS 侧读取
    /// `error.data.code` / `currentModifiedMs` / `size` / `maxBytes` /
    /// `targetPath` / `conflicts` / `isDir`）。
    pub(crate) fn to_rpc_error(&self) -> RpcError {
        let data = match self.code {
            Some("file_too_large") => Some(json!({
                "code": "file_too_large",
                "size": self.size.unwrap_or(0),
                "maxBytes": self.max_bytes.unwrap_or(0),
            })),
            Some("binary_file") => Some(json!({
                "code": "binary_file",
                "size": self.size.unwrap_or(0),
            })),
            Some("conflict") => Some(json!({
                "code": "conflict",
                "currentModifiedMs": self.current_modified_ms.unwrap_or(0),
            })),
            Some("unsupported_binary") => Some(json!({
                "code": "unsupported_binary",
                "size": self.size.unwrap_or(0),
            })),
            Some("already_exists") => {
                let detail = self.already_exists.as_deref();
                Some(match detail.and_then(|d| d.conflicts.clone()) {
                    Some(conflicts) => json!({
                        "code": "already_exists",
                        "conflicts": conflicts,
                    }),
                    None => json!({
                        "code": "already_exists",
                        "targetPath": detail
                            .and_then(|d| d.target_path.clone())
                            .unwrap_or_default(),
                        "isDir": detail.and_then(|d| d.is_dir).unwrap_or(false),
                    }),
                })
            }
            _ => None,
        };
        RpcError {
            code: -32602,
            message: self.message.clone(),
            data,
        }
    }
}

/// 本组认领的 method。
pub(crate) fn owns(method: &str) -> bool {
    matches!(
        method,
        "thread/fs/list"
            | "thread/fs/readText"
            | "thread/fs/writeText"
            | "thread/fs/readBinary"
            | "thread/fs/move"
            | "thread/fs/delete"
            | "thread/fs/importExternal"
            | "thread/fs/statBatch"
    )
}

/// 解析后的 `thread/fs/*` 操作（参数校验在 `spawn_blocking` 之前完成）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FsOp {
    List {
        rel: String,
        include_hidden: bool,
    },
    ReadText {
        rel: String,
    },
    WriteText {
        rel: String,
        content: String,
        expected_modified_ms: Option<i64>,
    },
    ReadBinary {
        rel: String,
        offset: u64,
        max_bytes: u64,
    },
    Move {
        source_path: String,
        target_dir: String,
        overwrite: bool,
    },
    Delete {
        rel: String,
    },
    ImportExternal {
        source_paths: Vec<String>,
        target_dir: String,
        overwrite: bool,
    },
    StatBatch {
        paths: Vec<String>,
        preferred_worktree: Option<String>,
    },
}

/// 把一条 `thread/fs/*` 请求的 `params` 解析成 [`FsOp`]。
///
/// 只校验类型与必填项；路径是否合法（越界/不存在）留给 [`resolve_confined_path`]，
/// 因为那要碰磁盘。`threadId` 不在这里读——它决定根目录，由 [`handle`] 先解析。
pub(crate) fn parse_op(method: &str, params: &Value) -> Result<FsOp, RpcError> {
    let obj = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("params must be an object"))?;
    match method {
        "thread/fs/list" => {
            let rel = match obj.get("path") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(RpcError::invalid_params("path must be a string")),
            };
            let include_hidden = match obj.get("includeHidden") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return Err(RpcError::invalid_params("includeHidden must be a boolean"));
                }
            };
            Ok(FsOp::List {
                rel,
                include_hidden,
            })
        }
        "thread/fs/readText" => {
            let rel = obj
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("path required"))?
                .to_string();
            Ok(FsOp::ReadText { rel })
        }
        "thread/fs/writeText" => {
            let rel = obj
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("path required"))?
                .to_string();
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("content required"))?
                .to_string();
            let expected_modified_ms = match obj.get("expectedModifiedMs") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_i64().ok_or_else(|| {
                    RpcError::invalid_params("expectedModifiedMs must be an integer")
                })?),
            };
            Ok(FsOp::WriteText {
                rel,
                content,
                expected_modified_ms,
            })
        }
        "thread/fs/readBinary" => {
            let rel = obj
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("path required"))?
                .to_string();
            let offset = match obj.get("offset") {
                None | Some(Value::Null) => 0,
                Some(v) => v.as_u64().ok_or_else(|| {
                    RpcError::invalid_params("offset must be a non-negative integer")
                })?,
            };
            // `0` 视为未指定：否则本页长度为 0、`offset` 不前进，客户端会死循环。
            let max_bytes = match obj.get("maxBytes") {
                None | Some(Value::Null) => MAX_BINARY_CHUNK_BYTES,
                Some(v) => {
                    let n = v.as_u64().ok_or_else(|| {
                        RpcError::invalid_params("maxBytes must be a non-negative integer")
                    })?;
                    if n == 0 { MAX_BINARY_CHUNK_BYTES } else { n }
                }
            };
            Ok(FsOp::ReadBinary {
                rel,
                offset,
                max_bytes,
            })
        }
        "thread/fs/move" => {
            let source_path = obj
                .get("sourcePath")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("sourcePath required"))?
                .to_string();
            let target_dir = match obj.get("targetDir") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(RpcError::invalid_params("targetDir must be a string")),
            };
            let overwrite = match obj.get("overwrite") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(RpcError::invalid_params("overwrite must be a boolean")),
            };
            Ok(FsOp::Move {
                source_path,
                target_dir,
                overwrite,
            })
        }
        "thread/fs/delete" => {
            let rel = obj
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("path required"))?
                .to_string();
            Ok(FsOp::Delete { rel })
        }
        "thread/fs/importExternal" => {
            let raw_paths = obj
                .get("sourcePaths")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("sourcePaths required"))?;
            let mut source_paths = Vec::with_capacity(raw_paths.len());
            for v in raw_paths {
                let s = v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("sourcePaths must be strings"))?;
                if s.is_empty() {
                    return Err(RpcError::invalid_params("sourcePaths must not be empty"));
                }
                source_paths.push(s.to_string());
            }
            if source_paths.is_empty() {
                return Err(RpcError::invalid_params(
                    "sourcePaths must be a non-empty array",
                ));
            }
            let target_dir = match obj.get("targetDir") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(RpcError::invalid_params("targetDir must be a string")),
            };
            let overwrite = match obj.get("overwrite") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(RpcError::invalid_params("overwrite must be a boolean")),
            };
            Ok(FsOp::ImportExternal {
                source_paths,
                target_dir,
                overwrite,
            })
        }
        "thread/fs/statBatch" => {
            let raw_paths = obj
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("paths required"))?;
            if raw_paths.len() > MAX_STAT_BATCH_PATHS {
                return Err(RpcError::invalid_params(format!(
                    "paths must contain at most {MAX_STAT_BATCH_PATHS} entries"
                )));
            }
            let mut paths = Vec::with_capacity(raw_paths.len());
            for v in raw_paths {
                let s = v
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("paths must be strings"))?;
                paths.push(s.to_string());
            }
            let preferred_worktree = match obj.get("preferredWorktree") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err(RpcError::invalid_params(
                        "preferredWorktree must be a string",
                    ));
                }
            };
            Ok(FsOp::StatBatch {
                paths,
                preferred_worktree,
            })
        }
        other => Err(RpcError::invalid_params(format!(
            "unsupported thread/fs method: {other}"
        ))),
    }
}

/// 不碰磁盘地把相对路径规范化成路径段：NUL 字节、前导 `/` 或 `\`、任何反斜杠
/// （跨平台拒绝 Windows 路径写法）、`X:` 盘符前缀、`..` / 根 / 前缀 Component
/// 一律拒绝。返回 `(parts, "/" 分隔的规范化相对路径)`，根为 `""`。
fn normalize_relative_path(
    rel: &str,
    allow_root: bool,
) -> Result<(Vec<String>, String), FsRpcError> {
    if rel.contains('\0') {
        return Err(FsRpcError::invalid("path contains a NUL byte"));
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(FsRpcError::invalid("absolute paths are not allowed"));
    }
    // 反斜杠在 Unix 上只是普通字符，但把它当路径传进来的客户端（Windows 习惯）
    // 一定不是想访问一个带 `\` 的文件名；统一拒绝，避免 `..\x` 这类写法在
    // 不同平台有不同含义。
    if rel.contains('\\') {
        return Err(FsRpcError::invalid("backslashes are not allowed in paths"));
    }
    // 手动挡 Windows 盘符前缀（`C:foo`）：在 Unix 上 `Path::components()` 不会
    // 把它识别成 `Prefix`，但它显然不是本工作区内的相对路径。
    let bytes = rel.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(FsRpcError::invalid("absolute paths are not allowed"));
    }

    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => match part.to_str() {
                Some(s) => parts.push(s.to_string()),
                None => return Err(FsRpcError::invalid("path is not valid UTF-8")),
            },
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(FsRpcError::invalid("path escapes the workspace"));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(FsRpcError::invalid("absolute paths are not allowed"));
            }
        }
    }
    let normalized = parts.join("/");
    if normalized.is_empty() && !allow_root {
        return Err(FsRpcError::invalid(
            "path must name a file or directory inside the workspace",
        ));
    }
    Ok((parts, normalized))
}

/// 把 `root` 经语法校验的相对路径拼成绝对路径，**不解引用最后一段**。
///
/// 用于移动的源路径：若最后一段是符号链接，调用方要移动/拒绝的是链接本身，
/// 而不是它指向的目标（`canonicalize` 会把链接解掉）。父目录若含符号链接在这里
/// 解析掉，但最后一段仍要求 `symlink_metadata` 存在（涵盖断链链接）。
fn resolve_confined_leaf(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf, String), FsRpcError> {
    let (parts, normalized) = normalize_relative_path(rel, false)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|e| FsRpcError::invalid(format!("cannot access workspace root: {e}")))?;
    let shown = if normalized.is_empty() {
        ".".to_string()
    } else {
        normalized.clone()
    };
    let Some((leaf, parents)) = parts.split_last() else {
        return Err(FsRpcError::invalid(format!("cannot access `{shown}`")));
    };
    let mut resolved = canonical_root.clone();
    for part in parents {
        resolved.push(part);
    }
    let resolved = resolved
        .canonicalize()
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{shown}`: {e}")))?;
    if !resolved.starts_with(&canonical_root) {
        return Err(FsRpcError::invalid("path escapes the workspace"));
    }
    let leaf_abs = resolved.join(leaf);
    std::fs::symlink_metadata(&leaf_abs)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{shown}`: {e}")))?;
    Ok((canonical_root, leaf_abs, normalized))
}

/// 把调用方给的**相对路径**限定到 `root` 内。
///
/// 返回 `(canonical_root, canonical_target, normalized_rel)`：
/// - `canonical_root`：`root` 的 canonical 形式（用于 `starts_with` 与响应回显）；
/// - `canonical_target`：`root.join(rel)` 的 canonical 形式——`..` 与符号链接
///   都已解掉，逃逸一定在此现形；
/// - `normalized_rel`：以 `/` 分隔、去掉 `.` 的相对路径，根为 `""`。
///
/// 先做**不碰磁盘**的语法拒绝（见 [`normalize_relative_path`]）。目标必须存在
/// （`canonicalize` 要求）；`allow_root` 控制 `""` / `"."` 是否合法（`list`
/// 允许列根，读写不允许对根操作）。
pub(crate) fn resolve_confined_path(
    root: &Path,
    rel: &str,
    allow_root: bool,
) -> Result<(PathBuf, PathBuf, String), FsRpcError> {
    let (parts, normalized) = normalize_relative_path(rel, allow_root)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|e| FsRpcError::invalid(format!("cannot access workspace root: {e}")))?;
    let mut joined = canonical_root.clone();
    for part in &parts {
        joined.push(part);
    }
    let canonical_target = joined.canonicalize().map_err(|e| {
        let shown = if normalized.is_empty() {
            ".".to_string()
        } else {
            normalized.clone()
        };
        FsRpcError::invalid(format!("cannot access `{shown}`: {e}"))
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(FsRpcError::invalid("path escapes the workspace"));
    }
    Ok((canonical_root, canonical_target, normalized))
}

/// 文件 mtime 的 epoch 毫秒（取不到时为 0）。
///
/// 与客户端 `expectedModifiedMs` 同一口径：截断到毫秒的 `SystemTime`。
fn modified_ms(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// 从 `offset` 读取至多 `want` 字节（处理短读与 `Interrupted`）。
fn read_at(file: &mut std::fs::File, offset: u64, want: usize) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; want];
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

/// 头部字节是否像 SVG（合法 UTF-8 且含 `<svg`）。
///
/// 头部缓冲可能在多字节字符中间被截断：`Utf8Error::error_len() == None` 表示
/// 「只是末尾不完整」，此时按合法前缀判断仍安全。
fn looks_like_svg(header: &[u8]) -> bool {
    match std::str::from_utf8(header) {
        Ok(s) => s.contains("<svg"),
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&header[..e.valid_up_to()]).is_ok_and(|s| s.contains("<svg"))
        }
        Err(_) => false,
    }
}

/// 按魔数 / 扩展名判定 MIME；不在白名单内返回 `None`。
///
/// 顺序：图片魔数（`image::guess_format`，只认 png/jpeg/gif/webp，与
/// `image_media_type` 的四种解码器对齐）→ PDF `%PDF-` → `.svg` + UTF-8 含
/// `<svg`。扩展名只在 SVG 上参与判定：魔数优先，改扩展名骗不过去。
fn detect_mime(path: &Path, header: &[u8]) -> Option<&'static str> {
    if let Ok(format) = image::guess_format(header) {
        let mime = crate::server::image_media_type(format);
        if mime != "application/octet-stream" {
            return Some(mime);
        }
    }
    if header.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    let is_svg_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if is_svg_ext && looks_like_svg(header) {
        return Some("image/svg+xml");
    }
    None
}

/// 列出一个目录（单层）。
///
/// 排序：目录在前、文件在后，各自按 `name.to_lowercase()` 升序。`include_hidden`
/// 为 false 时跳过 `.` 开头的条目。每个条目都 canonicalize 一次：指向根外的
/// 符号链接（或断链）直接不列出——它们要么不能读，要么在沙箱之外。非普通
/// 文件（socket/FIFO/设备）也不列出。
pub(crate) fn list_dir_inner(
    root: &Path,
    rel: &str,
    include_hidden: bool,
) -> Result<ThreadFsListResult, FsRpcError> {
    let (canonical_root, target, normalized) = resolve_confined_path(root, rel, true)?;
    let metadata = std::fs::metadata(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot access directory: {e}")))?;
    if !metadata.is_dir() {
        return Err(FsRpcError::invalid("not a directory"));
    }
    let rd = std::fs::read_dir(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot read directory: {e}")))?;

    let mut dirs: Vec<ThreadFsEntry> = Vec::new();
    let mut files: Vec<ThreadFsEntry> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        // canonicalize 同时解掉符号链接：逃逸出根（或断链）的条目在此被剔除。
        let Ok(canonical_entry) = entry.path().canonicalize() else {
            continue;
        };
        if !canonical_entry.starts_with(&canonical_root) {
            continue;
        }
        let Ok(entry_meta) = std::fs::metadata(&canonical_entry) else {
            continue;
        };
        let is_dir = entry_meta.is_dir();
        if !is_dir && !entry_meta.is_file() {
            continue;
        }
        let path = if normalized.is_empty() {
            name.clone()
        } else {
            format!("{normalized}/{name}")
        };
        let item = ThreadFsEntry {
            name,
            path,
            is_dir,
            size: if is_dir { None } else { Some(entry_meta.len()) },
            modified_ms: if is_dir {
                None
            } else {
                Some(modified_ms(&entry_meta))
            },
        };
        if is_dir {
            dirs.push(item);
        } else {
            files.push(item);
        }
    }
    dirs.sort_by_cached_key(|a| a.name.to_lowercase());
    files.sort_by_cached_key(|a| a.name.to_lowercase());
    dirs.extend(files);
    Ok(ThreadFsListResult {
        root: canonical_root.to_string_lossy().into_owned(),
        path: normalized,
        entries: dirs,
    })
}

/// 读一个文本文件（≤ 2 MiB、合法 UTF-8、无 NUL）。
pub(crate) fn read_text_inner(
    root: &Path,
    rel: &str,
) -> Result<ThreadFsReadTextResult, FsRpcError> {
    let (_canonical_root, target, normalized) = resolve_confined_path(root, rel, false)?;
    let metadata = std::fs::metadata(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{normalized}`: {e}")))?;
    // 非普通文件（FIFO/socket/设备）先拒：否则 `fs::read` 可能永久阻塞整条
    // 服务循环。
    if !metadata.is_file() {
        return Err(FsRpcError::invalid("not a regular file"));
    }
    let size = metadata.len();
    if size > MAX_TEXT_BYTES {
        return Err(FsRpcError::file_too_large(size, MAX_TEXT_BYTES));
    }
    let bytes = std::fs::read(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot read `{normalized}`: {e}")))?;
    // 元数据与读取之间文件可能被写大：按实际读到的长度再挡一次。
    let read_len = bytes.len() as u64;
    if read_len > MAX_TEXT_BYTES {
        return Err(FsRpcError::file_too_large(read_len, MAX_TEXT_BYTES));
    }
    if bytes.contains(&0) {
        return Err(FsRpcError::binary_file(read_len));
    }
    let content = String::from_utf8(bytes).map_err(|_| FsRpcError::binary_file(read_len))?;
    Ok(ThreadFsReadTextResult {
        path: normalized,
        content,
        size: read_len,
        modified_ms: modified_ms(&metadata),
    })
}

/// 目标目录内的一次性临时文件：无论成功与否都在 drop 时删掉（rename 成功后解除）。
struct TempCleanup(Option<PathBuf>);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 原子写一个已存在的文本文件（同目录临时文件 + `rename`）。
///
/// 目标必须已存在且在根内；`expectedModifiedMs` 与当前 mtime（毫秒）不等时返回
/// `conflict`，**不碰磁盘**。临时文件与目标同目录（rename 才原子），沿用目标
/// 权限位，写完 `rename` 覆盖。
pub(crate) fn write_text_inner(
    root: &Path,
    rel: &str,
    content: &str,
    expected_modified_ms: Option<i64>,
) -> Result<ThreadFsWriteTextResult, FsRpcError> {
    let content_len = content.len() as u64;
    if content_len > MAX_TEXT_BYTES {
        return Err(FsRpcError::file_too_large(content_len, MAX_TEXT_BYTES));
    }
    let (_canonical_root, target, normalized) = resolve_confined_path(root, rel, false)?;
    let metadata = std::fs::metadata(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{normalized}`: {e}")))?;
    if !metadata.is_file() {
        return Err(FsRpcError::invalid("not a regular file"));
    }
    let current_ms = modified_ms(&metadata);
    if let Some(expected) = expected_modified_ms
        && expected != current_ms
    {
        return Err(FsRpcError::conflict(current_ms));
    }
    let parent = target
        .parent()
        .ok_or_else(|| FsRpcError::invalid("target has no parent directory"))?;
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| FsRpcError::invalid("target has no file name"))?;
    // 以 `.` 开头：即便中途失败残留，也会被默认的隐藏过滤藏起来。
    let temp_path = parent.join(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    let mut cleanup = TempCleanup(Some(temp_path.clone()));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        // 保留原权限位（Unix 上 rename 会连同临时文件的默认 0644 一起接管）。
        std::fs::set_permissions(&temp_path, metadata.permissions())?;
        std::fs::rename(&temp_path, &target)
    })();
    if let Err(e) = write_result {
        return Err(FsRpcError::invalid(format!(
            "cannot write `{normalized}`: {e}"
        )));
    }
    cleanup.0 = None;

    let new_meta = std::fs::metadata(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot stat `{normalized}`: {e}")))?;
    Ok(ThreadFsWriteTextResult {
        path: normalized,
        size: new_meta.len(),
        modified_ms: modified_ms(&new_meta),
    })
}

/// 分片读一个白名单内的二进制文件。
///
/// 先按元数据挡大小（> 32 MiB）与非普通文件，再按头部判 MIME（不认即
/// `unsupported_binary`），最后 `offset` 处读至多 `max_bytes.clamp(1, 256 KiB)`
/// 字节并 base64 回传。`eof = offset + read_len >= total_bytes`；越过文件尾的
/// `offset` 返回空块且 `eof: true`。
pub(crate) fn read_binary_inner(
    root: &Path,
    rel: &str,
    offset: u64,
    max_bytes: u64,
) -> Result<ThreadFsReadBinaryResult, FsRpcError> {
    let (_canonical_root, target, normalized) = resolve_confined_path(root, rel, false)?;
    let metadata = std::fs::metadata(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{normalized}`: {e}")))?;
    if !metadata.is_file() {
        return Err(FsRpcError::invalid("not a regular file"));
    }
    let total_bytes = metadata.len();
    if total_bytes > MAX_BINARY_BYTES {
        return Err(FsRpcError::file_too_large(total_bytes, MAX_BINARY_BYTES));
    }
    let mut file = std::fs::File::open(&target)
        .map_err(|e| FsRpcError::invalid(format!("cannot open `{normalized}`: {e}")))?;
    let header_len = (total_bytes as usize).min(DETECT_BYTES);
    let header = read_at(&mut file, 0, header_len)
        .map_err(|e| FsRpcError::invalid(format!("cannot read `{normalized}`: {e}")))?;
    let mime =
        detect_mime(&target, &header).ok_or_else(|| FsRpcError::unsupported_binary(total_bytes))?;

    let chunk = max_bytes.clamp(1, MAX_BINARY_CHUNK_BYTES);
    let start = offset.min(total_bytes);
    let want = chunk.min(total_bytes - start);
    let bytes = read_at(&mut file, start, want as usize)
        .map_err(|e| FsRpcError::invalid(format!("cannot read `{normalized}`: {e}")))?;
    let eof = start + bytes.len() as u64 >= total_bytes;
    Ok(ThreadFsReadBinaryResult {
        path: normalized,
        mime: mime.to_string(),
        total_bytes,
        offset: start,
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        eof,
    })
}

/// 确认 `dest_abs` 位于 `canonical_root` 内部（且不是根本身）；否则拒绝。
///
/// `overwrite` 删除旧目标前的第一道防线，`move_inner` 与
/// [`prepare_overwrite_dest`] 共用。
fn ensure_dest_within_root(dest_abs: &Path, canonical_root: &Path) -> Result<(), FsRpcError> {
    if !dest_abs.starts_with(canonical_root) || dest_abs == canonical_root {
        return Err(FsRpcError::invalid("path escapes the workspace"));
    }
    Ok(())
}

/// 判断非符号链接、已存在的目标目录是否是源路径的祖先（含自身）。
///
/// `canonical_source` 必须是源的**真实**规范路径。比较前把 `dest_abs` 也
/// canonicalize：大小写不敏感文件系统（macOS 默认 APFS）上 `dst/inner` 可能
/// 实际就是 `dst/Inner`，只比字面路径会漏判，随后 `remove_dir_all` 会连源一起
/// 删掉。符号链接目标只删链接本身，不算祖先。
fn dest_meta_is_ancestor_of_source(
    dest_abs: &Path,
    dest_meta: &std::fs::Metadata,
    canonical_source: &Path,
) -> bool {
    if dest_meta.file_type().is_symlink() {
        return false;
    }
    let canonical_dest = match std::fs::canonicalize(dest_abs) {
        Ok(path) => path,
        Err(_) => return false,
    };
    canonical_source.starts_with(&canonical_dest)
}

/// 在沙箱内移动一个文件或目录（`rename`；目标已存在时按 `overwrite` 决定）。
///
/// `source_rel` 与 `target_dir_rel` 都限定在 `root` 内（`target_dir_rel` 允许为
/// `""` 表示根）。源路径的父目录会解析掉符号链接，但最后一段**不解引用**：
/// 源本身若是符号链接则拒绝（spec 要求符号链接逃逸拒绝，且直接 `rename`
/// 会挪走链接指向的真实目标而不是链接本身）。
/// `overwrite: false` 且目标已存在时返回 `already_exists`（`targetPath` /
/// `isDir`），**不碰磁盘**；`overwrite: true` 先删掉目标（目录递归删）再
/// `rename`。源与目标同路径时是 no-op（`moved: false`）。目录不能被移进自身或
/// 自己的子目录，覆盖时也绝不删除源的祖先目录。
pub(crate) fn move_inner(
    root: &Path,
    source_rel: &str,
    target_dir_rel: &str,
    overwrite: bool,
) -> Result<ThreadFsMoveResult, FsRpcError> {
    let (canonical_root, source_abs, from_path) = resolve_confined_leaf(root, source_rel)?;
    let source_meta = std::fs::symlink_metadata(&source_abs)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{from_path}`: {e}")))?;
    if source_meta.file_type().is_symlink() {
        return Err(FsRpcError::invalid("cannot move a symbolic link source"));
    }
    // 源已确认不是符号链接，canonicalize 只做大小写/别名归一，便于下面的
    // starts_with 比较在大小写不敏感文件系统上不漏判。
    let canonical_source = source_abs
        .canonicalize()
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{from_path}`: {e}")))?;
    let (_dir_root, canonical_target_dir, norm_target_dir) =
        resolve_confined_path(root, target_dir_rel, true)?;
    if !canonical_target_dir.is_dir() {
        return Err(FsRpcError::invalid("target is not a directory"));
    }
    let source_is_dir = source_meta.is_dir();
    let file_name = source_abs
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| FsRpcError::invalid("source has no file name"))?;
    let to_path = if norm_target_dir.is_empty() {
        file_name.to_string()
    } else {
        format!("{norm_target_dir}/{file_name}")
    };
    if from_path == to_path {
        return Ok(ThreadFsMoveResult {
            from_path,
            to_path,
            moved: false,
        });
    }
    // 目录移进自身或子目录会让源与目标互相嵌套，直接拒绝。
    if source_is_dir
        && (canonical_target_dir == canonical_source
            || canonical_target_dir.starts_with(&canonical_source))
    {
        return Err(FsRpcError::invalid(
            "cannot move a folder into itself or a subfolder",
        ));
    }
    let dest_abs = canonical_target_dir.join(file_name);
    match std::fs::symlink_metadata(&dest_abs) {
        Ok(meta) => {
            if !overwrite {
                return Err(FsRpcError::already_exists(to_path, meta.is_dir()));
            }
            ensure_dest_within_root(&dest_abs, &canonical_root)?;
            // 绝不删除源的祖先目录（否则会连源一起删掉）。
            if dest_meta_is_ancestor_of_source(&dest_abs, &meta, &canonical_source) {
                return Err(FsRpcError::invalid(
                    "cannot replace an ancestor of the source",
                ));
            }
            if !meta.file_type().is_symlink() && meta.is_dir() {
                std::fs::remove_dir_all(&dest_abs)
            } else {
                std::fs::remove_file(&dest_abs)
            }
            .map_err(|e| FsRpcError::invalid(format!("cannot replace `{to_path}`: {e}")))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(FsRpcError::invalid(format!("cannot stat `{to_path}`: {e}")));
        }
    }
    std::fs::rename(&source_abs, &dest_abs)
        .map_err(|e| FsRpcError::invalid(format!("cannot move `{from_path}`: {e}")))?;
    Ok(ThreadFsMoveResult {
        from_path,
        to_path,
        moved: true,
    })
}

/// 永久删除 `root` 内的一项（文件、符号链接或目录）。
///
/// 路径经 [`resolve_confined_leaf`] 校验（拒绝 NUL、绝对路径、Windows 前缀、
/// `..`、根目录本身以及父目录经符号链接逃逸），**不解引用末段**：末段是符号
/// 链接时只删链接本体（`remove_file`），绝不跟随链接删除外部目标；只有真实
/// 目录才 `remove_dir_all`（本身也会移除目录内的符号链接而不解引用）。
pub(crate) fn delete_entry_inner(
    root: &Path,
    rel: &str,
) -> Result<ThreadFsDeleteResult, FsRpcError> {
    let (_canonical_root, leaf_abs, normalized) = resolve_confined_leaf(root, rel)?;
    let meta = std::fs::symlink_metadata(&leaf_abs)
        .map_err(|e| FsRpcError::invalid(format!("cannot access `{normalized}`: {e}")))?;
    let is_dir = if meta.file_type().is_symlink() || !meta.is_dir() {
        std::fs::remove_file(&leaf_abs)
            .map_err(|e| FsRpcError::invalid(format!("failed to delete `{normalized}`: {e}")))?;
        false
    } else {
        std::fs::remove_dir_all(&leaf_abs)
            .map_err(|e| FsRpcError::invalid(format!("failed to delete `{normalized}`: {e}")))?;
        true
    };
    Ok(ThreadFsDeleteResult {
        deleted: true,
        path: normalized,
        is_dir,
    })
}

/// 校验并提取源路径的文件名。
///
/// 用调用方给的路径本身（而不是 canonicalize 之后的目标）：符号链接保留拖入
/// 时的名字，`/a/b/..` 这类末尾为 `..` 的路径也会被拒（`Path::file_name` 返回
/// `None`），与 spec「拒绝 `/`、`\`、`..`、空名」一致。
fn import_file_name(source: &Path) -> Result<String, FsRpcError> {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| FsRpcError::invalid("source has no valid file name"))?;
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(FsRpcError::invalid("source has an invalid file name"));
    }
    Ok(name.to_string())
}

/// 只读统计一个待导入项（自身 + 目录下的常规文件）的条目数与字节数。
///
/// 目录递归时**跳过嵌套符号链接**：既防环路，也防拖进一棵指向任意位置的树。
/// 非普通文件（socket/FIFO/设备）直接拒绝。超过上限立即失败。
///
/// 上限由调用方传入：生产传 [`MAX_IMPORT_BYTES`] / [`MAX_IMPORT_ENTRIES`]，
/// 测试传小值，免得为了触顶在磁盘上铺一万个文件。
fn count_import_tree(
    path: &Path,
    entries: &mut usize,
    bytes: &mut u64,
    max_bytes: u64,
    max_entries: usize,
) -> Result<(), FsRpcError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| FsRpcError::invalid(format!("cannot access source: {e}")))?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        // 只在顶层解引用符号链接；目录内遇到的一律跳过（与 copy 阶段同口径，
        // 也不计入待复制条目）。
        return Ok(());
    }
    *entries += 1;
    if *entries > max_entries {
        return Err(FsRpcError::invalid(format!(
            "too many entries to import (limit {max_entries})"
        )));
    }
    if meta.is_dir() {
        let rd = std::fs::read_dir(path)
            .map_err(|e| FsRpcError::invalid(format!("cannot read source directory: {e}")))?;
        for entry in rd {
            let entry = entry
                .map_err(|e| FsRpcError::invalid(format!("cannot read source directory: {e}")))?;
            count_import_tree(&entry.path(), entries, bytes, max_bytes, max_entries)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(FsRpcError::invalid(
            "source is not a regular file or directory",
        ));
    }
    *bytes = bytes.saturating_add(meta.len());
    if *bytes > max_bytes {
        return Err(FsRpcError::invalid(format!(
            "import exceeds size limit of {max_bytes} bytes"
        )));
    }
    Ok(())
}

/// 阶段二：在写入 `dest_abs` 之前处理「预检之后才出现的旧目标」。
///
/// 两阶段之间存在 TOCTOU 窗口：预检时目标可能还不存在（或不存在冲突），到
/// 写入时却已出现。这里重新检查并遵守调用方的 `overwrite` 意图：
/// - 目标不存在：无操作；
/// - 目标存在且 `overwrite == false`：返回 `already_exists`（`conflicts`），
///   **绝不删除**——否则会在调用方明确要求不覆盖时静默删掉别人的文件；
/// - 目标存在且 `overwrite == true`：先校验目标严格位于 `root` 内、且不是源的
///   祖先目录（否则会连源一起删掉），再移除旧目标（符号链接只删链接本身）。
///
/// `canonical_root` 是已 canonicalize 的工作区根；`canonical_src` 是已
/// canonicalize 的源路径。
fn prepare_overwrite_dest(
    dest_abs: &Path,
    canonical_root: &Path,
    canonical_src: &Path,
    to_path: &str,
    overwrite: bool,
) -> Result<(), FsRpcError> {
    let old_meta = match std::fs::symlink_metadata(dest_abs) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(FsRpcError::invalid(format!("cannot stat `{to_path}`: {e}")));
        }
    };
    if !overwrite {
        return Err(FsRpcError::already_exists_batch(vec![to_path.to_string()]));
    }
    // 严格位于根内才允许移除旧目标（顶层目标不可能是根本身）。
    ensure_dest_within_root(dest_abs, canonical_root)?;
    // 绝不删除源的祖先目录（符号链接目标只删链接本身，不算祖先）。
    let is_symlink = old_meta.file_type().is_symlink();
    if dest_meta_is_ancestor_of_source(dest_abs, &old_meta, canonical_src) {
        return Err(FsRpcError::invalid(
            "cannot replace an ancestor of the source",
        ));
    }
    if !is_symlink && old_meta.is_dir() {
        std::fs::remove_dir_all(dest_abs)
    } else {
        std::fs::remove_file(dest_abs)
    }
    .map_err(|e| FsRpcError::invalid(format!("cannot replace `{to_path}`: {e}")))?;
    Ok(())
}

/// 递归复制一个源项到 `dest`（文件 `fs::copy`，目录 `create_dir_all` + 递归）。
///
/// 目录内的嵌套符号链接一律跳过（与 [`count_import_tree`] 同口径）。
fn copy_import_tree(source: &Path, dest: &Path) -> Result<(), FsRpcError> {
    let meta = std::fs::symlink_metadata(source)
        .map_err(|e| FsRpcError::invalid(format!("cannot access source: {e}")))?;
    if meta.is_dir() {
        std::fs::create_dir_all(dest)
            .map_err(|e| FsRpcError::invalid(format!("cannot create directory: {e}")))?;
        let rd = std::fs::read_dir(source)
            .map_err(|e| FsRpcError::invalid(format!("cannot read source directory: {e}")))?;
        for entry in rd {
            let entry = entry
                .map_err(|e| FsRpcError::invalid(format!("cannot read source directory: {e}")))?;
            let entry_meta = std::fs::symlink_metadata(entry.path())
                .map_err(|e| FsRpcError::invalid(format!("cannot access source entry: {e}")))?;
            if entry_meta.file_type().is_symlink() {
                continue;
            }
            copy_import_tree(&entry.path(), &dest.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(FsRpcError::invalid(
            "source is not a regular file or directory",
        ));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| FsRpcError::invalid(format!("cannot create directory: {e}")))?;
    }
    std::fs::copy(source, dest)
        .map_err(|e| FsRpcError::invalid(format!("cannot copy file: {e}")))?;
    Ok(())
}

/// 把一批**外部绝对路径**复制进 `root` 内的 `target_dir_rel`。
///
/// 两阶段（spec §3.2）：
/// 1. **只读预检**：解析 `targetDir`（须为目录）；逐条校验 `sourcePaths` 为绝对
///    路径且存在（符号链接解到真实目标），仅允许常规文件/目录；拒绝目录的自身/
///    祖先；检测同批次重名；对已存在的目标：同一文件（`canonicalize` 相等）记
///    `skip`，否则记 `conflicts`；统计条目数与字节数上限。`!conflicts.is_empty()
///    && !overwrite` 时返回 `already_exists`（`data: { code, conflicts }`），
///    **不写任何磁盘**。
/// 2. **执行复制**：`overwrite` 为真时先删掉（严格位于根内、且不是源祖先的）
///    旧目标（预检后才出现的旧目标同样遵守 `overwrite`：为假时报
///    `already_exists` 而不是删），再递归复制（目录内符号链接跳过），收集
///    `importedPaths` 与 `skippedPaths`。
pub(crate) fn import_external_inner(
    root: &Path,
    source_paths: &[String],
    target_dir_rel: &str,
    overwrite: bool,
) -> Result<ThreadFsImportResult, FsRpcError> {
    import_external_inner_with_limits(
        root,
        source_paths,
        target_dir_rel,
        overwrite,
        MAX_IMPORT_BYTES,
        MAX_IMPORT_ENTRIES,
    )
}

/// [`import_external_inner`] 的限额可注入版本。
///
/// 生产上限是 [`MAX_IMPORT_BYTES`] / [`MAX_IMPORT_ENTRIES`]；测试用小上限触顶，
/// 免得为了越过条目上限在临时目录里铺一万个文件。
pub(crate) fn import_external_inner_with_limits(
    root: &Path,
    source_paths: &[String],
    target_dir_rel: &str,
    overwrite: bool,
    max_bytes: u64,
    max_entries: usize,
) -> Result<ThreadFsImportResult, FsRpcError> {
    let (canonical_root, canonical_target_dir, norm_target_dir) =
        resolve_confined_path(root, target_dir_rel, true)?;
    if !canonical_target_dir.is_dir() {
        return Err(FsRpcError::invalid("target is not a directory"));
    }

    // 阶段一：只读预检与冲突扫描。
    struct Planned {
        canonical_src: PathBuf,
        dest_abs: PathBuf,
        to_path: String,
        skip: bool,
    }
    let mut planned: Vec<Planned> = Vec::with_capacity(source_paths.len());
    let mut conflicts: Vec<String> = Vec::new();
    let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut entries: usize = 0;
    let mut bytes: u64 = 0;

    for raw in source_paths {
        let src_path = Path::new(raw);
        if !src_path.is_absolute() {
            return Err(FsRpcError::invalid(format!(
                "sourcePaths must be absolute: {raw}"
            )));
        }
        let link_meta = std::fs::symlink_metadata(src_path)
            .map_err(|e| FsRpcError::invalid(format!("cannot access source `{raw}`: {e}")))?;
        // 符号链接解到真实目标；非符号链接也 canonicalize 以便与 dest 比较。
        let canonical_src = src_path
            .canonicalize()
            .map_err(|e| FsRpcError::invalid(format!("cannot resolve source `{raw}`: {e}")))?;
        let meta = if link_meta.file_type().is_symlink() {
            std::fs::metadata(&canonical_src)
                .map_err(|e| FsRpcError::invalid(format!("cannot stat source `{raw}`: {e}")))?
        } else {
            link_meta
        };
        if !meta.is_file() && !meta.is_dir() {
            return Err(FsRpcError::invalid(
                "source is not a regular file or directory",
            ));
        }

        let file_name = import_file_name(src_path)?;
        if !seen_names.insert(file_name.clone()) {
            return Err(FsRpcError::invalid(format!(
                "duplicate file name in import batch: {file_name}"
            )));
        }
        let to_path = if norm_target_dir.is_empty() {
            file_name.clone()
        } else {
            format!("{norm_target_dir}/{file_name}")
        };
        let dest_abs = canonical_target_dir.join(&file_name);

        // 目录的自身/祖先不能被导入进目标目录（会自复制成环）。
        if canonical_target_dir == canonical_src || canonical_target_dir.starts_with(&canonical_src)
        {
            return Err(FsRpcError::invalid(
                "cannot import a folder into itself or a subfolder",
            ));
        }

        // 同一文件被拖回目标目录：记 skip，避免先删后拷自毁。
        // `dest_canon` 也用于下面的「源的祖先」判定：大小写不敏感文件系统
        // （macOS 默认 APFS）上 `dst/inner` 可能实际就是 `dst/Inner`，只比字面
        // 路径会漏判。
        let dest_canon = std::fs::canonicalize(&dest_abs).ok();
        if dest_canon.as_deref() == Some(canonical_src.as_path()) {
            planned.push(Planned {
                canonical_src,
                dest_abs,
                to_path,
                skip: true,
            });
            continue;
        }
        let dest_meta = std::fs::symlink_metadata(&dest_abs);
        // 目标已存在且是源的祖先目录：overwrite 会先删掉它，连源一起删。
        // 与 `move_inner` 的「绝不删除源的祖先」同一道防线。符号链接目标只删
        // 链接本身，因此只对非符号链接目标做 canonical 比较。
        let canonical_is_ancestor = match &dest_meta {
            Ok(meta) => dest_meta_is_ancestor_of_source(&dest_abs, meta, &canonical_src),
            Err(_) => false,
        };
        if canonical_src.starts_with(&dest_abs) || canonical_is_ancestor {
            return Err(FsRpcError::invalid(
                "cannot replace an ancestor of the source",
            ));
        }
        if dest_meta.is_ok() {
            conflicts.push(to_path.clone());
        }

        count_import_tree(
            &canonical_src,
            &mut entries,
            &mut bytes,
            max_bytes,
            max_entries,
        )?;
        planned.push(Planned {
            canonical_src,
            dest_abs,
            to_path,
            skip: false,
        });
    }

    if !conflicts.is_empty() && !overwrite {
        return Err(FsRpcError::already_exists_batch(conflicts));
    }

    // 阶段二：执行复制。
    let mut imported_paths: Vec<String> = Vec::new();
    let mut skipped_paths: Vec<String> = Vec::new();
    for item in &planned {
        if item.skip {
            skipped_paths.push(item.to_path.clone());
            continue;
        }
        prepare_overwrite_dest(
            &item.dest_abs,
            &canonical_root,
            &item.canonical_src,
            &item.to_path,
            overwrite,
        )?;
        copy_import_tree(&item.canonical_src, &item.dest_abs)?;
        imported_paths.push(item.to_path.clone());
    }

    Ok(ThreadFsImportResult {
        imported_paths,
        skipped_paths,
    })
}

/// 自动发现 `<root>/.worktrees/` 下 1 层与 2 层的工作树根（含 `.git` 文件）。
///
/// 1 层常规用户工作树（`.worktrees/<name>`）命中后不再向下探索 2 层；2 层用于
/// 驱动器工作树（`.worktrees/kanban/<slug>` / `.worktrees/kanban-merge/<slug>`）。
/// 不调用 `git` 子进程；结果按字典序稳定排列，并截断到
/// [`MAX_DISCOVERED_WORKTREES`] 以保持 stat 延迟有界。
fn discover_worktree_roots(root: &Path) -> Vec<String> {
    let worktrees = root.join(".worktrees");
    if !worktrees.is_dir() {
        return Vec::new();
    }
    let mut roots = Vec::new();
    let mut depth1: Vec<_> = match std::fs::read_dir(&worktrees) {
        Ok(entries) => entries.filter_map(Result::ok).collect(),
        Err(_) => return roots,
    };
    depth1.sort_by_key(|e| e.file_name());
    for entry in depth1 {
        if roots.len() >= MAX_DISCOVERED_WORKTREES {
            break;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if path.join(".git").is_file() {
            roots.push(format!(".worktrees/{name}"));
            continue;
        }
        let mut depth2: Vec<_> = match std::fs::read_dir(&path) {
            Ok(entries) => entries.filter_map(Result::ok).collect(),
            Err(_) => continue,
        };
        depth2.sort_by_key(|e| e.file_name());
        for child in depth2 {
            if roots.len() >= MAX_DISCOVERED_WORKTREES {
                break;
            }
            let child_path = child.path();
            if !child_path.is_dir() || !child_path.join(".git").is_file() {
                continue;
            }
            let Some(child_name) = child.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            roots.push(format!(".worktrees/{name}/{child_name}"));
        }
    }
    roots
}

/// 在当前线程根内探测一条相对路径，命中返回 `(文件/目录, 规范化相对路径)`。
///
/// 所有候选都走 [`resolve_confined_path`]，因此 `..`、绝对路径、NUL、反斜杠与
/// 符号链接逃逸一律失败（返回 `None`）。
fn probe_confined(root: &Path, rel: &str) -> Option<(ThreadFsStatKind, String)> {
    let (_canonical_root, target, normalized) = resolve_confined_path(root, rel, false).ok()?;
    let metadata = std::fs::metadata(&target).ok()?;
    if metadata.is_file() {
        Some((ThreadFsStatKind::File, normalized))
    } else if metadata.is_dir() {
        Some((ThreadFsStatKind::Dir, normalized))
    } else {
        None
    }
}

/// 执行 `thread/fs/statBatch` 的核心逻辑（同步，可在阻塞线程里运行）。
///
/// 按 Spec §3.1 的 5 步顺序解析每条请求路径：
/// 1. 有 `preferred_worktree` 且路径不以 `.worktrees/` 开头时先探
///    `<preferred_worktree>/<path>`；
/// 2. 直接探 `<cwd>/<path>`；
/// 3. 仓库相对路径在主树缺失时，回退到 `.worktrees/` 下发现的工作树，取 `mtime`
///    最新者（并列时取工作树路径字典序较小者）；
/// 4. `.worktrees/...` 路径在对应工作树删除后，按 1 层 / 2 层前缀剥离后回探主树；
/// 5. 其余为 `Missing`。
///
/// 单条路径非法或未命中只影响该条（返回 `Missing`），不会让整批失败。
pub(crate) fn stat_batch_inner(
    root: &Path,
    paths: &[String],
    preferred_worktree: Option<&str>,
) -> ThreadFsStatBatchResult {
    let worktree_roots = discover_worktree_roots(root);
    // 仅接受落在 `.worktrees/` 下、语法合法的 preferredWorktree；否则静默忽略。
    let preferred = preferred_worktree
        .and_then(|pw| normalize_relative_path(pw, false).ok())
        .map(|(_, normalized)| normalized)
        .filter(|pw| pw.starts_with(".worktrees/"));

    let entries = paths
        .iter()
        .map(|raw| {
            let entry = |kind: ThreadFsStatKind, resolved_path: Option<String>| ThreadFsStatEntry {
                path: raw.clone(),
                kind,
                resolved_path,
            };
            // 语法层先拒绝绝对路径、`..`、反斜杠、NUL 等；它们一律 Missing。
            let Ok((_, normalized)) = normalize_relative_path(raw, false) else {
                return entry(ThreadFsStatKind::Missing, None);
            };
            let is_worktree_path = normalized.starts_with(".worktrees/");

            // 1. preferredWorktree 优先（仅对非 `.worktrees/` 路径）。
            if !is_worktree_path
                && let Some(pw) = preferred.as_deref()
                && let Some((ThreadFsStatKind::File, resolved)) =
                    probe_confined(root, &format!("{pw}/{normalized}"))
            {
                return entry(ThreadFsStatKind::File, Some(resolved));
            }

            // 2. 直接在主树探测。
            if let Some((kind, _)) = probe_confined(root, &normalized) {
                return entry(kind, None);
            }

            // 3. 仓库相对路径缺失 → 在所有发现的工作树里找最新修改的命中。
            if !is_worktree_path {
                let mut best: Option<(std::time::SystemTime, String, String)> = None;
                for wt in &worktree_roots {
                    let candidate = format!("{wt}/{normalized}");
                    let Ok((_, target, resolved)) = resolve_confined_path(root, &candidate, false)
                    else {
                        continue;
                    };
                    let Ok(metadata) = std::fs::metadata(&target) else {
                        continue;
                    };
                    if !metadata.is_file() {
                        continue;
                    }
                    let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
                    let replace = match &best {
                        None => true,
                        Some((best_modified, best_wt, _)) => match modified.cmp(best_modified) {
                            std::cmp::Ordering::Greater => true,
                            std::cmp::Ordering::Equal => wt < best_wt,
                            std::cmp::Ordering::Less => false,
                        },
                    };
                    if replace {
                        best = Some((modified, wt.clone(), resolved));
                    }
                }
                if let Some((_, _, resolved)) = best {
                    return entry(ThreadFsStatKind::File, Some(resolved));
                }
            }

            // 4. `.worktrees/...` 路径在工作树消失后，剥离 1/2 层前缀回探主树。
            if is_worktree_path {
                let parts: Vec<&str> = normalized.split('/').collect();
                let mut stripped_candidates = Vec::new();
                if parts.len() > 2 {
                    stripped_candidates.push(parts[2..].join("/"));
                }
                if parts.len() > 3 {
                    stripped_candidates.push(parts[3..].join("/"));
                }
                for stripped in stripped_candidates {
                    if stripped.is_empty() {
                        continue;
                    }
                    if let Some((ThreadFsStatKind::File, resolved)) =
                        probe_confined(root, &stripped)
                    {
                        return entry(ThreadFsStatKind::File, Some(resolved));
                    }
                }
            }

            // 5. 未命中。
            entry(ThreadFsStatKind::Missing, None)
        })
        .collect();
    ThreadFsStatBatchResult { entries }
}

/// 在阻塞线程里执行一个已解析的操作，产出 JSON 响应体。
fn run_op(root: &Path, op: &FsOp) -> Result<Value, FsRpcError> {
    let value = match op {
        FsOp::List {
            rel,
            include_hidden,
        } => serde_json::to_value(list_dir_inner(root, rel, *include_hidden)?),
        FsOp::ReadText { rel } => serde_json::to_value(read_text_inner(root, rel)?),
        FsOp::WriteText {
            rel,
            content,
            expected_modified_ms,
        } => serde_json::to_value(write_text_inner(root, rel, content, *expected_modified_ms)?),
        FsOp::ReadBinary {
            rel,
            offset,
            max_bytes,
        } => serde_json::to_value(read_binary_inner(root, rel, *offset, *max_bytes)?),
        FsOp::Move {
            source_path,
            target_dir,
            overwrite,
        } => serde_json::to_value(move_inner(root, source_path, target_dir, *overwrite)?),
        FsOp::Delete { rel } => serde_json::to_value(delete_entry_inner(root, rel)?),
        FsOp::ImportExternal {
            source_paths,
            target_dir,
            overwrite,
        } => serde_json::to_value(import_external_inner(
            root,
            source_paths,
            target_dir,
            *overwrite,
        )?),
        FsOp::StatBatch {
            paths,
            preferred_worktree,
        } => serde_json::to_value(stat_batch_inner(root, paths, preferred_worktree.as_deref())),
    }
    .map_err(|e| FsRpcError::invalid(format!("cannot encode response: {e}")))?;
    Ok(value)
}

/// 处理本组的一个 RPC 请求。
///
/// 根目录先经 [`thread_cwd`] 从 `threadId` 解析（失败即 `invalid_params`），参数
/// 在进入 `spawn_blocking` 前校验完，磁盘 I/O 全部在阻塞线程池里做。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    // `thread/fs/importExternal` 把任意外部路径复制进工作区，暴露面与 `fs/listDir`
    // 同类：只有 `Admin`（stdio 桌面）可以调用；配对设备（默认 `Control`）被挡。
    // 门禁放在参数解析之前（与 `fs/listDir` 同口径）：被拒的调用连 `threadId`
    // 是否存在都不该问出来。
    if req.method == "thread/fs/importExternal"
        && !state
            .require_scope(&id, crate::protocol::Scope::Admin)
            .await?
    {
        return Ok(Flow::Continue);
    }
    let Some(thread_id) = req.params.get("threadId").and_then(Value::as_str) else {
        state
            .err(id, RpcError::invalid_params("threadId required"))
            .await?;
        return Ok(Flow::Continue);
    };
    let Some(root) = thread_cwd(state.threads, state.workspaces, state.cfg, thread_id) else {
        state
            .err(id, RpcError::invalid_params("unknown thread"))
            .await?;
        return Ok(Flow::Continue);
    };
    let op = match parse_op(req.method.as_str(), &req.params) {
        Ok(op) => op,
        Err(error) => {
            state.err(id, error).await?;
            return Ok(Flow::Continue);
        }
    };
    let outcome = tokio::task::spawn_blocking(move || run_op(&root, &op)).await;
    let result = match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(e.to_rpc_error()),
        Err(join_error) => Err(RpcError::internal(format!(
            "thread/fs task failed: {join_error}"
        ))),
    };
    state.respond(id, result).await?;
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir;

    fn decoded(chunk: &ThreadFsReadBinaryResult) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(&chunk.data_base64)
            .unwrap()
    }

    #[test]
    fn list_dir_sorts_dirs_first_and_filters_hidden_and_escaping_symlinks() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("zeta")).unwrap();
        fs::create_dir(dir.path().join("Alpha")).unwrap();
        fs::create_dir(dir.path().join(".hidden_dir")).unwrap();
        fs::write(dir.path().join("b.txt"), "hello").unwrap();
        fs::write(dir.path().join("A.md"), "# hi").unwrap();
        fs::write(dir.path().join(".env"), "SECRET=1").unwrap();

        let res = list_dir_inner(dir.path(), "", false).unwrap();
        let names: Vec<&str> = res.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "zeta", "A.md", "b.txt"]);
        assert_eq!(res.path, "");
        assert_eq!(
            res.root,
            fs::canonicalize(dir.path()).unwrap().to_string_lossy()
        );

        // 目录没有 size；文件有 size 与 modifiedMs。
        let alpha = res.entries.iter().find(|e| e.name == "Alpha").unwrap();
        assert!(alpha.is_dir);
        assert_eq!(alpha.size, None);
        assert_eq!(alpha.path, "Alpha");
        let a_md = res.entries.iter().find(|e| e.name == "A.md").unwrap();
        assert!(!a_md.is_dir);
        assert_eq!(a_md.size, Some(4));
        assert!(a_md.modified_ms.is_some_and(|ms| ms > 0));

        let with_hidden = list_dir_inner(dir.path(), "", true).unwrap();
        let names: Vec<&str> = with_hidden
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![".hidden_dir", "Alpha", "zeta", ".env", "A.md", "b.txt"]
        );

        // `.` 与 `""` 都表示根。
        let dot = list_dir_inner(dir.path(), ".", false).unwrap();
        assert_eq!(dot.path, "");
        assert_eq!(dot.entries.len(), 4);

        // 嵌套目录：条目 path 是相对根、以 `/` 分隔的路径。
        fs::create_dir_all(dir.path().join("nested").join("deep")).unwrap();
        fs::write(dir.path().join("nested").join("x.txt"), "x").unwrap();
        let nested = list_dir_inner(dir.path(), "nested", false).unwrap();
        assert_eq!(nested.path, "nested");
        let names: Vec<&str> = nested.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["deep", "x.txt"]);
        let paths: Vec<&str> = nested.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["nested/deep", "nested/x.txt"]);

        // 目标不是目录 / 越界路径一律拒绝。
        assert!(list_dir_inner(dir.path(), "A.md", false).is_err());
        assert!(list_dir_inner(dir.path(), "../", false).is_err());
        assert!(list_dir_inner(dir.path(), "/", false).is_err());

        #[cfg(unix)]
        {
            let outside = TempDir::new().unwrap();
            fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
            std::os::unix::fs::symlink(outside.path(), dir.path().join("escape_dir")).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                dir.path().join("escape.txt"),
            )
            .unwrap();
            std::os::unix::fs::symlink(dir.path().join("A.md"), dir.path().join("inside.md"))
                .unwrap();
            std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("broken"))
                .unwrap();

            let res = list_dir_inner(dir.path(), "", false).unwrap();
            let names: Vec<&str> = res.entries.iter().map(|e| e.name.as_str()).collect();
            assert!(
                !names.contains(&"escape_dir"),
                "escaping symlink dir: {names:?}"
            );
            assert!(
                !names.contains(&"escape.txt"),
                "escaping symlink file: {names:?}"
            );
            assert!(!names.contains(&"broken"), "broken symlink: {names:?}");
            let inside = res
                .entries
                .iter()
                .find(|e| e.name == "inside.md")
                .expect("in-root symlink must stay visible");
            assert!(!inside.is_dir);
            assert_eq!(inside.size, Some(4));
        }
    }

    #[test]
    fn read_text_reads_utf8_and_rejects_binary_and_oversized_and_traversal() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("ok.md"), "hello 世界").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub").join("n.txt"), "nested").unwrap();
        fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02\x03").unwrap();
        fs::write(dir.path().join("bad_utf8.bin"), b"\xff\xfe\xfd").unwrap();
        fs::write(
            dir.path().join("big.txt"),
            vec![b'a'; (MAX_TEXT_BYTES + 1) as usize],
        )
        .unwrap();
        fs::write(
            dir.path().join("exact.txt"),
            vec![b'a'; MAX_TEXT_BYTES as usize],
        )
        .unwrap();

        let ok = read_text_inner(dir.path(), "ok.md").unwrap();
        assert_eq!(ok.content, "hello 世界");
        assert_eq!(ok.path, "ok.md");
        assert_eq!(ok.size, "hello 世界".len() as u64);
        assert!(ok.modified_ms > 0);

        let nested = read_text_inner(dir.path(), "sub/n.txt").unwrap();
        assert_eq!(nested.path, "sub/n.txt");
        assert_eq!(nested.content, "nested");

        // 恰好 2 MiB 允许；超过 1 字节拒绝，并带上结构化大小信息。
        let exact = read_text_inner(dir.path(), "exact.txt").unwrap();
        assert_eq!(exact.size, MAX_TEXT_BYTES);

        let big_err = read_text_inner(dir.path(), "big.txt").unwrap_err();
        assert_eq!(big_err.code_str(), Some("file_too_large"));
        assert_eq!(big_err.size, Some(MAX_TEXT_BYTES + 1));
        assert_eq!(big_err.max_bytes, Some(MAX_TEXT_BYTES));

        let nul_err = read_text_inner(dir.path(), "bin.dat").unwrap_err();
        assert_eq!(nul_err.code_str(), Some("binary_file"));
        assert_eq!(nul_err.size, Some(4));

        let utf8_err = read_text_inner(dir.path(), "bad_utf8.bin").unwrap_err();
        assert_eq!(utf8_err.code_str(), Some("binary_file"));

        assert!(read_text_inner(dir.path(), "../etc/passwd").is_err());
        assert!(read_text_inner(dir.path(), "sub/../../etc/passwd").is_err());
        assert!(read_text_inner(dir.path(), "/etc/passwd").is_err());
        assert!(read_text_inner(dir.path(), "..\\etc\\passwd").is_err());
        assert!(read_text_inner(dir.path(), "sub\0/x").is_err());
        assert!(read_text_inner(dir.path(), "").is_err());
        assert!(read_text_inner(dir.path(), "missing.txt").is_err());
        assert!(read_text_inner(dir.path(), "sub").is_err());

        #[cfg(unix)]
        {
            let outside = TempDir::new().unwrap();
            fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                dir.path().join("escape.txt"),
            )
            .unwrap();
            let err = read_text_inner(dir.path(), "escape.txt").unwrap_err();
            assert_eq!(err.code_str(), None);

            // 根内符号链接指向根内文件：允许读。
            std::os::unix::fs::symlink(dir.path().join("ok.md"), dir.path().join("alias.md"))
                .unwrap();
            assert_eq!(
                read_text_inner(dir.path(), "alias.md").unwrap().content,
                "hello 世界"
            );

            // 非普通文件（socket）必须拒绝，不能阻塞在 open 上。
            let socket_path = dir.path().join("sock");
            let _listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
            let err = read_text_inner(dir.path(), "sock").unwrap_err();
            assert_eq!(err.code_str(), None);
            assert!(
                err.message.contains("regular file"),
                "message: {}",
                err.message
            );
        }
    }

    #[test]
    fn write_text_atomic_and_detects_expected_modified_ms_conflict() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("note.md"), "v1").unwrap();
        let initial = read_text_inner(dir.path(), "note.md").unwrap();

        let updated =
            write_text_inner(dir.path(), "note.md", "v2", Some(initial.modified_ms)).unwrap();
        assert_eq!(updated.path, "note.md");
        assert_eq!(updated.size, 2);
        assert!(updated.modified_ms > 0);
        assert_eq!(
            fs::read_to_string(dir.path().join("note.md")).unwrap(),
            "v2"
        );
        // 原子写用同目录临时文件 + rename，成功后不得留下临时文件。
        let after_write = list_dir_inner(dir.path(), "", true).unwrap();
        let names: Vec<&str> = after_write
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, vec!["note.md"]);

        // 过期的 expectedModifiedMs 必须 conflict，且磁盘内容不变。
        let current_ms = read_text_inner(dir.path(), "note.md").unwrap().modified_ms;
        let stale = initial.modified_ms - 1000;
        assert_ne!(stale, current_ms);
        let conflict = write_text_inner(dir.path(), "note.md", "v3", Some(stale)).unwrap_err();
        assert_eq!(conflict.code_str(), Some("conflict"));
        assert_eq!(conflict.current_modified_ms, Some(current_ms));
        assert_eq!(
            fs::read_to_string(dir.path().join("note.md")).unwrap(),
            "v2"
        );

        // 不带 expectedModifiedMs 时无条件写（Overwrite anyway 路径）。
        let forced = write_text_inner(dir.path(), "note.md", "v4", None).unwrap();
        assert_eq!(forced.size, 2);
        assert_eq!(
            fs::read_to_string(dir.path().join("note.md")).unwrap(),
            "v4"
        );

        // 目标必须已存在且是普通文件。
        let missing = write_text_inner(dir.path(), "new.md", "x", None).unwrap_err();
        assert_eq!(missing.code_str(), None);
        assert!(!dir.path().join("new.md").exists());

        fs::create_dir(dir.path().join("sub")).unwrap();
        assert!(write_text_inner(dir.path(), "sub", "x", None).is_err());
        assert!(write_text_inner(dir.path(), "../escape.md", "x", None).is_err());
        assert!(write_text_inner(dir.path(), "/tmp/escape.md", "x", None).is_err());

        // 超过 2 MiB 的正文拒绝，目标不变。
        let oversize = "a".repeat((MAX_TEXT_BYTES + 1) as usize);
        let err = write_text_inner(dir.path(), "note.md", &oversize, None).unwrap_err();
        assert_eq!(err.code_str(), Some("file_too_large"));
        assert_eq!(err.size, Some(MAX_TEXT_BYTES + 1));
        assert_eq!(err.max_bytes, Some(MAX_TEXT_BYTES));
        assert_eq!(
            fs::read_to_string(dir.path().join("note.md")).unwrap(),
            "v4"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                dir.path().join("note.md"),
                fs::Permissions::from_mode(0o640),
            )
            .unwrap();
            write_text_inner(dir.path(), "note.md", "v5", None).unwrap();
            let mode = fs::metadata(dir.path().join("note.md"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o640, "atomic write must preserve permissions");

            let outside = TempDir::new().unwrap();
            let outside_file = outside.path().join("secret.md");
            fs::write(&outside_file, "keep").unwrap();
            std::os::unix::fs::symlink(&outside_file, dir.path().join("escape.md")).unwrap();
            assert!(write_text_inner(dir.path(), "escape.md", "pwned", None).is_err());
            assert_eq!(fs::read_to_string(&outside_file).unwrap(), "keep");
        }
    }

    #[test]
    fn read_binary_supports_png_pdf_svg_and_chunks() {
        let dir = TempDir::new().unwrap();
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        let mut pdf = b"%PDF-1.7\n".to_vec();
        pdf.extend(vec![b'x'; 512]);
        let svg_src = "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        fs::write(dir.path().join("img.png"), &png).unwrap();
        fs::write(dir.path().join("doc.pdf"), &pdf).unwrap();
        fs::write(dir.path().join("icon.svg"), svg_src).unwrap();
        fs::write(dir.path().join("not_svg.svg"), "plain text").unwrap();
        fs::write(dir.path().join("raw.bin"), b"\xde\xad\xbe\xef\x00\x01").unwrap();
        // 扩展名不是图片，但魔数是 PNG：按魔数判定。
        fs::write(dir.path().join("png.dat"), &png).unwrap();

        let png_res = read_binary_inner(dir.path(), "img.png", 0, 1024).unwrap();
        assert_eq!(png_res.mime, "image/png");
        assert_eq!(png_res.path, "img.png");
        assert_eq!(png_res.total_bytes, png.len() as u64);
        assert_eq!(png_res.offset, 0);
        assert!(png_res.eof);
        assert_eq!(decoded(&png_res), png);

        let masked = read_binary_inner(dir.path(), "png.dat", 0, 1024).unwrap();
        assert_eq!(masked.mime, "image/png");

        let chunk1 = read_binary_inner(dir.path(), "doc.pdf", 0, 200).unwrap();
        assert_eq!(chunk1.mime, "application/pdf");
        assert_eq!(chunk1.total_bytes, pdf.len() as u64);
        assert_eq!(chunk1.offset, 0);
        assert!(!chunk1.eof);
        let chunk2 = read_binary_inner(dir.path(), "doc.pdf", 200, 1024).unwrap();
        assert_eq!(chunk2.offset, 200);
        assert!(chunk2.eof);

        let mut reassembled = decoded(&chunk1);
        reassembled.extend(decoded(&chunk2));
        assert_eq!(reassembled, pdf);

        let svg = read_binary_inner(dir.path(), "icon.svg", 0, 1024).unwrap();
        assert_eq!(svg.mime, "image/svg+xml");
        assert!(svg.eof);
        assert_eq!(decoded(&svg), svg_src.as_bytes());

        let not_svg = read_binary_inner(dir.path(), "not_svg.svg", 0, 1024).unwrap_err();
        assert_eq!(not_svg.code_str(), Some("unsupported_binary"));

        let raw_err = read_binary_inner(dir.path(), "raw.bin", 0, 1024).unwrap_err();
        assert_eq!(raw_err.code_str(), Some("unsupported_binary"));
        assert_eq!(raw_err.size, Some(6));

        // 超过 32 MiB 拒绝（稀疏文件，避免真写 32 MiB）。
        let huge = fs::File::create(dir.path().join("huge.pdf")).unwrap();
        huge.set_len(MAX_BINARY_BYTES + 1).unwrap();
        let huge_err = read_binary_inner(dir.path(), "huge.pdf", 0, 1024).unwrap_err();
        assert_eq!(huge_err.code_str(), Some("file_too_large"));
        assert_eq!(huge_err.size, Some(MAX_BINARY_BYTES + 1));
        assert_eq!(huge_err.max_bytes, Some(MAX_BINARY_BYTES));

        // 单块上限 256 KiB：请求越界也只回 MAX_BINARY_CHUNK_BYTES 字节。
        let mut big_pdf = b"%PDF-1.7\n".to_vec();
        big_pdf.extend(vec![b'x'; (MAX_BINARY_CHUNK_BYTES as usize) + 4096]);
        fs::write(dir.path().join("big.pdf"), &big_pdf).unwrap();
        let first = read_binary_inner(dir.path(), "big.pdf", 0, u64::MAX).unwrap();
        assert_eq!(decoded(&first).len() as u64, MAX_BINARY_CHUNK_BYTES);
        assert!(!first.eof);
        let second =
            read_binary_inner(dir.path(), "big.pdf", MAX_BINARY_CHUNK_BYTES, u64::MAX).unwrap();
        assert!(second.eof);
        let mut reassembled = decoded(&first);
        reassembled.extend(decoded(&second));
        assert_eq!(reassembled, big_pdf);

        // maxBytes 为 0 时至少前进 1 字节（避免客户端死循环）。
        let tiny = read_binary_inner(dir.path(), "big.pdf", 0, 0).unwrap();
        assert_eq!(decoded(&tiny).len(), 1);
        assert!(!tiny.eof);

        // 越过 EOF 的 offset：空块 + eof。
        let tail = read_binary_inner(dir.path(), "doc.pdf", 10_000, 1024).unwrap();
        assert!(decoded(&tail).is_empty());
        assert!(tail.eof);

        assert!(read_binary_inner(dir.path(), "missing.bin", 0, 1024).is_err());
        assert!(read_binary_inner(dir.path(), "../doc.pdf", 0, 1024).is_err());
        assert!(read_binary_inner(dir.path(), "", 0, 1024).is_err());

        #[cfg(unix)]
        {
            let outside = TempDir::new().unwrap();
            fs::write(outside.path().join("secret.png"), &png).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret.png"),
                dir.path().join("escape.png"),
            )
            .unwrap();
            assert!(read_binary_inner(dir.path(), "escape.png", 0, 1024).is_err());
        }
    }

    #[test]
    fn resolve_confined_path_rejects_escapes_and_normalizes() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("a")).unwrap();
        fs::write(dir.path().join("a").join("b.txt"), "x").unwrap();

        let (root, target, rel) = resolve_confined_path(dir.path(), "./a/./b.txt", false).unwrap();
        assert_eq!(rel, "a/b.txt");
        assert_eq!(root, fs::canonicalize(dir.path()).unwrap());
        assert_eq!(
            target,
            fs::canonicalize(dir.path().join("a/b.txt")).unwrap()
        );

        let (_, root_target, rel) = resolve_confined_path(dir.path(), "", true).unwrap();
        assert_eq!(rel, "");
        assert_eq!(root_target, fs::canonicalize(dir.path()).unwrap());

        let (_, _, rel) = resolve_confined_path(dir.path(), ".", true).unwrap();
        assert_eq!(rel, "");

        assert!(resolve_confined_path(dir.path(), "", false).is_err());
        assert!(resolve_confined_path(dir.path(), "../x", true).is_err());
        assert!(resolve_confined_path(dir.path(), "a/../../x", true).is_err());
        assert!(resolve_confined_path(dir.path(), "a/..", true).is_err());
        assert!(resolve_confined_path(dir.path(), "/etc/passwd", false).is_err());
        assert!(resolve_confined_path(dir.path(), "\\etc\\passwd", false).is_err());
        assert!(resolve_confined_path(dir.path(), "a\0b", false).is_err());
        assert!(resolve_confined_path(dir.path(), "C:\\Windows\\win.ini", true).is_err());
        assert!(resolve_confined_path(dir.path(), "\\\\server\\share", true).is_err());
        // 绝对路径即便指向根内文件也要拒绝。
        let abs_inside = dir.path().join("a").join("b.txt");
        assert!(resolve_confined_path(dir.path(), abs_inside.to_str().unwrap(), false).is_err());

        #[cfg(unix)]
        {
            let outside = TempDir::new().unwrap();
            fs::write(outside.path().join("secret.txt"), "s").unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                dir.path().join("escape.txt"),
            )
            .unwrap();
            assert!(resolve_confined_path(dir.path(), "escape.txt", false).is_err());
        }
    }

    #[test]
    fn structured_error_data_shapes() {
        let too_large = FsRpcError::file_too_large(3_000_000, MAX_TEXT_BYTES).to_rpc_error();
        assert_eq!(too_large.code, -32602);
        assert_eq!(
            too_large.data,
            Some(json!({
                "code": "file_too_large",
                "size": 3_000_000u64,
                "maxBytes": MAX_TEXT_BYTES,
            }))
        );

        let binary = FsRpcError::binary_file(5).to_rpc_error();
        assert_eq!(binary.code, -32602);
        assert_eq!(
            binary.data,
            Some(json!({"code": "binary_file", "size": 5u64}))
        );

        let conflict = FsRpcError::conflict(1_234_567).to_rpc_error();
        assert_eq!(conflict.code, -32602);
        assert_eq!(
            conflict.data,
            Some(json!({"code": "conflict", "currentModifiedMs": 1_234_567i64}))
        );

        let unsupported = FsRpcError::unsupported_binary(9).to_rpc_error();
        assert_eq!(unsupported.code, -32602);
        assert_eq!(
            unsupported.data,
            Some(json!({"code": "unsupported_binary", "size": 9u64}))
        );

        let plain = FsRpcError::invalid("path escapes the workspace").to_rpc_error();
        assert_eq!(plain.code, -32602);
        assert_eq!(plain.message, "path escapes the workspace");
        assert_eq!(plain.data, None);

        let single_exists = FsRpcError::already_exists("dst/a.txt".into(), false).to_rpc_error();
        assert_eq!(single_exists.code, -32602);
        assert_eq!(
            single_exists.data,
            Some(json!({
                "code": "already_exists",
                "targetPath": "dst/a.txt",
                "isDir": false,
            }))
        );

        let batch_exists =
            FsRpcError::already_exists_batch(vec!["a.txt".into(), "b/c.txt".into()]).to_rpc_error();
        assert_eq!(batch_exists.code, -32602);
        assert_eq!(
            batch_exists.data,
            Some(json!({
                "code": "already_exists",
                "conflicts": ["a.txt", "b/c.txt"],
            }))
        );
    }

    #[test]
    fn parse_op_validates_params_and_applies_defaults() {
        assert_eq!(
            parse_op("thread/fs/list", &json!({})).unwrap(),
            FsOp::List {
                rel: String::new(),
                include_hidden: false,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/list",
                &json!({"path": "sub", "includeHidden": true})
            )
            .unwrap(),
            FsOp::List {
                rel: "sub".into(),
                include_hidden: true,
            }
        );
        assert!(parse_op("thread/fs/list", &json!({"path": 1})).is_err());
        assert!(parse_op("thread/fs/list", &json!({"includeHidden": "yes"})).is_err());

        assert_eq!(
            parse_op("thread/fs/readText", &json!({"path": "a.txt"})).unwrap(),
            FsOp::ReadText {
                rel: "a.txt".into()
            }
        );
        assert!(parse_op("thread/fs/readText", &json!({})).is_err());

        assert_eq!(
            parse_op(
                "thread/fs/writeText",
                &json!({"path": "a.txt", "content": "hi"})
            )
            .unwrap(),
            FsOp::WriteText {
                rel: "a.txt".into(),
                content: "hi".into(),
                expected_modified_ms: None,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/writeText",
                &json!({"path": "a.txt", "content": "hi", "expectedModifiedMs": 42}),
            )
            .unwrap(),
            FsOp::WriteText {
                rel: "a.txt".into(),
                content: "hi".into(),
                expected_modified_ms: Some(42),
            }
        );
        assert!(parse_op("thread/fs/writeText", &json!({"path": "a.txt"})).is_err());
        assert!(
            parse_op(
                "thread/fs/writeText",
                &json!({"path": "a.txt", "content": "hi", "expectedModifiedMs": "42"}),
            )
            .is_err()
        );

        assert_eq!(
            parse_op("thread/fs/readBinary", &json!({"path": "a.bin"})).unwrap(),
            FsOp::ReadBinary {
                rel: "a.bin".into(),
                offset: 0,
                max_bytes: MAX_BINARY_CHUNK_BYTES,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/readBinary",
                &json!({"path": "a.bin", "offset": 10, "maxBytes": 0}),
            )
            .unwrap(),
            FsOp::ReadBinary {
                rel: "a.bin".into(),
                offset: 10,
                max_bytes: MAX_BINARY_CHUNK_BYTES,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/readBinary",
                &json!({"path": "a.bin", "maxBytes": 999_999}),
            )
            .unwrap(),
            FsOp::ReadBinary {
                rel: "a.bin".into(),
                offset: 0,
                max_bytes: 999_999,
            }
        );
        assert!(
            parse_op(
                "thread/fs/readBinary",
                &json!({"path": "a.bin", "offset": -1})
            )
            .is_err()
        );
        assert!(parse_op("thread/fs/readBinary", &json!({})).is_err());

        assert_eq!(
            parse_op(
                "thread/fs/move",
                &json!({"sourcePath": "a.txt", "targetDir": "dst"})
            )
            .unwrap(),
            FsOp::Move {
                source_path: "a.txt".into(),
                target_dir: "dst".into(),
                overwrite: false,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/move",
                &json!({"sourcePath": "a.txt", "overwrite": true}),
            )
            .unwrap(),
            FsOp::Move {
                source_path: "a.txt".into(),
                target_dir: String::new(),
                overwrite: true,
            }
        );
        assert!(parse_op("thread/fs/move", &json!({})).is_err());
        assert!(
            parse_op(
                "thread/fs/move",
                &json!({"sourcePath": "a.txt", "targetDir": 1})
            )
            .is_err()
        );
        assert!(
            parse_op(
                "thread/fs/move",
                &json!({"sourcePath": "a.txt", "overwrite": "yes"})
            )
            .is_err()
        );

        assert_eq!(
            parse_op(
                "thread/fs/importExternal",
                &json!({"sourcePaths": ["/ext/a.txt"], "targetDir": "dst"})
            )
            .unwrap(),
            FsOp::ImportExternal {
                source_paths: vec!["/ext/a.txt".into()],
                target_dir: "dst".into(),
                overwrite: false,
            }
        );
        assert_eq!(
            parse_op(
                "thread/fs/importExternal",
                &json!({"sourcePaths": ["/ext/a.txt"], "overwrite": true}),
            )
            .unwrap(),
            FsOp::ImportExternal {
                source_paths: vec!["/ext/a.txt".into()],
                target_dir: String::new(),
                overwrite: true,
            }
        );
        assert!(parse_op("thread/fs/importExternal", &json!({})).is_err());
        assert!(parse_op("thread/fs/importExternal", &json!({"sourcePaths": []}),).is_err());
        assert!(parse_op("thread/fs/importExternal", &json!({"sourcePaths": [1]}),).is_err());
        assert!(parse_op("thread/fs/importExternal", &json!({"sourcePaths": [""]}),).is_err());
        assert!(
            parse_op(
                "thread/fs/importExternal",
                &json!({"sourcePaths": ["/x"], "targetDir": 1}),
            )
            .is_err()
        );
        assert!(
            parse_op(
                "thread/fs/importExternal",
                &json!({"sourcePaths": ["/x"], "overwrite": "yes"}),
            )
            .is_err()
        );
        assert_eq!(
            parse_op("thread/fs/delete", &json!({"path": "src/old.ts"})).unwrap(),
            FsOp::Delete {
                rel: "src/old.ts".into(),
            }
        );
        assert!(parse_op("thread/fs/delete", &json!({})).is_err());
        assert!(parse_op("thread/fs/delete", &json!({"path": 1})).is_err());
    }

    #[test]
    fn response_wire_shapes_are_camel_case_and_match_generated_types() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "hi").unwrap();

        let list = serde_json::to_value(list_dir_inner(dir.path(), "", false).unwrap()).unwrap();
        assert_eq!(
            list["root"],
            json!(fs::canonicalize(dir.path()).unwrap().to_string_lossy())
        );
        assert_eq!(list["path"], json!(""));
        let entries = list["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry["name"], json!("a.txt"));
        assert_eq!(entry["path"], json!("a.txt"));
        assert_eq!(entry["isDir"], json!(false));
        assert_eq!(entry["size"], json!(2));
        assert!(entry["modifiedMs"].as_i64().is_some());

        let text = serde_json::to_value(read_text_inner(dir.path(), "a.txt").unwrap()).unwrap();
        assert_eq!(text["path"], "a.txt");
        assert_eq!(text["content"], "hi");
        assert_eq!(text["size"], 2);
        assert!(text["modifiedMs"].as_i64().is_some());

        let written =
            serde_json::to_value(write_text_inner(dir.path(), "a.txt", "hey", None).unwrap())
                .unwrap();
        assert_eq!(written["path"], "a.txt");
        assert_eq!(written["size"], 3);
        assert!(written["modifiedMs"].as_i64().is_some());

        fs::write(dir.path().join("p.pdf"), b"%PDF-1.7\n").unwrap();
        let binary =
            serde_json::to_value(read_binary_inner(dir.path(), "p.pdf", 0, 1024).unwrap()).unwrap();
        assert_eq!(binary["path"], "p.pdf");
        assert_eq!(binary["mime"], "application/pdf");
        assert_eq!(binary["totalBytes"], 9);
        assert_eq!(binary["offset"], 0);
        assert_eq!(binary["dataBase64"].as_str().unwrap(), "JVBERi0xLjcK");
        assert_eq!(binary["eof"], true);
        // camelCase 键齐备，没有 snake_case 漏出。
        for key in ["total_bytes", "data_base64", "is_dir", "modified_ms"] {
            assert!(binary.get(key).is_none(), "unexpected snake_case key {key}");
            assert!(
                list["entries"][0].get(key).is_none(),
                "unexpected snake_case key {key}"
            );
        }

        // `thread/fs/move` 响应：camelCase `fromPath` / `toPath` / `moved`。
        fs::create_dir(dir.path().join("dst")).unwrap();
        let moved =
            serde_json::to_value(move_inner(dir.path(), "a.txt", "dst", false).unwrap()).unwrap();
        assert_eq!(
            moved,
            json!({"fromPath": "a.txt", "toPath": "dst/a.txt", "moved": true})
        );
        for key in ["from_path", "to_path"] {
            assert!(moved.get(key).is_none(), "unexpected snake_case key {key}");
        }

        // `thread/fs/importExternal` 响应：camelCase `importedPaths` / `skippedPaths`。
        let ext = TempDir::new().unwrap();
        fs::write(ext.path().join("e.txt"), "e").unwrap();
        let imported = serde_json::to_value(
            import_external_inner(
                dir.path(),
                &[ext.path().join("e.txt").to_string_lossy().into_owned()],
                "dst",
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            imported,
            json!({"importedPaths": ["dst/e.txt"], "skippedPaths": []})
        );
        for key in ["imported_paths", "skipped_paths"] {
            assert!(
                imported.get(key).is_none(),
                "unexpected snake_case key {key}"
            );
        }

        // `thread/fs/delete` 响应：camelCase `deleted` / `path` / `isDir`。
        let deleted =
            serde_json::to_value(delete_entry_inner(dir.path(), "dst/e.txt").unwrap()).unwrap();
        assert_eq!(
            deleted,
            json!({"deleted": true, "path": "dst/e.txt", "isDir": false})
        );
        assert!(deleted.get("is_dir").is_none(), "unexpected snake_case key");
    }

    #[test]
    fn move_file_and_dir_within_workspace() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("src/sub")).unwrap();
        fs::create_dir_all(tmp.path().join("dst")).unwrap();
        fs::write(tmp.path().join("src/a.txt"), "hello").unwrap();

        // Move file into dst
        let res = move_inner(tmp.path(), "src/a.txt", "dst", false).unwrap();
        assert_eq!(res.from_path, "src/a.txt");
        assert_eq!(res.to_path, "dst/a.txt");
        assert!(res.moved);
        assert!(!tmp.path().join("src/a.txt").exists());
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "hello"
        );

        // Move file back to workspace root ("")
        let res_root = move_inner(tmp.path(), "dst/a.txt", "", false).unwrap();
        assert_eq!(res_root.to_path, "a.txt");
        assert!(res_root.moved);
        assert!(tmp.path().join("a.txt").exists());

        // Move folder into dst
        let res_dir = move_inner(tmp.path(), "src", "dst", false).unwrap();
        assert_eq!(res_dir.to_path, "dst/src");
        assert!(res_dir.moved);
        assert!(tmp.path().join("dst/src/sub").is_dir());
    }

    #[test]
    fn move_noop_same_parent_and_rejects_self_or_descendant() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        fs::write(tmp.path().join("a/f.txt"), "x").unwrap();

        let noop = move_inner(tmp.path(), "a/f.txt", "a", false).unwrap();
        assert!(!noop.moved);
        assert_eq!(noop.from_path, "a/f.txt");
        assert_eq!(noop.to_path, "a/f.txt");

        assert!(move_inner(tmp.path(), "a", "a", false).is_err());
        assert!(move_inner(tmp.path(), "a", "a/b", false).is_err());
        assert!(move_inner(tmp.path(), "../outside", "a", false).is_err());

        #[cfg(unix)]
        {
            let outside = TempDir::new().unwrap();
            fs::write(outside.path().join("secret.txt"), "keep").unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                tmp.path().join("escape.txt"),
            )
            .unwrap();
            std::os::unix::fs::symlink(outside.path(), tmp.path().join("escape_dir")).unwrap();
            assert!(move_inner(tmp.path(), "escape.txt", "a", false).is_err());
            assert!(move_inner(tmp.path(), "a/f.txt", "escape_dir", false).is_err());
            assert_eq!(
                fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
                "keep"
            );
            assert!(tmp.path().join("a/f.txt").exists());
        }
    }

    #[test]
    fn move_conflict_requires_overwrite() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("dst")).unwrap();
        fs::write(tmp.path().join("a.txt"), "new").unwrap();
        fs::write(tmp.path().join("dst/a.txt"), "old").unwrap();

        let err = move_inner(tmp.path(), "a.txt", "dst", false).unwrap_err();
        assert_eq!(err.code_str(), Some("already_exists"));
        let rpc = err.to_rpc_error();
        assert_eq!(rpc.data.as_ref().unwrap()["code"], "already_exists");
        assert_eq!(rpc.data.as_ref().unwrap()["targetPath"], "dst/a.txt");
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "old"
        );

        let ok = move_inner(tmp.path(), "a.txt", "dst", true).unwrap();
        assert!(ok.moved);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "new"
        );
        assert!(!tmp.path().join("a.txt").exists());
    }

    #[test]
    fn move_overwrite_replaces_existing_directory_and_reports_is_dir() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("src/inner")).unwrap();
        fs::create_dir_all(tmp.path().join("dst/src/old")).unwrap();
        fs::write(tmp.path().join("src/inner/f.txt"), "fresh").unwrap();

        // 目标是同名目录：不覆盖时报 already_exists 且 isDir: true，磁盘不变。
        let err = move_inner(tmp.path(), "src", "dst", false).unwrap_err();
        assert_eq!(err.code_str(), Some("already_exists"));
        let rpc = err.to_rpc_error();
        assert_eq!(rpc.data.as_ref().unwrap()["targetPath"], "dst/src");
        assert_eq!(rpc.data.as_ref().unwrap()["isDir"], true);
        assert!(tmp.path().join("dst/src/old").is_dir());

        // 覆盖：旧目录被整体替换成源的树。
        let ok = move_inner(tmp.path(), "src", "dst", true).unwrap();
        assert!(ok.moved);
        assert_eq!(ok.to_path, "dst/src");
        assert!(!tmp.path().join("dst/src/old").exists());
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/src/inner/f.txt")).unwrap(),
            "fresh"
        );
        assert!(!tmp.path().join("src").exists());
    }

    #[test]
    fn move_rejects_non_dir_target_dir() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("dst")).unwrap();
        fs::write(tmp.path().join("dst/note.txt"), "x").unwrap();
        fs::write(tmp.path().join("a.txt"), "move me").unwrap();

        let err = move_inner(tmp.path(), "a.txt", "dst/note.txt", false).unwrap_err();
        assert_eq!(err.code_str(), None);
        assert!(
            err.message.contains("not a directory"),
            "unexpected message: {}",
            err.message
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
            "move me"
        );
        assert!(!tmp.path().join("dst/a.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn move_overwrite_replaces_symlink_destination_without_touching_its_target() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("dst")).unwrap();
        fs::write(tmp.path().join("real.txt"), "real").unwrap();
        fs::write(tmp.path().join("a.txt"), "fresh").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real.txt"), tmp.path().join("dst/a.txt"))
            .unwrap();

        // overwrite: false 时即使目标是符号链接也只报 already_exists，链接与源都不动。
        let err = move_inner(tmp.path(), "a.txt", "dst", false).unwrap_err();
        assert_eq!(err.code_str(), Some("already_exists"));
        assert!(
            fs::symlink_metadata(tmp.path().join("dst/a.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(tmp.path().join("a.txt").exists());

        // overwrite: true 只删链接本身，链接指向的真实文件保持不变。
        let ok = move_inner(tmp.path(), "a.txt", "dst", true).unwrap();
        assert!(ok.moved);
        let dest_meta = fs::symlink_metadata(tmp.path().join("dst/a.txt")).unwrap();
        assert!(!dest_meta.file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "fresh"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("real.txt")).unwrap(),
            "real"
        );
    }

    #[cfg(unix)]
    #[test]
    fn move_rejects_symlink_source_and_preserves_link_and_target() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("dst")).unwrap();
        fs::create_dir_all(tmp.path().join("dir")).unwrap();
        fs::write(tmp.path().join("real.txt"), "real").unwrap();

        std::os::unix::fs::symlink(tmp.path().join("real.txt"), tmp.path().join("link.txt"))
            .unwrap();
        std::os::unix::fs::symlink(tmp.path().join("dir"), tmp.path().join("link_dir")).unwrap();

        for source in ["link.txt", "link_dir"] {
            let err = move_inner(tmp.path(), source, "dst", false).unwrap_err();
            assert_eq!(err.code_str(), None);
            assert!(
                err.message.contains("symbolic link"),
                "unexpected message: {}",
                err.message
            );
        }
        // 链接与其指向的目标都必须原样留在原地，dst 里不出现任何内容。
        assert!(
            fs::symlink_metadata(tmp.path().join("link.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(tmp.path().join("link_dir"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("real.txt")).unwrap(),
            "real"
        );
        assert!(tmp.path().join("dir").is_dir());
        assert!(
            fs::read_dir(tmp.path().join("dst"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    /// 大小写不敏感文件系统（macOS 默认 APFS）上的祖先替换防护：源码里
    /// `dst/Inner/inner` 拖回 `dst` 时 `dest_abs = dst/inner` 与真实路径大小写
    /// 不同，必须经 `canonicalize(dest_abs)` 识别出它是源的祖先，否则
    /// `remove_dir_all` 会连源一起删掉，随后 `rename` 报 ENOENT。
    #[test]
    fn move_overwrite_ancestor_guard_handles_case_insensitive_dest() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("dst/Inner/inner")).unwrap();
        fs::write(tmp.path().join("dst/Inner/inner/f.txt"), "keep").unwrap();
        if fs::symlink_metadata(tmp.path().join("dst/inner")).is_err() {
            // 大小写敏感文件系统：`dst/inner` 并不存在，本场景不成立。
            return;
        }

        let err = move_inner(tmp.path(), "dst/Inner/inner", "dst", true).unwrap_err();
        assert_eq!(err.code_str(), None);
        assert!(
            err.message.contains("ancestor"),
            "unexpected message: {}",
            err.message
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/Inner/inner/f.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn parse_op_stat_batch_validates_paths_and_limit() {
        assert_eq!(
            parse_op(
                "thread/fs/statBatch",
                &json!({"paths": ["a.md"], "preferredWorktree": ".worktrees/feat-a"})
            )
            .unwrap(),
            FsOp::StatBatch {
                paths: vec!["a.md".into()],
                preferred_worktree: Some(".worktrees/feat-a".into()),
            }
        );
        assert!(parse_op("thread/fs/statBatch", &json!({})).is_err());
        let too_many: Vec<String> = (0..65).map(|i| format!("f{i}.md")).collect();
        assert!(parse_op("thread/fs/statBatch", &json!({"paths": too_many})).is_err());
        assert!(parse_op("thread/fs/statBatch", &json!({"paths": [1]})).is_err());
        assert!(
            parse_op(
                "thread/fs/statBatch",
                &json!({"paths": [], "preferredWorktree": 1})
            )
            .is_err()
        );
        assert_eq!(
            parse_op("thread/fs/statBatch", &json!({"paths": []})).unwrap(),
            FsOp::StatBatch {
                paths: vec![],
                preferred_worktree: None,
            }
        );
    }

    #[test]
    fn stat_batch_inner_classifies_and_maps_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/main.md"), "main").unwrap();

        // 1-level user worktree with .git file
        let wt1 = root.join(".worktrees/feat-a");
        std::fs::create_dir_all(wt1.join("docs")).unwrap();
        std::fs::write(wt1.join(".git"), "gitdir: ../../.git/worktrees/feat-a").unwrap();
        std::fs::write(wt1.join("docs/wt-only.md"), "wt").unwrap();
        std::fs::write(wt1.join("docs/main.md"), "wt-modified").unwrap();

        // 2-level driver worktree with .git file
        let wt2 = root.join(".worktrees/kanban/card-1");
        std::fs::create_dir_all(wt2.join("docs")).unwrap();
        std::fs::write(wt2.join(".git"), "gitdir: ../../../.git/worktrees/card-1").unwrap();
        std::fs::write(wt2.join("docs/kanban-only.md"), "k").unwrap();

        let res = stat_batch_inner(
            root,
            &[
                "docs/main.md".into(),
                "docs".into(),
                "docs/wt-only.md".into(),
                "docs/kanban-only.md".into(),
                ".worktrees/deleted-wt/docs/main.md".into(),
                ".worktrees/kanban/deleted-card/docs/main.md".into(),
                "../escape.md".into(),
                "docs/nope.md".into(),
            ],
            None,
        );
        assert_eq!(res.entries[0].kind, ThreadFsStatKind::File);
        assert_eq!(res.entries[0].resolved_path, None);
        assert_eq!(res.entries[1].kind, ThreadFsStatKind::Dir);
        assert_eq!(res.entries[2].kind, ThreadFsStatKind::File);
        assert_eq!(
            res.entries[2].resolved_path.as_deref(),
            Some(".worktrees/feat-a/docs/wt-only.md")
        );
        assert_eq!(res.entries[3].kind, ThreadFsStatKind::File);
        assert_eq!(
            res.entries[3].resolved_path.as_deref(),
            Some(".worktrees/kanban/card-1/docs/kanban-only.md")
        );
        assert_eq!(res.entries[4].kind, ThreadFsStatKind::File);
        assert_eq!(
            res.entries[4].resolved_path.as_deref(),
            Some("docs/main.md")
        );
        assert_eq!(res.entries[5].kind, ThreadFsStatKind::File);
        assert_eq!(
            res.entries[5].resolved_path.as_deref(),
            Some("docs/main.md")
        );
        assert_eq!(res.entries[6].kind, ThreadFsStatKind::Missing);
        assert_eq!(res.entries[7].kind, ThreadFsStatKind::Missing);

        // With preferredWorktree, modified file in worktree takes precedence over main
        let pref = stat_batch_inner(root, &["docs/main.md".into()], Some(".worktrees/feat-a"));
        assert_eq!(pref.entries[0].kind, ThreadFsStatKind::File);
        assert_eq!(
            pref.entries[0].resolved_path.as_deref(),
            Some(".worktrees/feat-a/docs/main.md")
        );
    }

    #[test]
    fn stat_batch_picks_latest_mtime_and_tie_breaks_lexicographically() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for wt in ["a", "b"] {
            let wt_root = root.join(".worktrees").join(wt);
            std::fs::create_dir_all(wt_root.join("docs")).unwrap();
            std::fs::write(wt_root.join(".git"), "gitdir: ../../.git/worktrees/x").unwrap();
            std::fs::write(wt_root.join("docs/f.md"), wt).unwrap();
        }
        let set_mtime = |wt: &str, secs: u64| {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(root.join(".worktrees").join(wt).join("docs/f.md"))
                .unwrap();
            file.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
            )
            .unwrap();
        };
        set_mtime("a", 100);
        set_mtime("b", 200);
        let res = stat_batch_inner(root, &["docs/f.md".into()], None);
        assert_eq!(
            res.entries[0].resolved_path.as_deref(),
            Some(".worktrees/b/docs/f.md")
        );
        // 相同 mtime 时按工作树路径字典序取较小者。
        set_mtime("a", 200);
        let res = stat_batch_inner(root, &["docs/f.md".into()], None);
        assert_eq!(
            res.entries[0].resolved_path.as_deref(),
            Some(".worktrees/a/docs/f.md")
        );
    }

    #[cfg(unix)]
    #[test]
    fn stat_batch_rejects_symlink_escape() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.md"), "secret").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        let res = stat_batch_inner(root, &["link/secret.md".into()], None);
        assert_eq!(res.entries[0].kind, ThreadFsStatKind::Missing);
        assert_eq!(res.entries[0].resolved_path, None);

        // 工作树内的符号链接逃逸同样被拒。
        let wt = root.join(".worktrees/evil");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../../.git/worktrees/evil").unwrap();
        std::os::unix::fs::symlink(outside.path(), wt.join("linked")).unwrap();
        let res = stat_batch_inner(root, &["linked/secret.md".into()], None);
        assert_eq!(res.entries[0].kind, ThreadFsStatKind::Missing);
    }

    #[test]
    fn owns_matches_only_thread_fs_methods() {
        for m in [
            "thread/fs/importExternal",
            "thread/fs/list",
            "thread/fs/readText",
            "thread/fs/writeText",
            "thread/fs/readBinary",
            "thread/fs/move",
            "thread/fs/delete",
            "thread/fs/statBatch",
        ] {
            assert!(owns(m), "{m} must be owned");
        }
        for m in ["thread/fs/unknown", "thread/list", "fs/listDir", ""] {
            assert!(!owns(m), "{m} must not be owned");
        }
    }

    #[test]
    fn import_external_copies_files_and_dirs_preserving_source() {
        let ws = TempDir::new().unwrap();
        let ext = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("inbox")).unwrap();
        fs::write(ext.path().join("note.txt"), "external").unwrap();
        fs::create_dir_all(ext.path().join("bundle/nested")).unwrap();
        fs::write(ext.path().join("bundle/nested/a.md"), "# hi").unwrap();

        let res = import_external_inner(
            ws.path(),
            &[
                ext.path().join("note.txt").to_string_lossy().into_owned(),
                ext.path().join("bundle").to_string_lossy().into_owned(),
            ],
            "inbox",
            false,
        )
        .unwrap();

        assert_eq!(res.imported_paths, vec!["inbox/note.txt", "inbox/bundle"]);
        assert!(res.skipped_paths.is_empty());
        // Originals still exist (copy semantics)
        assert!(ext.path().join("note.txt").exists());
        assert!(ext.path().join("bundle/nested/a.md").exists());
        // Copies exist inside workspace
        assert_eq!(
            fs::read_to_string(ws.path().join("inbox/note.txt")).unwrap(),
            "external"
        );
        assert_eq!(
            fs::read_to_string(ws.path().join("inbox/bundle/nested/a.md")).unwrap(),
            "# hi"
        );
    }

    #[test]
    fn import_external_conflict_prescan_is_atomic_and_overwrite_replaces() {
        let ws = TempDir::new().unwrap();
        let ext = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("dst")).unwrap();
        fs::write(ws.path().join("dst/b.txt"), "old-b").unwrap();
        fs::write(ext.path().join("a.txt"), "new-a").unwrap();
        fs::write(ext.path().join("b.txt"), "new-b").unwrap();

        let sources = vec![
            ext.path().join("a.txt").to_string_lossy().into_owned(),
            ext.path().join("b.txt").to_string_lossy().into_owned(),
        ];

        let err = import_external_inner(ws.path(), &sources, "dst", false).unwrap_err();
        assert_eq!(err.code_str(), Some("already_exists"));
        assert_eq!(
            err.to_rpc_error().data.as_ref().unwrap()["conflicts"],
            json!(["dst/b.txt"])
        );
        // Atomic pre-scan: a.txt was NOT copied before conflict was reported
        assert!(!ws.path().join("dst/a.txt").exists());
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/b.txt")).unwrap(),
            "old-b"
        );

        let ok = import_external_inner(ws.path(), &sources, "dst", true).unwrap();
        assert_eq!(ok.imported_paths, vec!["dst/a.txt", "dst/b.txt"]);
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/b.txt")).unwrap(),
            "new-b"
        );
    }

    #[test]
    fn import_external_skips_same_file_and_rejects_ancestor_dir() {
        let ws = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("sub")).unwrap();
        let existing = ws.path().join("sub/same.txt");
        fs::write(&existing, "keep").unwrap();

        let skipped = import_external_inner(
            ws.path(),
            &[existing.to_string_lossy().into_owned()],
            "sub",
            true,
        )
        .unwrap();
        assert!(skipped.imported_paths.is_empty());
        assert_eq!(skipped.skipped_paths, vec!["sub/same.txt"]);
        assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");

        // Copying workspace root into its own subfolder must fail
        let err = import_external_inner(
            ws.path(),
            &[ws.path().to_string_lossy().into_owned()],
            "sub",
            false,
        );
        assert!(err.is_err());
    }

    #[test]
    fn import_external_rejects_bad_sources_duplicates_and_non_dir_target() {
        let ws = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("dst")).unwrap();
        fs::write(ws.path().join("not_a_dir.txt"), "x").unwrap();
        let ext_a = TempDir::new().unwrap();
        let ext_b = TempDir::new().unwrap();
        fs::create_dir_all(ext_a.path().join("foo")).unwrap();
        fs::create_dir_all(ext_b.path().join("foo")).unwrap();
        fs::write(ext_a.path().join("foo/a.txt"), "a").unwrap();
        fs::write(ext_b.path().join("foo/b.txt"), "b").unwrap();

        // Non-absolute source.
        assert!(import_external_inner(ws.path(), &["relative.txt".into()], "dst", false).is_err());
        // Missing source.
        let missing = ws.path().join("missing.txt").to_string_lossy().into_owned();
        assert!(import_external_inner(ws.path(), &[missing], "dst", false).is_err());
        // Duplicate basenames in one batch are rejected outright.
        let sources = vec![
            ext_a.path().join("foo").to_string_lossy().into_owned(),
            ext_b.path().join("foo").to_string_lossy().into_owned(),
        ];
        let dup_err = import_external_inner(ws.path(), &sources, "dst", true).unwrap_err();
        assert!(dup_err.code_str().is_none());
        assert!(dup_err.message.contains("duplicate"), "{}", dup_err.message);
        assert!(!ws.path().join("dst/foo").exists());
        // targetDir must be a directory.
        assert!(import_external_inner(ws.path(), &sources[..1], "not_a_dir.txt", false).is_err());
        // Escaping targetDir rejected by resolve_confined_path.
        assert!(import_external_inner(ws.path(), &sources[..1], "../x", false).is_err());
    }

    #[test]
    fn import_external_overwrite_replaces_existing_dir_and_enforces_limits() {
        // 字节与条目上限都由生产常量给出，注入的小上限只用于下面触顶，故这里钉住默认值。
        assert_eq!(MAX_IMPORT_ENTRIES, 10_000);
        assert_eq!(MAX_IMPORT_BYTES, 512 * 1024 * 1024);
        let ws = TempDir::new().unwrap();
        let ext = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("dst/bundle/old")).unwrap();
        fs::write(ws.path().join("dst/bundle/old/stale.txt"), "stale").unwrap();
        fs::create_dir_all(ext.path().join("bundle/fresh")).unwrap();
        fs::write(ext.path().join("bundle/fresh/new.txt"), "new").unwrap();

        let src = ext.path().join("bundle").to_string_lossy().into_owned();
        let ok = import_external_inner(ws.path(), std::slice::from_ref(&src), "dst", true).unwrap();
        assert_eq!(ok.imported_paths, vec!["dst/bundle"]);
        assert!(!ws.path().join("dst/bundle/old").exists());
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/bundle/fresh/new.txt")).unwrap(),
            "new"
        );

        // Byte limit: a sparse file larger than MAX_IMPORT_BYTES is rejected.
        let huge = fs::File::create(ext.path().join("huge.bin")).unwrap();
        huge.set_len(MAX_IMPORT_BYTES + 1).unwrap();
        let huge_err = import_external_inner(
            ws.path(),
            &[ext.path().join("huge.bin").to_string_lossy().into_owned()],
            "dst",
            false,
        )
        .unwrap_err();
        assert!(huge_err.code_str().is_none());
        assert!(huge_err.message.contains("limit"), "{}", huge_err.message);
        assert!(!ws.path().join("dst/huge.bin").exists());

        // Entry limit: 3 dirs × 8 files + 3 dirs + root = 28 > injected limit 20.
        // 注入上限而不是铺 10202 个条目：命中同一条计数与拒绝路径，磁盘上只建 28 个。
        let many = ext.path().join("many");
        for d in 0..3 {
            let dir = many.join(format!("d{d}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..8 {
                fs::write(dir.join(format!("f{f}")), "x").unwrap();
            }
        }
        let many_err = import_external_inner_with_limits(
            ws.path(),
            &[many.to_string_lossy().into_owned()],
            "dst",
            false,
            MAX_IMPORT_BYTES,
            20,
        )
        .unwrap_err();
        assert!(many_err.code_str().is_none());
        assert!(many_err.message.contains("entries"), "{}", many_err.message);
        assert!(!ws.path().join("dst/many").exists());
    }

    #[cfg(unix)]
    #[test]
    fn import_external_skips_nested_symlinks_and_rejects_sockets() {
        let ws = TempDir::new().unwrap();
        let ext = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("dst")).unwrap();
        fs::create_dir_all(ext.path().join("tree")).unwrap();
        fs::write(ext.path().join("tree/real.txt"), "real").unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            ext.path().join("tree/escape.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), ext.path().join("tree/escape_dir")).unwrap();

        let res = import_external_inner(
            ws.path(),
            &[ext.path().join("tree").to_string_lossy().into_owned()],
            "dst",
            false,
        )
        .unwrap();
        assert_eq!(res.imported_paths, vec!["dst/tree"]);
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/tree/real.txt")).unwrap(),
            "real"
        );
        assert!(!ws.path().join("dst/tree/escape.txt").exists());
        assert!(!ws.path().join("dst/tree/escape_dir").exists());

        // A socket as a top-level source is rejected (not a regular file/dir).
        let sock = ext.path().join("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert!(
            import_external_inner(
                ws.path(),
                &[sock.to_string_lossy().into_owned()],
                "dst",
                false,
            )
            .is_err()
        );

        // A top-level symlink is resolved to its real target but keeps the dragged name.
        let alias = ext.path().join("alias.txt");
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), &alias).unwrap();
        let res = import_external_inner(
            ws.path(),
            &[alias.to_string_lossy().into_owned()],
            "dst",
            false,
        )
        .unwrap();
        assert_eq!(res.imported_paths, vec!["dst/alias.txt"]);
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/alias.txt")).unwrap(),
            "secret"
        );

        // A trailing `..` is rejected as an invalid file name.
        let dotdot = format!("{}/..", ext.path().display());
        assert!(import_external_inner(ws.path(), &[dotdot], "dst", false).is_err());
    }

    #[test]
    fn import_external_never_replaces_an_ancestor_of_the_source() {
        let ws = TempDir::new().unwrap();
        // 目标目录里已有 `inner/`，而源是 `inner/inner`：`overwrite` 若先删
        // `dst/inner` 就会连源一起删掉，必须先拒绝。
        fs::create_dir_all(ws.path().join("dst/inner/inner")).unwrap();
        fs::write(ws.path().join("dst/inner/inner/f.txt"), "keep").unwrap();

        let src = ws
            .path()
            .join("dst/inner/inner")
            .to_string_lossy()
            .into_owned();
        let err = import_external_inner(ws.path(), &[src], "dst", true).unwrap_err();
        assert!(err.code_str().is_none());
        assert!(
            err.message.contains("ancestor"),
            "unexpected message: {}",
            err.message
        );
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/inner/inner/f.txt")).unwrap(),
            "keep"
        );
    }

    /// 大小写不敏感文件系统（macOS 默认 APFS）上的祖先替换防护：
    /// 目标目录里的 `dst/Inner/inner` 拖回 `dst` 时 `dest_abs = dst/inner` 与真实
    /// 路径大小写不同，必须经 `canonicalize(dest_abs)` 识别出它是源的祖先目录，
    /// 否则 `remove_dir_all` 会连 `dst/Inner`（含源）一起删掉。
    #[test]
    fn import_external_ancestor_guard_handles_case_insensitive_dest() {
        let ws = TempDir::new().unwrap();
        fs::create_dir_all(ws.path().join("dst/Inner/inner")).unwrap();
        fs::write(ws.path().join("dst/Inner/inner/f.txt"), "keep").unwrap();
        if std::fs::symlink_metadata(ws.path().join("dst/inner")).is_err() {
            // 大小写敏感文件系统：`dst/inner` 并不存在，本场景不成立。
            return;
        }

        let src = ws
            .path()
            .join("dst/Inner/inner")
            .to_string_lossy()
            .into_owned();
        let err = import_external_inner(ws.path(), &[src], "dst", true).unwrap_err();
        assert!(err.code_str().is_none());
        assert!(
            err.message.contains("ancestor"),
            "unexpected message: {}",
            err.message
        );
        // 源（以及它所在的大写目录）必须仍在。
        assert_eq!(
            fs::read_to_string(ws.path().join("dst/Inner/inner/f.txt")).unwrap(),
            "keep"
        );
    }

    /// `targetDir` 为空字符串（工作区根）时 `to_path` 用裸文件名，且同文件回拖记 skip。
    #[test]
    fn import_external_into_workspace_root_uses_bare_names() {
        let ws = TempDir::new().unwrap();
        let ext = TempDir::new().unwrap();
        fs::write(ext.path().join("note.txt"), "root").unwrap();
        fs::create_dir_all(ext.path().join("bundle")).unwrap();
        fs::write(ext.path().join("bundle/a.md"), "# a").unwrap();

        let res = import_external_inner(
            ws.path(),
            &[
                ext.path().join("note.txt").to_string_lossy().into_owned(),
                ext.path().join("bundle").to_string_lossy().into_owned(),
            ],
            "",
            false,
        )
        .unwrap();
        assert_eq!(res.imported_paths, vec!["note.txt", "bundle"]);
        assert!(res.skipped_paths.is_empty());
        assert_eq!(
            fs::read_to_string(ws.path().join("note.txt")).unwrap(),
            "root"
        );
        assert_eq!(
            fs::read_to_string(ws.path().join("bundle/a.md")).unwrap(),
            "# a"
        );

        // 工作区根上的同一文件再拖回根：skip，不先删后拷自毁。
        let skipped = import_external_inner(
            ws.path(),
            &[ws.path().join("note.txt").to_string_lossy().into_owned()],
            "",
            true,
        )
        .unwrap();
        assert!(skipped.imported_paths.is_empty());
        assert_eq!(skipped.skipped_paths, vec!["note.txt"]);
        assert_eq!(
            fs::read_to_string(ws.path().join("note.txt")).unwrap(),
            "root"
        );
    }

    /// 阶段二（TOCTOU）分支：预检之后目标才出现时，`overwrite == false` 必须报
    /// `already_exists` 而不是静默删除；`overwrite == true` 才移除，且移除前
    /// 复查根内约束与「绝不删除源的祖先」。
    #[test]
    fn prepare_overwrite_dest_honors_overwrite_and_ancestor_guard() {
        let ws = TempDir::new().unwrap();
        let root = ws.path().canonicalize().unwrap();
        let src = TempDir::new().unwrap();
        fs::write(src.path().join("late.txt"), "new").unwrap();
        let src_path = src.path().canonicalize().unwrap();

        // overwrite == false 且目标已存在：拒绝并保留原内容。
        let dst = root.join("late");
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("keep.txt"), "keep").unwrap();
        let err = prepare_overwrite_dest(&dst, &root, &src_path, "late", false).unwrap_err();
        assert_eq!(err.code_str(), Some("already_exists"));
        assert_eq!(
            err.to_rpc_error().data.as_ref().unwrap()["conflicts"],
            json!(["late"])
        );
        assert_eq!(fs::read_to_string(dst.join("keep.txt")).unwrap(), "keep");

        // overwrite == true：移除旧目录。
        prepare_overwrite_dest(&dst, &root, &src_path, "late", true).unwrap();
        assert!(!dst.exists());

        // 目标不存在：无论 overwrite 与否都是无操作。
        prepare_overwrite_dest(&dst, &root, &src_path, "late", false).unwrap();

        // 目标（非符号链接）是源的祖先目录：拒绝删除，源保留。
        fs::create_dir_all(root.join("dst/inner/inner")).unwrap();
        fs::write(root.join("dst/inner/inner/f.txt"), "keep").unwrap();
        let inner_src = root.join("dst/inner/inner");
        let err = prepare_overwrite_dest(
            &root.join("dst/inner"),
            &root,
            &inner_src,
            "dst/inner",
            true,
        )
        .unwrap_err();
        assert!(
            err.message.contains("ancestor"),
            "unexpected message: {}",
            err.message
        );
        assert_eq!(
            fs::read_to_string(root.join("dst/inner/inner/f.txt")).unwrap(),
            "keep"
        );

        // 符号链接目标只删链接本身（不跟进真实目录），不算「源的祖先」。
        #[cfg(unix)]
        {
            let link = root.join("link-to-src");
            std::os::unix::fs::symlink(root.join("dst/inner"), &link).unwrap();
            prepare_overwrite_dest(&link, &root, &inner_src, "link-to-src", true).unwrap();
            assert!(std::fs::symlink_metadata(&link).is_err());
            assert!(root.join("dst/inner/inner/f.txt").exists());
        }

        // 根外目标：拒绝。
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("x"), "x").unwrap();
        let err = prepare_overwrite_dest(outside.path(), &root, &src_path, "../outside", true)
            .unwrap_err();
        assert!(
            err.message.contains("escapes"),
            "unexpected message: {}",
            err.message
        );
        assert!(outside.path().join("x").exists());
    }

    #[test]
    fn delete_entry_removes_file_and_dir_and_keeps_symlink_target() {
        let ws = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let outside_file = outside.path().join("keep.txt");
        std::fs::write(&outside_file, "safe").unwrap();

        std::fs::write(ws.path().join("a.txt"), "hi").unwrap();
        std::fs::create_dir_all(ws.path().join("nested/sub")).unwrap();
        std::fs::write(ws.path().join("nested/sub/b.txt"), "bye").unwrap();

        let file_res = delete_entry_inner(ws.path(), "a.txt").unwrap();
        assert!(file_res.deleted);
        assert_eq!(file_res.path, "a.txt");
        assert!(!file_res.is_dir);
        assert!(!ws.path().join("a.txt").exists());

        let dir_res = delete_entry_inner(ws.path(), "nested").unwrap();
        assert!(dir_res.deleted);
        assert_eq!(dir_res.path, "nested");
        assert!(dir_res.is_dir);
        assert!(!ws.path().join("nested").exists());

        assert!(delete_entry_inner(ws.path(), "").is_err());
        assert!(delete_entry_inner(ws.path(), "../escape").is_err());

        #[cfg(unix)]
        {
            let link = ws.path().join("ext-link.txt");
            std::os::unix::fs::symlink(&outside_file, &link).unwrap();
            let link_res = delete_entry_inner(ws.path(), "ext-link.txt").unwrap();
            assert!(link_res.deleted);
            assert!(!link_res.is_dir);
            assert!(std::fs::symlink_metadata(&link).is_err());
            assert!(outside_file.exists());
        }
    }
}
