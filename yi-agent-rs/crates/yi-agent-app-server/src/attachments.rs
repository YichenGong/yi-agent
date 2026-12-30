//! 附件落盘、安全化、清单渲染与清理。
//!
//! 附件复制进「该 thread 自己的工作区目录」而不是全局哈希去重目录：
//! 全局去重会让两个 thread 共享同一文件，删掉其一即误删另一方的附件。按
//! thread 隔离后「删除 = 删除整个目录」，无需引用计数（见设计 §6）。

use crate::protocol::Attachment;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_ATTACHMENT_BYTES_ENV: &str = "YI_AGENT_ATTACHMENT_MAX_BYTES";

#[derive(Debug)]
pub enum AttachmentError {
    TooLarge { size: u64, max: u64 },
    NotAFile(PathBuf),
    Io(std::io::Error),
}

/// 解析大小上限；缺省 50 MiB。非法值回退默认（不 panic）。
pub fn resolve_max_bytes() -> u64 {
    match std::env::var(MAX_ATTACHMENT_BYTES_ENV) {
        Ok(raw) => raw
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(MAX_ATTACHMENT_BYTES),
        Err(_) => MAX_ATTACHMENT_BYTES,
    }
}

/// 去掉路径分隔符与控制字符，避免目录穿越；空名回退 `attachment`。
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() || c == ':' {
                '_'
            } else {
                c
            }
        })
        .collect();
    // 只按两端空白裁剪；不裁 `.`，否则 `../..` 里的前导点会被吃掉，
    // 且 `..` 这类纯点名字要靠下面的全点判断兜底。
    let trimmed = cleaned.trim();
    // 纯点名字（`.`, `..`）会解析成当前/上级目录，视为空名。
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `path` 字段的值：相对工作区根，供手写路径与工具使用。
pub fn stored_relative_path(thread_id: &str, stored_name: &str) -> String {
    format!(".yi-agent/attachments/{thread_id}/{stored_name}")
}

fn thread_dir(cwd: &Path, thread_id: &str) -> PathBuf {
    cwd.join(".yi-agent").join("attachments").join(thread_id)
}

/// 复制一份附件进工作区，返回其元数据。
///
/// 文件名形如 `<sha256[0:8]>-<安全化原名>`：同一 thread 内重复附加同一内容会
/// 命中同一路径（幂等覆盖），跨 thread 则各存一份。
pub fn store_attachment(
    cwd: &Path,
    thread_id: &str,
    src: &Path,
    max_bytes: u64,
) -> Result<Attachment, AttachmentError> {
    let meta = std::fs::metadata(src).map_err(AttachmentError::Io)?;
    if meta.is_dir() {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| src.to_string_lossy().into_owned());
        let path = match (cwd.canonicalize(), src.canonicalize()) {
            (Ok(canon_cwd), Ok(canon_src)) => match canon_src.strip_prefix(&canon_cwd) {
                Ok(rel) => {
                    let s = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    if s.is_empty() { ".".to_string() } else { s }
                }
                Err(_) => canon_src.to_string_lossy().into_owned(),
            },
            _ => src.to_string_lossy().into_owned(),
        };
        return Ok(Attachment {
            name,
            path,
            mime: Some("inode/directory".to_string()),
            size: 0,
        });
    }
    if !meta.is_file() {
        return Err(AttachmentError::NotAFile(src.to_path_buf()));
    }
    if meta.len() > max_bytes {
        return Err(AttachmentError::TooLarge {
            size: meta.len(),
            max: max_bytes,
        });
    }
    let bytes = std::fs::read(src).map_err(AttachmentError::Io)?;

    let original = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let safe = sanitize_filename(original);
    let digest = Sha256::digest(&bytes);
    let hex = format!("{digest:x}");
    let stored_name = format!("{}-{safe}", &hex[..8]);

    let dir = thread_dir(cwd, thread_id);
    std::fs::create_dir_all(&dir).map_err(AttachmentError::Io)?;
    std::fs::write(dir.join(&stored_name), &bytes).map_err(AttachmentError::Io)?;

    let mime = mime_for(Path::new(&safe));
    Ok(Attachment {
        name: original.to_string(),
        path: stored_relative_path(thread_id, &stored_name),
        mime,
        size: meta.len(),
    })
}

