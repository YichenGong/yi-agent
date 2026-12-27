use crate::error::ToolsError;
use std::path::{Path, PathBuf};

/// canonicalize 根集：能 canonicalize 的用规范路径，顺序保持（`[0]` 仍是主根），
/// 相同项去重。根不存在时回退原始路径——与 `SandboxPolicy::canonicalize_root` 同口径，
/// 保证"删除中的根"不会让所有路径解析直接报 IO 错。
pub fn canonicalize_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    canonicalize_roots_with(roots, cfg!(windows))
}

/// 平台参数化版 [`canonicalize_roots`]：`windows = true` 时按 Windows 语义
/// （剥 verbatim、`/` 转 `\`、大小写折叠）判重，否则按字节身份判重。
pub(crate) fn canonicalize_roots_with(roots: &[PathBuf], windows: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(roots.len());
    let mut seen: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let key = normalize_key_for_compare_with(&canonical, windows);
        if !seen.contains(&key) {
            seen.push(key);
            out.push(canonical);
        }
    }
    out
}

/// 路径是否落在根集中任一根之内。
pub(crate) fn contained_in_any(candidate: &Path, roots: &[PathBuf]) -> bool {
    contained_in_any_with(candidate, roots, cfg!(windows))
}

/// 平台参数化版 [`contained_in_any`]。
///
/// Windows 下用规范化后的字符串做包含判定（`Path::starts_with` 在非 Windows
/// 主机上不把 `\` 当分隔符，且大小写敏感，无法表达 Windows 语义），并显式
/// 要求组件边界，避免 `C:\Repo` 误吞 `C:\Repository`。
pub(crate) fn contained_in_any_with(candidate: &Path, roots: &[PathBuf], windows: bool) -> bool {
    if windows {
        let candidate = windows_path_key(candidate);
        roots.iter().any(|root| {
            let root = windows_path_key(root);
            if root.is_empty() {
                return false;
            }
            if candidate == root {
                return true;
            }
            let prefix = if root.ends_with('\\') {
                root
            } else {
                format!("{root}\\")
            };
            candidate.starts_with(&prefix)
        })
    } else {
        let candidate = normalize_for_containment(candidate);
        roots
            .iter()
            .any(|root| candidate.starts_with(normalize_for_containment(root)))
    }
}

/// Windows 语义的路径比较键：剥 verbatim 前缀、`/` 转 `\`、去尾部重复分隔符、
/// 整条小写化。只用于比较/去重，不得用于回显或打开文件（会丢原始大小写）。
fn windows_path_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix_str(&path.to_string_lossy());
    let mut text = stripped.replace('/', "\\");
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// 供比较/去重使用的路径键。
///
/// Windows 下剥 verbatim 前缀、`/` 转 `\`、整条路径小写折叠；
/// 其他平台是身份映射，保持原有字节级语义。
pub fn normalize_key_for_compare(path: &Path) -> PathBuf {
    normalize_key_for_compare_with(path, cfg!(windows))
}

pub(crate) fn normalize_key_for_compare_with(path: &Path, windows: bool) -> PathBuf {
    if windows {
        PathBuf::from(windows_path_key(path))
    } else {
        path.to_path_buf()
    }
}

/// 给人/模型看的路径文本：统一剥掉 Windows verbatim 前缀
/// （`\\?\C:\foo` → `C:\foo`，`\\?\UNC\srv\share` → `\\srv\share`）。
/// 其他路径原样返回。
pub fn display_path(path: &Path) -> String {
    strip_verbatim_prefix_str(&path.to_string_lossy())
}

/// Normalize a path for containment comparison.
///
/// On Windows, `canonicalize` yields extended-length verbatim paths
/// (`\\?\C:\...`) and drive-letter case can differ between an absolute input
/// and the canonicalized root. Strip the verbatim prefix and uppercase the drive
/// letter before comparing components. On Unix this is the identity, preserving
/// exact byte-level behavior.
#[cfg(windows)]
fn normalize_for_containment(path: &Path) -> PathBuf {
    let stripped = strip_verbatim_prefix(path);
    let text = stripped.to_string_lossy();
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let mut upper = text.into_owned();
        let mut chars = upper.chars();
        if let Some(first) = chars.next() {
            let replacement = first.to_ascii_uppercase().to_string();
            upper = replacement + chars.as_str();
        }
        return PathBuf::from(upper);
    }
    stripped
}

