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
///
/// `windows = true` 时对 canonicalize 的结果剥掉 `\\?\` verbatim 前缀，
/// 从源头保证 `roots[0]`（主根）不是 `\\?\` 路径——否则 `primary.join(path)`
/// 会产出一个拆不开 verbatim 段、且 Win32 不转换 `/` 的路径。
pub(crate) fn canonicalize_roots_with(roots: &[PathBuf], windows: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(roots.len());
    let mut seen: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        let mut canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        if windows {
            canonical = yi_agent_paths::strip_verbatim_prefix(&canonical);
        }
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

/// Canonicalize `path` for containment checks, falling back to lexical
/// normalization (`.`/`..` collapsed) when `canonicalize` fails (the path was
/// deleted mid-scan, or sits under an unreadable ancestor).
///
/// 目的是让「词法上看起来在根内、实际解析到根外」的路径（如 `root/../outside`）
/// 被按真实位置判定，同时消除「根与命中路径一侧走了符号链接、另一侧没走」导致的
/// 误判（macOS 的 `/var` → `/private/var`）。
pub(crate) fn canonicalize_for_containment(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| lexical_normalize(path))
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
        roots.iter().any(|root| candidate.starts_with(root))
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
fn lexical_contained_in_any_with(normalized: &Path, roots: &[PathBuf], windows: bool) -> bool {
    let mut suffix: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = normalized;
    loop {
        if let Ok(canonical) = cursor.canonicalize() {
            let resolved = suffix
                .iter()
                .rev()
                .fold(canonical, |acc, component| acc.join(component));
            return contained_in_any_with(&resolved, roots, windows);
        }
        match (cursor.file_name(), cursor.parent()) {
            (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                suffix.push(name);
                cursor = parent;
            }
            // 连根都没有可 canonicalize 的祖先（或尾部是特殊组件）：退回纯词法比较。
            _ => return contained_in_any_with(normalized, roots, windows),
        }
    }
}

/// Windows 路径形态分类（纯函数，跨平台可测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsPathKind {
    /// `C:\foo`、`C:/foo`、`\\server\share\a` 或 `\\?\C:\foo`。
    Absolute,
    /// `D:foo`、`D:` —— 依赖进程隐式"每盘 cwd"，必须拒绝。
    DriveRelative,
    /// `\Windows\System32`（单个 `\` 开头、不是 UNC `\\...`）—— 需要与主根盘符结合后再判定。
    RootRelative,
    /// `src/main.rs`、`src\main.rs` 等普通相对路径。
    Relative,
}

/// 按 Windows 规则给路径字符串分类。
///
/// 注意:对 `\\?\C:\foo` 这类 verbatim 路径,先剥前缀再分类,避免把 `\\?`
/// 误读成 UNC。`C:\foo` / `\\server\share\a` 归 `Absolute`,即"已带完整根、
/// 按原样解释后仍须过包含检查"的路径。
pub(crate) fn classify_windows_path(path: &str) -> WindowsPathKind {
    let classified = yi_agent_paths::strip_verbatim_prefix_str(path);
    let bytes = classified.as_bytes();
    // UNC `\\server\share` 的形式是两枚同类分隔符起头（Windows 也接受 `//server/share`），属绝对路径。
    if bytes.len() >= 2 && (bytes[0] == b'\\' || bytes[0] == b'/') && bytes[1] == bytes[0] {
        return WindowsPathKind::Absolute;
    }
    // 盘符:`<alpha>:` 且其后不是分隔符(或根本没有第三字节)→ 驱动相对 `D:foo`。
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 || (bytes[2] != b'/' && bytes[2] != b'\\') {
            return WindowsPathKind::DriveRelative;
        }
        return WindowsPathKind::Absolute;
    }
    // 单个 `\` 或单个 `/` 起头:根相对(如 `\Windows\System32`、`/Windows/System32`)。
    if bytes.first().is_some_and(|b| *b == b'\\' || *b == b'/') {
        return WindowsPathKind::RootRelative;
    }
    WindowsPathKind::Relative
}