/// 按扩展名给一个提示性 MIME（不追求完备，仅用于 UI 与清单展示）。
fn mime_for(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match ext.as_str() {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "txt" | "md" | "csv" => "text/plain",
        "html" | "htm" => "text/html",
        "rtf" => "application/rtf",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xls" => "application/vnd.ms-excel",
        "xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
        "xlsb" => "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        // 图片与 `image/read`、`image_prep` 支持的四种格式对齐。桌面图片走
        // `type:"image"` 不进附件清单,故这里主要服务 iOS 分片上传(commit 会把
        // 该 MIME 回给客户端)。
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    Some(mime.to_string())
}

/// 删除该 thread 的全部附件；尽力而为——目录不存在不算失败，空壳目录顺手收走。
pub fn remove_attachments(cwd: &Path, thread_id: &str) {
    let dir = thread_dir(cwd, thread_id);
    if let Err(e) = std::fs::remove_dir_all(&dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("[app-server] failed to remove attachments for {thread_id}: {e}");
    }
    // 不留空壳：与 settings_store 清理空 `.yi-agent` 目录的做法一致。
    let _ = std::fs::remove_dir(cwd.join(".yi-agent").join("attachments"));
}

/// 从 `turn/start` 的 params 里拆出用户文本与附件源路径。
///
/// 非 text / attachment 的 block 仍被忽略。
pub fn parse_input(params: &serde_json::Value) -> (String, Vec<String>) {
    let (text, paths, _links) = parse_input_with_links(params);
    (text, paths)
}

/// 同 [`parse_input`]，另外拆出文本块上的行内链接。
///
/// 每个 `text` 块可带 `links: [{start, end, url}]`，偏移是**该块文本内**的
/// UTF-8 字节坐标；拼接多块时按已拼接文本的字节长度整体平移。末尾统一经
/// [`crate::inline_links::sanitize_links`] 校验（拒绝危险协议、越界、非 char
/// boundary 与重叠条目）。malformed 的 `links` 字段按空处理，不影响文本与附件。
pub fn parse_input_with_links(
    params: &serde_json::Value,
) -> (String, Vec<String>, Vec<crate::protocol::InlineLink>) {
    let Some(input) = params.get("input").and_then(|v| v.as_array()) else {
        return (String::new(), Vec::new(), Vec::new());
    };
    let mut text = String::new();
    let mut paths = Vec::new();
    let mut links: Vec<crate::protocol::InlineLink> = Vec::new();
    for block in input {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                    let base = text.len();
                    text.push_str(t);
                    if let Some(raw) = block.get("links")
                        && let Ok(block_links) =
                            serde_json::from_value::<Vec<crate::protocol::InlineLink>>(raw.clone())
                    {
                        for link in block_links {
                            // `start`/`end` 是客户端给的 `usize`：debug 下
                            // `+ base` 溢出会 panic，release 下回绕成看似合法的
                            // 偏移。溢出即丢弃该条（与越界同样按无效处理）。
                            let (Some(start), Some(end)) =
                                (link.start.checked_add(base), link.end.checked_add(base))
                            else {
                                continue;
                            };
                            links.push(crate::protocol::InlineLink {
                                start,
                                end,
                                url: link.url,
                            });
                        }
                    }
                }
            }
            Some("attachment") => {
                if let Some(p) = block.get("path").and_then(|p| p.as_str()) {
                    paths.push(p.to_string());
                }
            }
            _ => {}
        }
    }
    let links = crate::inline_links::sanitize_links(&text, &links);
    (text, paths, links)
}

/// `turn/start` 的图片输入来源。
#[derive(Debug, Clone, PartialEq)]
pub enum ImageInput {
    /// 桌面端：文件选择器给的绝对路径，服务端负责复制。
    Path(String),
    /// iOS 端：分片上传先经 `image/upload/*` 落盘，这里只带 `uploadId`；
    /// 服务端用上传登记表把它解析成同一份已落盘的附件。
    Upload(String),
}

/// 拆出图片输入块：`{type:"image", path}`（桌面）与 `{type:"uploaded_image", uploadId}`
/// （iOS 分片上传）。非图片块一律忽略。
///
/// 图片**不**并入 `parse_input` 的附件清单：文档附件走 `prompt_with_attachments`
/// 注入文本清单，图片则变成模型可见的 `ContentBlock::Image`。两者可以共存。
pub fn parse_image_inputs(params: &serde_json::Value) -> Vec<ImageInput> {
    let Some(input) = params.get("input").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in input {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("image") => {
                if let Some(p) = block.get("path").and_then(|p| p.as_str()) {
                    out.push(ImageInput::Path(p.to_string()));
                }
            }
            Some("uploaded_image") => {
                if let Some(id) = block.get("uploadId").and_then(|v| v.as_str()) {
                    out.push(ImageInput::Upload(id.to_string()));
                }
            }
            _ => {}
        }
    }
    out
}