#[cfg(not(windows))]
fn normalize_for_containment(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// 词法兜底专用的包含检查：先找到 `normalized` 最深的**已存在**祖先并 canonicalize，
/// 再把尚未存在的尾部组件拼回去，最后做包含判定。
///
/// 动机（macOS）：`TempDir` 落在 `/var/folders/...`，而 `/var` 是指向 `/private/var`
/// 的符号链接。根集已被 `canonicalize_roots` 规范成 `/private/var/...`，但
/// "绝对路径按原样解释"的候选仍是 `/var/...`；此时纯词法前缀比较会把**根内**路径
/// 误判为逃逸。canonicalize 系统级符号链接消除这一失真。
///
/// 相比纯词法比较只会更准确、不会更宽松：拼回去的尾部组件都不含 `..`（调用方传入的是
/// `lexical_normalize` 的结果），因此不可能借由它逃逸；祖先的规范路径是操作系统的真实答案。
/// 真实逃逸仍然被拒绝——`/etc/passwd` 规范为 `/private/etc/passwd`，
/// `<primary>/../..` 规范为 `/private/var`，都不在根集内。
fn lexical_contained_in_any(normalized: &Path, roots: &[PathBuf]) -> bool {
    let mut suffix: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = normalized;
    loop {
        if let Ok(canonical) = cursor.canonicalize() {
            let resolved = suffix
                .iter()
                .rev()
                .fold(canonical, |acc, component| acc.join(component));
            return contained_in_any(&resolved, roots);
        }
        match (cursor.file_name(), cursor.parent()) {
            (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                suffix.push(name);
                cursor = parent;
            }
            // 连根都没有可 canonicalize 的祖先（或尾部是特殊组件）：退回纯词法比较。
            _ => return contained_in_any(normalized, roots),
        }
    }
}

/// 多根版 [`resolve_and_check_roots`]：相对路径拼**主根**（`roots[0]`），
/// 包含检查要求落在**任一根**之内。
///
/// - Absolute paths are interpreted as-is (but must still be inside a root).
/// - Relative paths are joined to the primary root.
/// - Parent directories that don't exist yet cause an error (callers should
///   create them first when writing).
pub fn resolve_and_check_roots(roots: &[PathBuf], path: &str) -> Result<PathBuf, ToolsError> {
    let roots = canonicalize_roots(roots);
    let primary = roots
        .first()
        .cloned()
        .ok_or_else(|| ToolsError::PathEscapesRoot(PathBuf::from(path)))?;

    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        primary.join(path)
    };

    // For paths that don't exist yet, canonicalize the parent.
    let (parent, file_name) = match candidate.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => (parent, candidate.file_name()),
        _ => {
            // Root path bypass: candidate.parent() is None or empty
            // (e.g. path == "/"). Canonicalize and verify containment.
            if let Ok(full_canonical) = candidate.canonicalize() {
                if !contained_in_any(&full_canonical, &roots) {
                    return Err(ToolsError::PathEscapesRoot(candidate));
                }
                return Ok(full_canonical);
            }
            return Ok(candidate);
        }
    };

    let canonical_parent = match parent.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Parent doesn't exist. Before returning NotFound, check lexically
            // whether the path escapes root (catches `../` escapes even when
            // the resolved parent doesn't exist on disk).
            let normalized = lexical_normalize(&candidate);
            if !contained_in_any(&normalized, &roots) {
                return Err(ToolsError::PathEscapesRoot(candidate));
            }
            return Err(ToolsError::NotFound(candidate));
        }
        Err(e) => return Err(ToolsError::Io(e)),
    };

    if !contained_in_any(&canonical_parent, &roots) {
        return Err(ToolsError::PathEscapesRoot(candidate));
    }

    let resolved = match file_name {
        Some(name) => canonical_parent.join(name),
        None => canonical_parent,
    };

    // If the resolved path exists, verify it doesn't escape via symlink.
    // The parent-canonicalize above only checks the parent directory; a
    // symlink as the final component could still point outside the root set.
    if let Ok(full_canonical) = resolved.canonicalize() {
        if !contained_in_any(&full_canonical, &roots) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        return Ok(full_canonical);
    }

    Ok(resolved)
}