/// 把 Windows 根相对路径（`\foo` 或 `/foo`）挂到主根的盘符/UNC 前缀上。
///
/// 直接在根相对路径前拼 `C:`（盘符）或 `\\server\share`（UNC）前缀，
/// 而不是 `primary.join(_)`——后者会在 `primary.last` 为盘符时丢失盘符上下文。
/// 前缀取不到时保留原路径:后续包含检查必然判其为逃逸。
fn join_windows_root_relative(primary: &Path, path: &str) -> PathBuf {
    let normalized = path.replace('/', "\\");
    let primary_str = yi_agent_paths::strip_verbatim_prefix_str(&primary.to_string_lossy());
    let bytes = primary_str.as_bytes();
    // UNC: `\\server\share\...` → 取前两段作为根。
    if bytes.len() >= 2 && bytes[0] == b'\\' && bytes[1] == b'\\' {
        let rest = &primary_str[2..];
        if let Some((server, tail)) = rest.split_once('\\')
            && let Some((share, _)) = tail.split_once('\\')
        {
            return PathBuf::from(format!(r"\\{server}\{share}{normalized}"));
        }
        return PathBuf::from(&normalized);
    }
    // 盘符: `C:\...` → 取 `C:` 前缀。
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return PathBuf::from(format!(r"{}{normalized}", &primary_str[..2]));
    }
    PathBuf::from(&normalized)
}

/// Expand leading `~` / `~/` (and `~\` on Windows) using `yi_agent_paths::os_home()`.
/// Does not expand `~user/...`. Expanded paths still go through full root containment
/// and symlink canonicalization checks.
// Task 3 wires this into glob/grep argument parsing; `allow` rather than `expect`
// so consuming it later needs no attribute cleanup.
#[allow(dead_code)]
pub(crate) fn expand_tilde(path: &str) -> String {
    let home = yi_agent_paths::os_home();
    expand_tilde_with(path, home.as_deref(), cfg!(windows))
}

pub(crate) fn expand_tilde_with(path: &str, home: Option<&Path>, windows: bool) -> String {
    let Some(home) = home else {
        return path.to_string();
    };
    let home_str = home.to_string_lossy();
    if path == "~" {
        return home_str.into_owned();
    }
    let rest = if let Some(r) = path.strip_prefix("~/") {
        Some(r)
    } else if windows {
        path.strip_prefix(r"~\")
    } else {
        None
    };
    let Some(rest) = rest else {
        return path.to_string();
    };
    if windows {
        let normalized_rest = rest.replace('/', "\\");
        let base = home_str.trim_end_matches(['\\', '/']);
        if normalized_rest.is_empty() {
            base.to_string()
        } else {
            format!("{base}\\{normalized_rest}")
        }
    } else {
        let base = home_str.trim_end_matches('/');
        if rest.is_empty() {
            base.to_string()
        } else {
            format!("{base}/{rest}")
        }
    }
}

/// 针对 `windows` 语义构造候选绝对路径（拼主根 / 拒绝驱动相对 / 挂根相对）。
///
/// 抽成纯逻辑以便跨平台测试:macOS 上 `Path::new("C:\\x").is_absolute()` 为
/// `false`、`components()` 也不按 `\` 切,只有显式走字符串规则才能测到 Windows 行为。
pub(crate) fn build_candidate(
    primary: &Path,
    path: &str,
    windows: bool,
) -> Result<PathBuf, ToolsError> {
    let expanded = expand_tilde_with(path, yi_agent_paths::os_home().as_deref(), windows);
    let path = expanded.as_str();
    if !windows {
        return Ok(if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            primary.join(path)
        });
    }
    match classify_windows_path(path) {
        WindowsPathKind::DriveRelative => Err(ToolsError::PathEscapesRoot(PathBuf::from(path))),
        WindowsPathKind::Absolute => Ok(yi_agent_paths::strip_verbatim_prefix(Path::new(path))),
        WindowsPathKind::RootRelative => Ok(join_windows_root_relative(primary, path)),
        WindowsPathKind::Relative => {
            // `primary.join("sub/file.txt")` 在 Windows 上会把 `/` 原样带进路径,
            // 部分 Win32 调用不转换混合分隔符,统一先归一为 `\`。
            // 用字符串拼接而非 `Path::join`:`join` 会用**宿主**分隔符,
            // 在非 Windows 主机上测试时插入 `/`、行为与 Windows 不一致。
            Ok(join_windows_relative(primary, path))
        }
    }
}