/// 清单里展示的名字：先走路径安全化（`/`、`\`、控制字符、`:` 全变 `_`），
/// 再把连续空白折叠成单个空格，最后整体加双引号。
///
/// 名字是用户可控字节进入模型上下文的唯一入口，必须做到两件事：换行等控制
/// 字符不能伪造出第二条清单行，靠间距也不能伪装出结构。
pub fn manifest_name(name: &str) -> String {
    let sanitized = sanitize_filename(name);
    let mut collapsed = String::with_capacity(sanitized.len());
    let mut in_ws = false;
    for c in sanitized.chars() {
        if c.is_whitespace() {
            in_ws = true;
            continue;
        }
        if in_ws && !collapsed.is_empty() {
            collapsed.push(' ');
        }
        in_ws = false;
        collapsed.push(c);
    }
    format!("\"{collapsed}\"")
}

/// 把附件清单拼进发给 agent 的 prompt。
///
/// `Item.text` 仍然只是用户原话（气泡只显示原话 + chip），这段注入只出现在
/// 送给模型的消息里。
pub fn prompt_with_attachments(text: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return text.to_string();
    }
    let mut out = String::from(text);
    let has_dir = attachments
        .iter()
        .any(|a| a.mime.as_deref() == Some("inode/directory"));
    if has_dir {
        out.push_str(
            "\n\nAttached files and directories (use read_document or file tools as appropriate):\n",
        );
    } else {
        out.push_str("\n\nAttached files (read them with read_document):\n");
    }
    for a in attachments {
        if a.mime.as_deref() == Some("inode/directory") {
            out.push_str(&format!(
                "- {} (directory) -> {}\n",
                manifest_name(&a.name),
                a.path
            ));
        } else {
            let mime = a.mime.as_deref().unwrap_or("application/octet-stream");
            out.push_str(&format!(
                "- {} ({mime}, {} bytes) -> {}\n",
                manifest_name(&a.name),
                a.size,
                a.path
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_separators_and_control_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(sanitize_filename("报告:最终版.pdf"), "报告_最终版.pdf");
        assert_eq!(sanitize_filename("   "), "attachment");
        assert!(!sanitize_filename("a/b").contains('/'));
    }

    #[test]
    fn stored_name_is_hash_prefixed_in_a_per_thread_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("报告.pdf");
        std::fs::write(&src, b"hello").unwrap();

        let att = store_attachment(tmp.path(), "thread-1", &src, 1024).unwrap();
        assert!(
            att.path.starts_with(".yi-agent/attachments/thread-1/"),
            "{}",
            att.path
        );
        assert!(att.path.ends_with("-报告.pdf"), "{}", att.path);
        assert_eq!(att.size, 5);
        assert_eq!(att.name, "报告.pdf");
        let on_disk = tmp.path().join(&att.path);
        assert!(on_disk.is_file(), "{on_disk:?} missing");
    }

    #[test]
    fn the_same_file_attached_twice_reuses_one_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("a.txt");
        std::fs::write(&src, b"same").unwrap();
        let first = store_attachment(tmp.path(), "t1", &src, 1024).unwrap();
        let second = store_attachment(tmp.path(), "t1", &src, 1024).unwrap();
        assert_eq!(first.path, second.path);
    }

    #[test]
    fn different_threads_get_separate_copies() {
        // 这是「删一个 thread 不能误删另一个的附件」的结构保证。
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("a.txt");
        std::fs::write(&src, b"same").unwrap();
        let a = store_attachment(tmp.path(), "ta", &src, 1024).unwrap();
        let b = store_attachment(tmp.path(), "tb", &src, 1024).unwrap();
        assert_ne!(a.path, b.path);
        remove_attachments(tmp.path(), "ta");
        assert!(!tmp.path().join(&a.path).exists());
        assert!(tmp.path().join(&b.path).is_file(), "tb's copy must survive");
    }

    #[test]
    fn oversized_file_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("big.bin");
        std::fs::write(&src, vec![0u8; 100]).unwrap();
        match store_attachment(tmp.path(), "t1", &src, 10) {
            Err(AttachmentError::TooLarge { size, max }) => {
                assert_eq!(size, 100);
                assert_eq!(max, 10);
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn removing_a_thread_also_drops_an_empty_attachments_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("a.txt");
        std::fs::write(&src, b"x").unwrap();
        store_attachment(tmp.path(), "t1", &src, 1024).unwrap();
        remove_attachments(tmp.path(), "t1");
        assert!(
            !tmp.path().join(".yi-agent/attachments").exists(),
            "leftover shell dir"
        );
    }

    #[test]
    fn parse_input_splits_text_and_attachment_paths() {
        let params = serde_json::json!({
            "threadId": "t1",
            "input": [
                { "type": "attachment", "path": "/tmp/a.pdf" },
                { "type": "text", "text": "总结一下" },
                { "type": "attachment", "path": "/tmp/b.docx" }
            ]
        });
        let (text, paths) = parse_input(&params);
        assert_eq!(text, "总结一下");
        assert_eq!(
            paths,
            vec!["/tmp/a.pdf".to_string(), "/tmp/b.docx".to_string()]
        );
    }

    #[test]
    fn parse_input_allows_attachment_only_messages() {
        let params = serde_json::json!({
            "input": [{ "type": "attachment", "path": "/tmp/a.pdf" }]
        });
        let (text, paths) = parse_input(&params);
        assert!(text.is_empty());
        assert_eq!(paths.len(), 1);
    }

    #[test]
    fn prompt_lists_attachments_deterministically() {
        let atts = vec![Attachment {
            name: "报告.pdf".into(),
            path: ".yi-agent/attachments/t1/a1b2c3d4-报告.pdf".into(),
            mime: Some("application/pdf".into()),
            size: 1234,
        }];
        let prompt = prompt_with_attachments("总结一下", &atts);
        assert!(prompt.starts_with("总结一下"));
        assert!(prompt.contains("read_document"));
        // 名字必须带引号，且整行逐字确定（改名会直接打断模型看的结构）。
        assert_eq!(
            prompt,
            "总结一下\n\nAttached files (read them with read_document):\n\
             - \"报告.pdf\" (application/pdf, 1234 bytes) -> \
             .yi-agent/attachments/t1/a1b2c3d4-报告.pdf\n"
        );
    }

    /// 名字是用户可控字节进入模型上下文的唯一入口：换行不得伪造第二条清单行。
    #[test]
    fn a_newline_in_the_name_cannot_forge_a_manifest_line() {
        let atts = vec![Attachment {
            name: "evil\n- forged line.pdf".into(),
            path: ".yi-agent/attachments/t1/a1b2c3d4-evil.pdf".into(),
            mime: Some("application/pdf".into()),
            size: 10,
        }];
        let prompt = prompt_with_attachments("hi", &atts);
        // 清单体：一行只对应一个附件。
        let manifest_lines: Vec<&str> = prompt
            .lines()
            .skip_while(|l| !l.starts_with("Attached files"))
            .skip(1)
            .filter(|l| l.starts_with("- "))
            .collect();
        assert_eq!(
            manifest_lines.len(),
            1,
            "a newline forged an extra line: {prompt:?}"
        );
        // 原始换行必须已被替换，不能原样进入 prompt。
        assert!(
            !prompt.contains("evil\n- forged"),
            "raw newline survived: {prompt:?}"
        );
        assert!(
            prompt.contains("evil_- forged"),
            "sanitized name missing: {prompt:?}"
        );
    }

    /// 名字里的空白折叠成单个空格，且整体被引号包住，无法靠间距伪造结构。
    ///
    /// 顺序是先 `sanitize_filename`（制表符等控制字符→`_`）再折叠空白：连续
    /// 空格会塌成一个，而制表符这一层已被安全化抹掉。
    #[test]
    fn manifest_name_collapses_whitespace_and_is_quoted() {
        let atts = vec![Attachment {
            name: "a\t\tb   c.pdf".into(),
            path: ".yi-agent/attachments/t1/deadbeef-c.pdf".into(),
            mime: None,
            size: 3,
        }];
        let prompt = prompt_with_attachments("x", &atts);
        assert!(
            prompt.contains("- \"a__b c.pdf\" (application/octet-stream, 3 bytes) -> "),
            "{prompt:?}"
        );
        // 纯空白折叠：连续空格塌成一个，引号保证边界确定。
        assert_eq!(manifest_name("a    b.pdf"), "\"a b.pdf\"");
        assert_eq!(manifest_name("  前导 与 尾随  "), "\"前导 与 尾随\"");
    }

    #[test]
    fn empty_attachments_still_return_the_bare_text() {
        assert_eq!(prompt_with_attachments("只有正文", &[]), "只有正文");
    }

    #[test]
    fn parse_image_inputs_keeps_only_image_blocks() {
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "image", "path": "/tmp/a.png" },
                { "type": "text", "text": "hi" },
                { "type": "attachment", "path": "/tmp/b.pdf" },
                { "type": "image" },
                { "type": "image", "path": "/tmp/c.jpg" }
            ]
        });
        assert_eq!(
            parse_image_inputs(&params),
            vec![
                ImageInput::Path("/tmp/a.png".into()),
                ImageInput::Path("/tmp/c.jpg".into())
            ]
        );
    }

    #[test]
    fn parse_image_inputs_tolerates_missing_input() {
        assert!(parse_image_inputs(&serde_json::json!({})).is_empty());
        assert!(parse_image_inputs(&serde_json::json!({ "input": "nope" })).is_empty());
    }

    /// iOS 路径：`{type:"uploaded_image", uploadId}` 解析成 `ImageInput::Upload`，
    /// 与桌面的 `{type:"image", path}` 可共存且保序；缺 `uploadId` 的块被忽略。
    #[test]
    fn parse_image_inputs_reads_uploaded_image_blocks_too() {
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "image", "path": "/tmp/a.png" },
                { "type": "uploaded_image", "uploadId": "upload-1" },
                { "type": "text", "text": "hi" },
                { "type": "uploaded_image" },
                { "type": "uploaded_image", "uploadId": "upload-2" }
            ]
        });
        assert_eq!(
            parse_image_inputs(&params),
            vec![
                ImageInput::Path("/tmp/a.png".into()),
                ImageInput::Upload("upload-1".into()),
                ImageInput::Upload("upload-2".into())
            ]
        );
    }

    /// 与图片块同理：`uploaded_image` 也不能进 `parse_input` 的文本/文档清单，
    /// 否则 `uploadId` 会被当路径复制、还会被塞进附件清单。
    #[test]
    fn parse_input_ignores_uploaded_image_blocks() {
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "uploaded_image", "uploadId": "upload-1" },
                { "type": "text", "text": "hi" }
            ]
        });
        let (text, paths) = parse_input(&params);
        assert_eq!(text, "hi");
        assert!(paths.is_empty(), "{paths:?}");
    }

    /// 图片块在 `parse_input` 里必须落进 `_ => {}`：既不能进文本，也不能进文档
    /// 附件路径（否则同一张图会被复制两次、还会被塞进文本清单）。
    #[test]
    fn parse_input_ignores_image_blocks() {
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "image", "path": "/tmp/a.png" },
                { "type": "text", "text": "hi" }
            ]
        });
        let (text, paths) = parse_input(&params);
        assert_eq!(text, "hi");
        assert!(paths.is_empty(), "{paths:?}");
    }

    /// 多个 `text` 块的 `links` 偏移是**块内**坐标：拼接后必须按前一块的 UTF-8
    /// 字节长度整体平移；危险协议与越界条目在解析时就被 `sanitize_links` 剔除。
    #[test]
    fn parse_input_with_links_offsets_later_blocks_and_sanitizes() {
        let first_text = "看 @接口文档";
        let second_text = " 和 @设计稿";
        let api_start = first_text.find("@接口文档").unwrap();
        let design_start = second_text.find("@设计稿").unwrap();
        let params: serde_json::Value = serde_json::json!({
            "input": [
                {
                    "type": "text",
                    "text": first_text,
                    "links": [{
                        "start": api_start,
                        "end": api_start + "@接口文档".len(),
                        "url": "https://example.com/api",
                    }],
                },
                { "type": "attachment", "path": "/tmp/report.pdf" },
                {
                    "type": "text",
                    "text": second_text,
                    "links": [
                        {
                            "start": design_start,
                            "end": design_start + "@设计稿".len(),
                            "url": "javascript:alert(1)",
                        },
                        {
                            "start": design_start,
                            "end": design_start + "@设计稿".len(),
                            "url": "https://example.com/design",
                        },
                    ],
                },
            ]
        });
        let (text, paths, links) = parse_input_with_links(&params);
        assert_eq!(text, format!("{first_text}{second_text}"));
        assert_eq!(paths, vec!["/tmp/report.pdf".to_string()]);
        assert_eq!(links.len(), 2, "{links:?}");
        assert_eq!(links[0].start, api_start);
        assert_eq!(links[0].url, "https://example.com/api");
        let shifted = first_text.len() + design_start;
        assert_eq!(links[1].start, shifted);
        assert_eq!(links[1].end, shifted + "@设计稿".len());
        assert_eq!(links[1].url, "https://example.com/design");
    }

    /// 客户端给的偏移是未校验的 `usize`：`+ base` 溢出时必须丢弃该条而不是
    /// panic（debug）或回绕成合法偏移（release）；同一块里合法条目照常保留。
    #[test]
    fn parse_input_with_links_drops_overflowing_offsets() {
        let first_text = "看 @接口文档";
        let second_text = " 和 @设计稿";
        let design_start = second_text.find("@设计稿").unwrap();
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "text", "text": first_text },
                {
                    "type": "text",
                    "text": second_text,
                    "links": [
                        {
                            "start": usize::MAX,
                            "end": usize::MAX,
                            "url": "https://example.com/overflow",
                        },
                        {
                            "start": design_start,
                            "end": design_start + "@设计稿".len(),
                            "url": "https://example.com/design",
                        },
                    ],
                },
            ]
        });
        let (text, _paths, links) = parse_input_with_links(&params);
        assert_eq!(text, format!("{first_text}{second_text}"));
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].start, first_text.len() + design_start);
        assert_eq!(links[0].url, "https://example.com/design");
    }

    /// malformed 的 `links` 字段（不是数组 / 条目缺字段）按空处理，文本与附件
    /// 照常解析，不连带丢数据。
    #[test]
    fn parse_input_with_links_ignores_malformed_links_field() {
        let params: serde_json::Value = serde_json::json!({
            "input": [
                { "type": "text", "text": "看 ", "links": "not-an-array" },
                { "type": "attachment", "path": "/tmp/report.pdf" },
                {
                    "type": "text",
                    "text": "@接口文档",
                    "links": [{ "start": 0, "end": 5 }],
                },
            ]
        });
        let (text, paths, links) = parse_input_with_links(&params);
        assert_eq!(text, "看 @接口文档");
        assert_eq!(paths, vec!["/tmp/report.pdf".to_string()]);
        assert!(links.is_empty(), "{links:?}");
    }

    #[test]
    fn directory_attachment_records_relative_path_without_copying() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("src/components");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.ts"), "export {}").unwrap();

        let att = store_attachment(tmp.path(), "thread-1", &dir, 1024).unwrap();
        assert_eq!(att.name, "components");
        assert_eq!(att.path, "src/components");
        assert_eq!(att.mime.as_deref(), Some("inode/directory"));
        assert_eq!(att.size, 0);
        assert!(!tmp.path().join(".yi-agent/attachments/thread-1").exists());
    }

    #[test]
    fn prompt_with_attachments_formats_directory_entries() {
        let dir_att = Attachment {
            name: "components".into(),
            path: "src/components".into(),
            mime: Some("inode/directory".into()),
            size: 0,
        };
        let prompt = prompt_with_attachments("看看这里", &[dir_att]);
        assert!(
            prompt.contains("\"components\" (directory) -> src/components"),
            "{prompt}"
        );
    }

    #[test]
    fn mime_for_recognizes_spreadsheet_extensions() {
        assert_eq!(
            mime_for(Path::new("budget.xlsx")).as_deref(),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
        );
        assert_eq!(
            mime_for(Path::new("legacy.xls")).as_deref(),
            Some("application/vnd.ms-excel")
        );
        assert_eq!(
            mime_for(Path::new("macro.xlsm")).as_deref(),
            Some("application/vnd.ms-excel.sheet.macroEnabled.12")
        );
        assert_eq!(
            mime_for(Path::new("binary.xlsb")).as_deref(),
            Some("application/vnd.ms-excel.sheet.binary.macroEnabled.12")
        );
        assert_eq!(
            mime_for(Path::new("calc.ods")).as_deref(),
            Some("application/vnd.oasis.opendocument.spreadsheet")
        );
    }
}