/// 多根版 [`resolve_for_write_roots`]。
///
/// Like `resolve_and_check_roots` but allows the target path (and parent dirs)
/// to not exist yet. Used by WriteTool which creates parent directories as
/// needed. Security is enforced via lexical normalization: `../` escapes are
/// still rejected, and if the path *does* exist, symlink escapes are caught via
/// canonicalize.
pub fn resolve_for_write_roots(roots: &[PathBuf], path: &str) -> Result<PathBuf, ToolsError> {
    let roots = canonicalize_roots(roots);
    let primary = roots
        .first()
        .cloned()
        .ok_or_else(|| ToolsError::PathEscapesRoot(PathBuf::from(path)))?;

    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        primary.join(path)
    };

    // If the full path already exists, canonicalize and verify containment.
    // This catches symlink escapes on the final component.
    if let Ok(full_canonical) = candidate.canonicalize() {
        if !contained_in_any(&full_canonical, &roots) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        return Ok(full_canonical);
    }

    // Path doesn't exist - try canonicalizing parent to catch symlink escapes
    // in intermediate directories (e.g., evil_dir -> /etc, then writing
    // evil_dir/passwd would escape via the symlinked parent).
    if let Some(parent) = candidate.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(canonical_parent) = parent.canonicalize()
    {
        if !contained_in_any(&canonical_parent, &roots) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        // Parent exists and is inside a root - safe to write here
        let file_name = candidate.file_name().unwrap_or_default();
        return Ok(canonical_parent.join(file_name));
    }

    // Parent doesn't exist either - use lexical normalization as last resort
    // to verify the path stays within the root set without touching the fs.
    // 词法兜底前先把"最深已存在祖先"的规范路径拼回来，避免 `/var` 这类系统级
    // 符号链接造成的词法前缀误判（详见 `lexical_contained_in_any`）。
    let normalized = lexical_normalize(&candidate);
    if !lexical_contained_in_any(&normalized, &roots) {
        return Err(ToolsError::PathEscapesRoot(candidate));
    }

    // 返回值与单根版有差异（brief 要求记录）：原单根 `resolve_for_write` 的最后一步是
    // `Ok(candidate)`（未归一化），多根版返回 `normalized`；多根版更严格——归一化后的路径
    // 仍须落在根集之内，因此这里的归一化不是放宽而是收紧。
    Ok(normalized)
}

/// 单根包装（**仅测试**）：等价于把 `root` 当作唯一根。
///
/// 生产代码（FS 工具）已全部改用 [`resolve_and_check_roots`]；这里只服务于本模块的单根
/// 行为回归测试——单根是空根集的退化情形，必须逐字节保持旧语义。故用 `#[cfg(test)]`
/// 而不是 `allow(dead_code)`：它不属于生产面，不该进二进制。
///
/// Resolve `path` relative to `root`, then verify the canonicalized path
/// is still inside `root`. Prevents `../` escapes and symlink escapes.
///
/// - Absolute paths are interpreted as-is (but must still be inside root).
/// - Relative paths are joined to root.
/// - Parent directories that don't exist yet cause an error (callers should
///   create them first when writing).
#[cfg(test)]
pub fn resolve_and_check(root: &Path, path: &str) -> Result<PathBuf, ToolsError> {
    resolve_and_check_roots(&[root.to_path_buf()], path)
}

/// 单根包装（**仅测试**）：见 [`resolve_and_check`] 的说明。
///
/// Like `resolve_and_check` but allows the target path (and parent dirs) to
/// not exist yet. Used by WriteTool which creates parent directories as needed.
#[cfg(test)]
pub fn resolve_for_write(root: &Path, path: &str) -> Result<PathBuf, ToolsError> {
    resolve_for_write_roots(&[root.to_path_buf()], path)
}