/// 把 Windows 相对路径拼到主根之后（统一 `\` 分隔符，不走 `Path::join`）。
fn join_windows_relative(primary: &Path, path: &str) -> PathBuf {
    let normalized = path.replace('/', "\\");
    let primary_str = yi_agent_paths::strip_verbatim_prefix_str(&primary.to_string_lossy());
    if primary_str.is_empty() {
        return PathBuf::from(normalized);
    }
    if primary_str.ends_with('\\') {
        PathBuf::from(format!("{primary_str}{normalized}"))
    } else {
        PathBuf::from(format!("{primary_str}\\{normalized}"))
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
    resolve_and_check_roots_with(roots, path, cfg!(windows))
}

/// 平台参数化版 [`resolve_and_check_roots`]（`windows` 可显式注入以便跨平台测试）。
pub(crate) fn resolve_and_check_roots_with(
    roots: &[PathBuf],
    path: &str,
    windows: bool,
) -> Result<PathBuf, ToolsError> {
    let roots = canonicalize_roots_with(roots, windows);
    let primary = roots
        .first()
        .cloned()
        .ok_or_else(|| ToolsError::PathEscapesRoot(PathBuf::from(path)))?;

    let candidate = build_candidate(&primary, path, windows)?;

    // For paths that don't exist yet, canonicalize the parent.
    let (parent, file_name) = match candidate.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => (parent, candidate.file_name()),
        _ => {
            // Root path bypass: candidate.parent() is None or empty
            // (e.g. path == "/" or an unexistent drive root like "Z:\").
            // Canonicalize and verify containment; if it cannot be canonicalized
            // (missing drive/UNC root), fall back to lexical containment so a
            // nonexistent root can never slip through as `Ok`.
            if let Ok(full_canonical) = candidate.canonicalize() {
                if !contained_in_any_with(&full_canonical, &roots, windows) {
                    return Err(ToolsError::PathEscapesRoot(candidate));
                }
                return Ok(clean_returned(full_canonical, windows));
            }
            let normalized = lexical_normalize_with(&candidate, windows);
            if !contained_in_any_with(&normalized, &roots, windows) {
                return Err(ToolsError::PathEscapesRoot(candidate));
            }
            return Err(ToolsError::NotFound(candidate));
        }
    };

    let canonical_parent = match parent.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Parent doesn't exist. Before returning NotFound, check lexically
            // whether the path escapes root (catches `../` escapes even when
            // the resolved parent doesn't exist on disk).
            let normalized = lexical_normalize_with(&candidate, windows);
            if !contained_in_any_with(&normalized, &roots, windows) {
                return Err(ToolsError::PathEscapesRoot(candidate));
            }
            return Err(ToolsError::NotFound(candidate));
        }
        Err(e) => return Err(ToolsError::Io(e)),
    };

    if !contained_in_any_with(&canonical_parent, &roots, windows) {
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
        if !contained_in_any_with(&full_canonical, &roots, windows) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        return Ok(clean_returned(full_canonical, windows));
    }

    Ok(clean_returned(resolved, windows))
}

/// 返回值统一剥掉 `\\?\` 前缀（仅 `windows == true` 时），避免下游工具收到 verbatim 路径。
fn clean_returned(path: PathBuf, windows: bool) -> PathBuf {
    if windows {
        yi_agent_paths::strip_verbatim_prefix(&path)
    } else {
        path
    }
}

/// 多根版 [`resolve_for_write_roots`]。
///
/// Like `resolve_and_check_roots` but allows the target path (and parent dirs)
/// to not exist yet. Used by WriteTool which creates parent directories as
/// needed. Security is enforced via lexical normalization: `../` escapes are
/// still rejected, and if the path *does* exist, symlink escapes are caught via
/// canonicalize.
pub fn resolve_for_write_roots(roots: &[PathBuf], path: &str) -> Result<PathBuf, ToolsError> {
    resolve_for_write_roots_with(roots, path, cfg!(windows))
}

/// 平台参数化版 [`resolve_for_write_roots`]（`windows` 可显式注入以便跨平台测试）。
pub(crate) fn resolve_for_write_roots_with(
    roots: &[PathBuf],
    path: &str,
    windows: bool,
) -> Result<PathBuf, ToolsError> {
    let roots = canonicalize_roots_with(roots, windows);
    let primary = roots
        .first()
        .cloned()
        .ok_or_else(|| ToolsError::PathEscapesRoot(PathBuf::from(path)))?;

    let candidate = build_candidate(&primary, path, windows)?;

    // If the full path already exists, canonicalize and verify containment.
    // This catches symlink escapes on the final component.
    if let Ok(full_canonical) = candidate.canonicalize() {
        if !contained_in_any_with(&full_canonical, &roots, windows) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        return Ok(clean_returned(full_canonical, windows));
    }

    // Path doesn't exist - try canonicalizing parent to catch symlink escapes
    // in intermediate directories (e.g., evil_dir -> /etc, then writing
    // evil_dir/passwd would escape via the symlinked parent).
    if let Some(parent) = candidate.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(canonical_parent) = parent.canonicalize()
    {
        if !contained_in_any_with(&canonical_parent, &roots, windows) {
            return Err(ToolsError::PathEscapesRoot(candidate));
        }
        // Parent exists and is inside a root - safe to write here
        let file_name = candidate.file_name().unwrap_or_default();
        return Ok(clean_returned(canonical_parent.join(file_name), windows));
    }

    // Parent doesn't exist either - use lexical normalization as last resort
    // to verify the path stays within the root set without touching the fs.
    // 词法兜底前先把"最深已存在祖先"的规范路径拼回来，避免 `/var` 这类系统级
    // 符号链接造成的词法前缀误判（详见 `lexical_contained_in_any`）。
    let normalized = lexical_normalize_with(&candidate, windows);
    if !lexical_contained_in_any_with(&normalized, &roots, windows) {
        return Err(ToolsError::PathEscapesRoot(candidate));
    }

    // 返回值与单根版有差异（brief 要求记录）：原单根 `resolve_for_write` 的最后一步是
    // `Ok(candidate)`（未归一化），多根版返回 `normalized`；多根版更严格——归一化后的路径
    // 仍须落在根集之内，因此这里的归一化不是放宽而是收紧。
    Ok(clean_returned(normalized, windows))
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
/// Delegates to [`yi_agent_paths::strip_verbatim_prefix`] (single source of
/// truth, also preserves device paths such as `\\?\Volume{...}`).
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    yi_agent_paths::strip_verbatim_prefix(path)
}

/// String form of [`strip_verbatim_prefix`].
pub fn strip_verbatim_prefix_str(path: &str) -> String {
    yi_agent_paths::strip_verbatim_prefix_str(path)
}

/// Lexically normalize a path by resolving `.` and `..` components
/// without touching the filesystem. Used as a fallback check when
/// `canonicalize()` fails because the path doesn't exist.
fn lexical_normalize(path: &Path) -> PathBuf {
    lexical_normalize_with(path, cfg!(windows))
}