/// Strip the Windows extended-length verbatim prefix from a path for display.
///
/// `\\?\C:\repo` becomes `C:\repo` and `\\?\UNC\srv\share` becomes
/// `\\srv\share`. Other paths are returned unchanged. The input is treated as
/// text rather than a `Path` because on non-Windows hosts the separator and
/// prefix are not parsed as Windows path components, and tests for this
/// normalization must run on every platform.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    PathBuf::from(strip_verbatim_prefix_str(&path.to_string_lossy()))
}

/// String form of [`strip_verbatim_prefix`].
pub fn strip_verbatim_prefix_str(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    path.to_string()
}

/// Lexically normalize a path by resolving `.` and `..` components
/// without touching the filesystem. Used as a fallback check when
/// `canonicalize()` fails because the path doesn't exist.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // Only pop normal components; never pop past root.
                if let Some(std::path::Component::Normal(_)) = components.last() {
                    components.pop();
                }
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn resolves_relative_path_inside_root() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("file.txt"), "hi").unwrap();
        let resolved = resolve_and_check(tmp.path(), "file.txt").unwrap();
        assert_eq!(
            resolved,
            tmp.path().join("file.txt").canonicalize().unwrap()
        );
    }

    #[test]
    fn resolves_nested_relative_path() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub/file.txt"), "hi").unwrap();
        let resolved = resolve_and_check(tmp.path(), "sub/file.txt").unwrap();
        assert_eq!(
            resolved,
            tmp.path().join("sub/file.txt").canonicalize().unwrap()
        );
    }

    #[test]
    fn rejects_dotdot_escape() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        // Try ../../etc/passwd
        let result = resolve_and_check(tmp.path(), "sub/../../etc/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn returns_not_found_for_missing_parent() {
        let tmp = TempDir::new().unwrap();
        let result = resolve_and_check(tmp.path(), "nonexistent/file.txt");
        assert!(matches!(result, Err(ToolsError::NotFound(_))));
    }

    #[test]
    fn rejects_absolute_path_outside_root() {
        let tmp = TempDir::new().unwrap();
        let result = resolve_and_check(tmp.path(), "/etc/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let tmp = TempDir::new().unwrap();
        // Create a file outside root to target via symlink.
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "secret").unwrap();

        // Create a symlink inside root pointing to the outside file.
        let link_path = tmp.path().join("evil_link");
        std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();

        // The symlink is inside root lexically, but canonicalizes outside.
        let result = resolve_and_check(tmp.path(), "evil_link");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn resolve_for_write_allows_nonexistent_parent() {
        let tmp = TempDir::new().unwrap();
        let result = resolve_for_write(tmp.path(), "nonexistent/dir/file.txt");
        assert!(result.is_ok());
    }

    #[test]
    fn resolve_for_write_rejects_dotdot_escape() {
        let tmp = TempDir::new().unwrap();
        let result = resolve_for_write(tmp.path(), "sub/../../etc/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn resolve_for_write_rejects_absolute_outside_root() {
        let tmp = TempDir::new().unwrap();
        let result = resolve_for_write(tmp.path(), "/etc/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_for_write_rejects_symlink_escape() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "secret").unwrap();

        let link_path = tmp.path().join("evil_link");
        std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();

        let result = resolve_for_write(tmp.path(), "evil_link");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_for_write_rejects_symlink_dir_escape() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        // Create a symlink dir inside root pointing outside
        symlink(outside.path(), tmp.path().join("evil_dir")).unwrap();
        let result = resolve_for_write(tmp.path(), "evil_dir/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn roots_resolve_relative_against_primary() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        fs::write(a.path().join("file.txt"), "hi").unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let resolved = resolve_and_check_roots(&roots, "file.txt").unwrap();
        assert_eq!(resolved, a.path().join("file.txt").canonicalize().unwrap());
    }

    #[test]
    fn roots_accept_absolute_path_inside_secondary() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        fs::write(b.path().join("sib.txt"), "hi").unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let target = b.path().join("sib.txt").to_string_lossy().to_string();
        let resolved = resolve_and_check_roots(&roots, &target).unwrap();
        assert_eq!(resolved, b.path().join("sib.txt").canonicalize().unwrap());
    }

    #[test]
    fn roots_reject_dotdot_escape_out_of_all_roots() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let result = resolve_and_check_roots(&roots, "../escape.txt");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn roots_reject_absolute_outside_all_roots() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let result = resolve_and_check_roots(&roots, "/etc/passwd");
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    #[cfg(unix)]
    fn roots_reject_symlink_escape_from_secondary() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let secret = TempDir::new().unwrap();
        fs::write(secret.path().join("secret.txt"), "no").unwrap();
        std::os::unix::fs::symlink(secret.path(), b.path().join("evil")).unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let result =
            resolve_and_check_roots(&roots, &format!("{}/evil/secret.txt", b.path().display()));
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn roots_write_allows_nonexistent_parent_in_secondary() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let target = b
            .path()
            .join("new/dir/file.txt")
            .to_string_lossy()
            .to_string();
        let resolved = resolve_for_write_roots(&roots, &target).unwrap();
        assert_eq!(resolved, b.path().join("new/dir/file.txt"));
    }

    #[test]
    #[cfg(unix)]
    fn roots_reject_symlinked_parent_escape_on_write() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), b.path().join("link")).unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let target = format!("{}/link/passwd", b.path().display());
        let result = resolve_for_write_roots(&roots, &target);
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn empty_roots_is_an_error() {
        let result = resolve_and_check_roots(&[], "file.txt");
        assert!(result.is_err());
    }

    #[test]
    #[cfg(unix)]
    fn roots_write_rejects_symlink_escape_from_secondary() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let secret = TempDir::new().unwrap();
        fs::write(secret.path().join("secret.txt"), "no").unwrap();
        // 终组件符号链接：写在次根内，指向根外。
        std::os::unix::fs::symlink(secret.path().join("secret.txt"), b.path().join("evil.txt"))
            .unwrap();
        let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        let target = b.path().join("evil.txt").to_string_lossy().to_string();
        let result = resolve_for_write_roots(&roots, &target);
        assert!(matches!(result, Err(ToolsError::PathEscapesRoot(_))));
    }

    #[test]
    fn empty_roots_is_an_error_for_write() {
        let result = resolve_for_write_roots(&[], "file.txt");
        assert!(result.is_err());
    }
    // ---- 新增：根路径与非常规父路径的边界 ----
    #[test]
    fn resolve_rejects_the_filesystem_root() {
        let tmp = TempDir::new().unwrap();
        // `Path::new("/").parent()` 是 None，走的是「根路径绕行」分支；
        // 该分支必须仍然断言包含关系，否则 `/` 会被当成合法结果返回。
        let result = resolve_and_check(tmp.path(), "/");
        assert!(
            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
            "根路径必须被拒，实际：{result:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn resolve_propagates_permission_denied_instead_of_not_found() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a");
        fs::create_dir(&a).unwrap();
        fs::create_dir(a.join("b")).unwrap();
        // canonicalize 会因 EACCES 失败，但这不是「路径不存在」——
        // 若把任何错误都当成 NotFound，会把权限问题伪装成「文件没找到」，
        // 用户的排障方向就完全错了。
        fs::set_permissions(&a, fs::Permissions::from_mode(0o000)).unwrap();
        let result = resolve_and_check(tmp.path(), "a/b/child.txt");
        fs::set_permissions(&a, fs::Permissions::from_mode(0o755)).unwrap();
        match result {
            Err(ToolsError::Io(err)) => {
                assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
            }
            other => panic!("期望 Io(PermissionDenied)，实际：{other:?}"),
        }
    }

    #[test]
    fn strip_verbatim_prefix_drive_path() {
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\C:\repo\file.rs"),
            r"C:\repo\file.rs"
        );
    }

    #[test]
    fn strip_verbatim_prefix_unc_path() {
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\UNC\srv\share\repo"),
            r"\\srv\share\repo"
        );
    }

    #[test]
    fn strip_verbatim_prefix_leaves_regular_paths_unchanged() {
        assert_eq!(strip_verbatim_prefix_str("/tmp/repo"), "/tmp/repo");
        assert_eq!(strip_verbatim_prefix_str(r"C:\repo"), r"C:\repo");
    }

    // ---- display_path / normalize_key_for_compare ----

    #[test]
    fn display_path_strips_verbatim_prefixes() {
        assert_eq!(display_path(Path::new(r"\\?\C:\foo")), r"C:\foo");
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\srv\share\repo")),
            r"\\srv\share\repo"
        );
        assert_eq!(display_path(Path::new(r"C:\foo")), r"C:\foo");
        assert_eq!(display_path(Path::new("/tmp/repo")), "/tmp/repo");
    }

    #[test]
    fn normalize_key_for_compare_matches_platform_semantics() {
        let raw = Path::new(r"\\?\C:\Repo\Src");
        let key = normalize_key_for_compare(raw);
        if cfg!(windows) {
            assert_eq!(key, PathBuf::from(r"c:\repo\src"));
        } else {
            // Unix 路径区分大小写:身份映射,原有字节级行为不变。
            assert_eq!(key, raw.to_path_buf());
        }
    }

    #[test]
    fn normalize_key_for_compare_windows_folds_case_and_separators() {
        // Windows 语义:剥 verbatim、`/` 转 `\`、整条 lowercase。
        assert_eq!(
            normalize_key_for_compare_with(Path::new(r"C:/Repo/Src"), true),
            PathBuf::from(r"c:\repo\src")
        );
        assert_eq!(
            normalize_key_for_compare_with(Path::new(r"\\?\C:\Repo\Src"), true),
            PathBuf::from(r"c:\repo\src")
        );
        assert_eq!(
            normalize_key_for_compare_with(Path::new(r"\\?\UNC\Srv\Share\X"), true),
            PathBuf::from(r"\\srv\share\x")
        );
    }

    #[test]
    fn windows_containment_is_case_insensitive() {
        let roots = vec![PathBuf::from(r"C:\Repo")];
        assert!(contained_in_any_with(
            Path::new(r"c:\repo\src\lib.rs"),
            &roots,
            true
        ));
        assert!(contained_in_any_with(Path::new(r"C:\Repo"), &roots, true));
        // 正斜杠与 verbatim 前缀不应妨碍包含判定。
        assert!(contained_in_any_with(
            Path::new(r"c:/repo/src/lib.rs"),
            &roots,
            true
        ));
        assert!(contained_in_any_with(
            Path::new(r"\\?\C:\Repo\src\lib.rs"),
            &roots,
            true
        ));
        // 组件边界:同前缀但是兄弟目录,必须拒绝。
        assert!(!contained_in_any_with(
            Path::new(r"C:\Repository\lib.rs"),
            &roots,
            true
        ));
        assert!(!contained_in_any_with(
            Path::new(r"D:\Repo\lib.rs"),
            &roots,
            true
        ));
    }

    #[test]
    fn unix_containment_stays_case_sensitive() {
        let roots = vec![PathBuf::from("/tmp/Repo")];
        assert!(contained_in_any_with(
            Path::new("/tmp/Repo/src/lib.rs"),
            &roots,
            false
        ));
        assert!(!contained_in_any_with(
            Path::new("/tmp/repo/src/lib.rs"),
            &roots,
            false
        ));
    }

    #[test]
    fn canonicalize_roots_dedupes_case_insensitively_on_windows() {
        // 不存在的路径会回退原样保留,因此不依赖真实文件系统大小写。
        let roots = vec![
            PathBuf::from(r"C:\Repo"),
            PathBuf::from(r"c:\repo"),
            PathBuf::from(r"C:/REPO/"),
            PathBuf::from(r"D:\Other"),
        ];
        let out = canonicalize_roots_with(&roots, true);
        assert_eq!(
            out,
            vec![PathBuf::from(r"C:\Repo"), PathBuf::from(r"D:\Other")],
            "大小写/分隔符不同的同一路径必须去重,且保留首次出现的写法"
        );
    }

    #[test]
    fn canonicalize_roots_keeps_case_variants_on_unix() {
        let roots = vec![PathBuf::from("/tmp/Repo"), PathBuf::from("/tmp/repo")];
        let out = canonicalize_roots_with(&roots, false);
        assert_eq!(out.len(), 2, "Unix 大小写不同是不同目录: {out:?}");
    }
}