/// 平台参数化版 [`lexical_normalize`]。
///
/// `windows = true` 时按**字符串**规则解析（剥 `\\?\`、`/` 转 `\`、保留盘符
/// `C:\` 或 UNC `\\server\share` 前缀后逐段折叠 `.` / `..`）——不能依赖
/// `Path::components()`：它在非 Windows 主机上不把 `\` 当分隔符、也不识别
/// 盘符/UNC，verbatim 前缀会把整条路径吞成一个普通组件，`..` 就永远折不上去，
/// 从而让 `\\?\C:\workspace\..\..\outside` 通过前缀包含判定。
pub fn lexical_normalize_with(path: &Path, windows: bool) -> PathBuf {
    if windows {
        return lexical_normalize_windows(path);
    }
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

/// Windows 字符串级词法规范化（见 [`lexical_normalize_with`]）。
fn lexical_normalize_windows(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = yi_agent_paths::strip_verbatim_prefix_str(&raw);
    let unified = stripped.replace('/', "\\");
    let (prefix, rest) = split_windows_prefix(&unified);

    let mut segments: Vec<&str> = Vec::new();
    for segment in rest.split('\\') {
        match segment {
            "" | "." => {}
            // 不允许弹出前缀（盘符 / UNC 根 / 根相对 `/`）；相对路径保留前导 `..`。
            ".." => match segments.last() {
                Some(last) if *last != ".." => {
                    segments.pop();
                }
                _ if prefix.is_empty() => segments.push(".."),
                _ => {}
            },
            other => segments.push(other),
        }
    }

    let joined = segments.join("\\");
    if prefix.is_empty() {
        return PathBuf::from(joined);
    }
    if joined.is_empty() {
        return PathBuf::from(prefix);
    }
    if prefix.ends_with('\\') {
        PathBuf::from(format!("{prefix}{joined}"))
    } else {
        PathBuf::from(format!("{prefix}\\{joined}"))
    }
}

/// 把 Windows 路径（已 `/` → `\`）切成 `(前缀, 余下部分)`。
///
/// 前缀可能是 `C:\`（盘符根）、`C:`（驱动相对，理论上不该走到这里）、
/// `\\server\share`（UNC 根）、`\`（根相对）或空（普通相对路径）。
fn split_windows_prefix(path: &str) -> (&str, &str) {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'\\' && bytes[1] == b'\\' {
        // UNC: `\\server\share\rest` → 前缀取 `\\server\share`。
        let body = &path[2..];
        let mut parts = body.splitn(3, '\\');
        let server = parts.next().unwrap_or("");
        if let Some(share) = parts.next() {
            let prefix_len = 2 + server.len() + 1 + share.len();
            if prefix_len <= path.len() {
                let prefix = &path[..prefix_len];
                let rest = path[prefix_len..].strip_prefix('\\').unwrap_or("");
                return (prefix, rest);
            }
        }
        return (path, "");
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() >= 3 && bytes[2] == b'\\' {
            return (&path[..3], &path[3..]);
        }
        return (&path[..2], &path[2..]);
    }
    if bytes.first() == Some(&b'\\') {
        return (&path[..1], &path[1..]);
    }
    ("", path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn single_root_resolution_matrix() {
        enum Op {
            Read,
            Write,
        }
        enum Expected {
            OkCanonical(&'static str),
            OkAnonymous,
            ErrNotFound,
        }
        struct Case {
            name: &'static str,
            op: Op,
            path: &'static str,
            expected: Expected,
        }
        let cases = [
            Case {
                name: "resolves_relative_path_inside_root",
                op: Op::Read,
                path: "file.txt",
                expected: Expected::OkCanonical("file.txt"),
            },
            Case {
                name: "resolves_nested_relative_path",
                op: Op::Read,
                path: "sub/file.txt",
                expected: Expected::OkCanonical("sub/file.txt"),
            },
            Case {
                name: "returns_not_found_for_missing_parent",
                op: Op::Read,
                path: "nonexistent/file.txt",
                expected: Expected::ErrNotFound,
            },
            Case {
                name: "resolve_for_write_allows_nonexistent_parent",
                op: Op::Write,
                path: "nonexistent/dir/file.txt",
                expected: Expected::OkAnonymous,
            },
        ];
        for case in cases {
            let tmp = TempDir::new().unwrap();
            fs::create_dir(tmp.path().join("sub")).unwrap();
            fs::write(tmp.path().join("file.txt"), "hi").unwrap();
            fs::write(tmp.path().join("sub/file.txt"), "hi").unwrap();
            let result = match case.op {
                Op::Read => resolve_and_check(tmp.path(), case.path),
                Op::Write => resolve_for_write(tmp.path(), case.path),
            };
            match case.expected {
                Expected::OkCanonical(rel) => assert_eq!(
                    result.unwrap(),
                    tmp.path().join(rel).canonicalize().unwrap(),
                    "{}",
                    case.name
                ),
                Expected::OkAnonymous => assert!(result.is_ok(), "{}: {result:?}", case.name),
                Expected::ErrNotFound => assert!(
                    matches!(result, Err(ToolsError::NotFound(_))),
                    "{}: {result:?}",
                    case.name
                ),
            }
        }
    }

    #[test]
    fn single_root_escape_matrix() {
        enum Op {
            Read,
            Write,
        }
        struct Case {
            name: &'static str,
            op: Op,
            path: &'static str,
        }
        let cases = [
            Case {
                name: "read_rejects_dotdot_escape",
                op: Op::Read,
                path: "sub/../../etc/passwd",
            },
            Case {
                name: "read_rejects_absolute_path_outside_root",
                op: Op::Read,
                path: "/etc/passwd",
            },
            Case {
                name: "write_rejects_dotdot_escape",
                op: Op::Write,
                path: "sub/../../etc/passwd",
            },
            Case {
                name: "write_rejects_absolute_outside_root",
                op: Op::Write,
                path: "/etc/passwd",
            },
        ];
        for case in cases {
            let tmp = TempDir::new().unwrap();
            fs::create_dir(tmp.path().join("sub")).unwrap();
            let result = match case.op {
                Op::Read => resolve_and_check(tmp.path(), case.path),
                Op::Write => resolve_for_write(tmp.path(), case.path),
            };
            assert!(
                matches!(result, Err(ToolsError::PathEscapesRoot(_))),
                "{}: {result:?}",
                case.name
            );
        }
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
    fn roots_resolution_matrix() {
        enum Case {
            RelativeToPrimary,
            AbsoluteInSecondary,
            RejectDotdotEscape,
            RejectAbsoluteOutside,
        }
        let cases = [
            (
                "roots_resolve_relative_against_primary",
                Case::RelativeToPrimary,
            ),
            (
                "roots_accept_absolute_path_inside_secondary",
                Case::AbsoluteInSecondary,
            ),
            (
                "roots_reject_dotdot_escape_out_of_all_roots",
                Case::RejectDotdotEscape,
            ),
            (
                "roots_reject_absolute_outside_all_roots",
                Case::RejectAbsoluteOutside,
            ),
        ];
        for (name, case) in cases {
            let a = TempDir::new().unwrap();
            let b = TempDir::new().unwrap();
            fs::write(a.path().join("file.txt"), "hi").unwrap();
            fs::write(b.path().join("sib.txt"), "hi").unwrap();
            let roots = canonicalize_roots(&[a.path().to_path_buf(), b.path().to_path_buf()]);
            match case {
                Case::RelativeToPrimary => {
                    let resolved = resolve_and_check_roots(&roots, "file.txt").unwrap();
                    assert_eq!(
                        resolved,
                        a.path().join("file.txt").canonicalize().unwrap(),
                        "{name}"
                    );
                }
                Case::AbsoluteInSecondary => {
                    let target = b.path().join("sib.txt").to_string_lossy().to_string();
                    let resolved = resolve_and_check_roots(&roots, &target).unwrap();
                    assert_eq!(
                        resolved,
                        b.path().join("sib.txt").canonicalize().unwrap(),
                        "{name}"
                    );
                }
                Case::RejectDotdotEscape => {
                    let result = resolve_and_check_roots(&roots, "../escape.txt");
                    assert!(
                        matches!(result, Err(ToolsError::PathEscapesRoot(_))),
                        "{name}: {result:?}"
                    );
                }
                Case::RejectAbsoluteOutside => {
                    let result = resolve_and_check_roots(&roots, "/etc/passwd");
                    assert!(
                        matches!(result, Err(ToolsError::PathEscapesRoot(_))),
                        "{name}: {result:?}"
                    );
                }
            }
        }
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
    fn empty_roots_are_an_error() {
        for (name, result) in [
            ("read", resolve_and_check_roots(&[], "file.txt").map(|_| ())),
            (
                "write",
                resolve_for_write_roots(&[], "file.txt").map(|_| ()),
            ),
        ] {
            assert!(result.is_err(), "{name}: {result:?}");
        }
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
    fn strip_verbatim_prefix_matrix() {
        let cases = [
            (
                "strip_verbatim_prefix_drive_path",
                r"\\?\C:\repo\file.rs",
                r"C:\repo\file.rs",
            ),
            (
                "strip_verbatim_prefix_unc_path",
                r"\\?\UNC\srv\share\repo",
                r"\\srv\share\repo",
            ),
            (
                "strip_verbatim_prefix_leaves_regular_paths_unchanged_unix",
                "/tmp/repo",
                "/tmp/repo",
            ),
            (
                "strip_verbatim_prefix_leaves_regular_paths_unchanged_drive",
                r"C:\repo",
                r"C:\repo",
            ),
        ];
        for (name, input, expected) in cases {
            assert_eq!(strip_verbatim_prefix_str(input), expected, "{name}");
        }
        let display_cases: [(&str, &str, &str); 2] = [
            (
                "display_path_strips_drive_verbatim_prefix",
                r"\\?\C:\foo",
                r"C:\foo",
            ),
            (
                "display_path_strips_unc_verbatim_prefix",
                r"\\?\UNC\srv\share\repo",
                r"\\srv\share\repo",
            ),
        ];
        for (name, input, expected) in display_cases {
            assert_eq!(display_path(Path::new(input)), expected, "{name}");
        }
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

    // ---- Windows 路径安全:verbatim / 盘符相对 / 根相对 / 混合斜杠 ----

    #[test]
    fn lexical_normalize_with_windows_matrix() {
        let cases = [
            (
                "collapses_parent_dir_on_verbatim",
                r"\\?\C:\workspace\..\..\outside\file.txt",
                r"C:\outside\file.txt",
            ),
            (
                "collapses_mixed_slashes_with_verbatim_prefix",
                r"\\?\C:\workspace\sub/file.txt",
                r"C:\workspace\sub\file.txt",
            ),
            ("preserves_drive_prefix", r"C:\foo\..\..\bar", r"C:\bar"),
            ("preserves_drive_root", r"C:\", r"C:\"),
            (
                "preserves_unc_prefix",
                r"\\server\share\a\..\..\b",
                r"\\server\share\b",
            ),
            (
                "preserves_root_relative_path",
                r"\Windows\System32",
                r"\Windows\System32",
            ),
            ("collapses_cur_dir", r"src/./main.rs", r"src\main.rs"),
            // 相对路径的前导 `..` 不得被静默吞掉。
            (
                "keeps_leading_dotdot",
                r"..\..\outside\file.txt",
                r"..\..\outside\file.txt",
            ),
            ("collapses_into_leading_dotdot", r"sub\..\..\x", r"..\x"),
        ];
        for (name, input, expected) in cases {
            assert_eq!(
                lexical_normalize_with(Path::new(input), true),
                PathBuf::from(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn contained_in_any_rejects_verbatim_parent_traversal() {
        let roots = vec![PathBuf::from(r"\\?\C:\workspace")];
        let normalized =
            lexical_normalize_with(Path::new(r"\\?\C:\workspace\..\..\outside\file.txt"), true);
        assert!(
            !contained_in_any_with(&normalized, &roots, true),
            "verbatim .. 逃逸必须被拒: {normalized:?}"
        );
        // 正例:同一根内、经混合斜杠与 verbatim 前缀的路径仍应判为在根内。
        let inside = lexical_normalize_with(Path::new(r"\\?\C:\workspace\sub/file.txt"), true);
        assert!(contained_in_any_with(&inside, &roots, true));
    }

    #[test]
    fn classify_windows_path_detects_drive_relative_and_root_relative() {
        assert_eq!(
            classify_windows_path("D:foo"),
            WindowsPathKind::DriveRelative
        );
        assert_eq!(classify_windows_path("D:"), WindowsPathKind::DriveRelative);
        assert_eq!(
            classify_windows_path(r"\Windows\System32"),
            WindowsPathKind::RootRelative
        );
        assert_eq!(
            classify_windows_path("/Windows/System32"),
            WindowsPathKind::RootRelative
        );
        assert_eq!(classify_windows_path(r"C:\foo"), WindowsPathKind::Absolute);
        assert_eq!(classify_windows_path("C:/foo"), WindowsPathKind::Absolute);
        assert_eq!(
            classify_windows_path(r"\\server\share\a"),
            WindowsPathKind::Absolute
        );
        assert_eq!(
            classify_windows_path("//server/share/a"),
            WindowsPathKind::Absolute
        );
        assert_eq!(
            classify_windows_path(r"\\?\C:\foo"),
            WindowsPathKind::Absolute
        );
        assert_eq!(
            classify_windows_path("src/main.rs"),
            WindowsPathKind::Relative
        );
        assert_eq!(
            classify_windows_path(r"src\main.rs"),
            WindowsPathKind::Relative
        );
    }

    #[test]
    fn resolve_and_check_roots_rejects_nonexistent_root_without_parent() {
        // `Z:\` 在 Windows 上 `parent()` 为 None 且 `canonicalize()` 失败;
        // 旧实现在该分支直接 `Ok(candidate)`,让不存在的盘符 / 不可达 UNC 根绕过包含检查。
        let roots = [PathBuf::from(r"C:\workspace")];
        let result = resolve_and_check_roots_with(&roots, r"Z:\", true);
        assert!(
            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
            "不存在的根路径必须被拒,实际:{result:?}"
        );
    }

    #[test]
    fn lexical_normalize_with_unix_keeps_unix_semantics() {
        assert_eq!(
            lexical_normalize_with(Path::new("/a/b/../c"), false),
            PathBuf::from("/a/c")
        );
        assert_eq!(
            lexical_normalize_with(Path::new("/.."), false),
            PathBuf::from("/")
        );
    }

    #[test]
    fn windows_candidate_matrix() {
        enum Case {
            Rejected,
            Accepted(&'static str, &'static str),
        }
        let cases = [
            (
                "rejects_drive_relative_paths",
                Case::Rejected,
                &["D:foo", "D:"][..],
            ),
            (
                "combines_root_relative_with_primary_drive",
                Case::Accepted(r"\Windows\System32", r"C:\Windows\System32"),
                &[][..],
            ),
            (
                "combines_root_relative_inside_primary",
                Case::Accepted(r"\workspace\src\main.rs", r"C:\workspace\src\main.rs"),
                &[][..],
            ),
            (
                "normalizes_forward_slashes_for_relative_paths",
                Case::Accepted("src/main.rs", r"C:\workspace\src\main.rs"),
                &[][..],
            ),
            (
                "absolute_verbatim_path_strips_prefix",
                Case::Accepted(r"\\?\C:\other\file.txt", r"C:\other\file.txt"),
                &[][..],
            ),
            (
                "absolute_drive_path_kept",
                Case::Accepted(r"C:\other\file.txt", r"C:\other\file.txt"),
                &[][..],
            ),
        ];
        for (name, case, rejected_paths) in cases {
            match case {
                Case::Rejected => {
                    for raw in rejected_paths {
                        let result = build_candidate(Path::new(r"C:\workspace"), raw, true);
                        assert!(
                            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
                            "{name}: {raw}: {result:?}"
                        );
                    }
                }
                Case::Accepted(input, expected) => {
                    let result = build_candidate(Path::new(r"C:\workspace"), input, true).unwrap();
                    assert_eq!(result, PathBuf::from(expected), "{name}");
                }
            }
        }
        let unix_cases = [
            ("/etc/passwd", "/etc/passwd"),
            ("src/main.rs", "/workspace/src/main.rs"),
        ];
        for (input, expected) in unix_cases {
            assert_eq!(
                build_candidate(Path::new("/workspace"), input, false).unwrap(),
                PathBuf::from(expected),
                "unix: {input}"
            );
        }
    }

    #[test]
    fn canonicalize_roots_strips_verbatim_prefix_on_windows() {
        // 使用极不可能存在的路径,保证 canonicalize 回退原样保留,测试不依赖宿主文件系统。
        let roots = vec![PathBuf::from(r"\\?\C:\YiAgentPathUtilTestNonexistent")];
        let out = canonicalize_roots_with(&roots, true);
        assert_eq!(
            out,
            vec![PathBuf::from(r"C:\YiAgentPathUtilTestNonexistent")],
            "主根不得携带 \\\\?\\ 前缀"
        );
    }

    #[test]
    fn resolve_and_check_roots_strips_verbatim_and_rejects_parent_escape_on_windows() {
        let roots = [PathBuf::from(r"\\?\C:\workspace")];
        let result =
            resolve_and_check_roots_with(&roots, r"\\?\C:\workspace\..\..\outside\file.txt", true);
        assert!(
            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
            "{result:?}"
        );
    }

    #[test]
    fn resolve_and_check_roots_windows_rejects_root_relative_escape() {
        let roots = [PathBuf::from(r"C:\workspace")];
        let result = resolve_and_check_roots_with(&roots, r"\Windows\System32", true);
        assert!(
            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
            "{result:?}"
        );
    }

    #[test]
    fn resolve_and_check_roots_windows_accepts_missing_file_inside_root() {
        // 词法上在根内、但尚不存在的文件仍报 NotFound(而非放行 Ok 或误报逃逸)。
        let roots = [PathBuf::from(r"C:\workspace")];
        let result = resolve_and_check_roots_with(&roots, "src/main.rs", true);
        assert!(matches!(result, Err(ToolsError::NotFound(_))), "{result:?}");
    }

    #[test]
    fn resolve_for_write_roots_windows_rejects_drive_relative() {
        let roots = [PathBuf::from(r"C:\workspace")];
        for raw in ["D:foo", "D:"] {
            let result = resolve_for_write_roots_with(&roots, raw, true);
            assert!(
                matches!(result, Err(ToolsError::PathEscapesRoot(_))),
                "{raw}: {result:?}"
            );
        }
    }

    #[test]
    fn resolve_for_write_roots_windows_rejects_dotdot_escape_with_forward_slashes() {
        let roots = [PathBuf::from(r"C:\workspace")];
        let result = resolve_for_write_roots_with(&roots, "sub/../../outside.txt", true);
        assert!(
            matches!(result, Err(ToolsError::PathEscapesRoot(_))),
            "{result:?}"
        );
    }

    #[test]
    fn resolve_for_write_roots_windows_accepts_relative_path_and_normalizes_slashes() {
        let roots = [PathBuf::from(r"C:\workspace")];
        let resolved = resolve_for_write_roots_with(&roots, "new/dir/file.txt", true).unwrap();
        assert_eq!(resolved, PathBuf::from(r"C:\workspace\new\dir\file.txt"));
    }

    #[test]
    fn expand_tilde_with_handles_posix_windows_and_non_home_cases() {
        let home = Path::new("/Users/alice");
        assert_eq!(expand_tilde_with("~", Some(home), false), "/Users/alice");
        assert_eq!(
            expand_tilde_with("~/.yi-agent/skills/a/ref.md", Some(home), false),
            "/Users/alice/.yi-agent/skills/a/ref.md"
        );
        assert_eq!(
            expand_tilde_with("~bob/file.txt", Some(home), false),
            "~bob/file.txt"
        );
        assert_eq!(
            expand_tilde_with("~/.yi-agent/skills", None, false),
            "~/.yi-agent/skills"
        );
        let win_home = Path::new(r"C:\Users\alice");
        assert_eq!(
            expand_tilde_with(r"~\.yi-agent\skills", Some(win_home), true),
            r"C:\Users\alice\.yi-agent\skills"
        );
        assert_eq!(
            expand_tilde_with("~/.yi-agent/skills", Some(win_home), true),
            r"C:\Users\alice\.yi-agent\skills"
        );
    }
}
