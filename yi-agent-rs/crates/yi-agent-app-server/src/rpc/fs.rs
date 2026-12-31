//! `fs/*` 域的 RPC 处理函数。
//!
//! 桌面端在**远端槽位**下添加项目目录时，不能弹本机文件对话框（那台机器的路径
//! 在本机根本不存在），于是改由远端 `app-server` 枚举它自己看得见的目录
//! （`fs/listDir`），并在用户选中的目录下新建空项目目录（`fs/createDir`）。
//! 两者都能触及宿主机任意路径，因此臂内要求 `Scope::Admin` 门禁（桌面端 stdio
//! 拥有 `Admin`，手机端配对 token 为 `Observe` 时被拒绝）。
//!
//! 与其他域同构：臂内在域内应答后回主循环下一轮，`_` 交回 `serve()` 的原始
//! dispatch。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::protocol::{RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};

/// 把请求里的 `path` 解析成用于枚举的绝对路径。
///
/// - 缺省 / 空串 / 字面 `~` → `home`（home 未知时报错，而不是悄悄退回 `/`）。
/// - `~/x` → `home/x`。
/// - 其余必须已是绝对路径：相对路径在任何工作目录下都含义不明，直接拒绝比猜
///   一个「看起来对」的目录更好。
fn resolve_target_path(raw: Option<&str>, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed == "~" {
        return home
            .map(Path::to_path_buf)
            .ok_or_else(|| "cannot determine home directory".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let base = home.ok_or_else(|| "cannot determine home directory".to_string())?;
        return Ok(base.join(rest));
    }
    let p = PathBuf::from(trimmed);
    if !p.is_absolute() {
        return Err(format!(
            "path `{trimmed}` must be absolute or start with `~`"
        ));
    }
    Ok(p)
}

/// 列举一个目录并拼成 `fs/listDir` 的响应体。
///
/// `home` 显式传入而非在这里读环境：单测要能指向隔离的 tempdir，而不是开发者
/// 真实的家目录。
pub(crate) fn list_dir_entries(
    raw_path: Option<&str>,
    include_hidden: bool,
    home: Option<&Path>,
) -> Result<Value, String> {
    let target = resolve_target_path(raw_path, home)?;
    // 先 canonicalize 再判目录：`file_type()` 对符号链接报的是 link 本身，
    // 而用户点进来时想看到的永远是链接指向的东西。
    let canonical = std::fs::canonicalize(&target)
        .map_err(|e| format!("cannot access `{}`: {e}", target.display()))?;
    if !canonical.is_dir() {
        return Err(format!("`{}` is not a directory", canonical.display()));
    }
    let rd = std::fs::read_dir(&canonical)
        .map_err(|e| format!("cannot read `{}`: {e}", canonical.display()))?;

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir() || (ft.is_symlink() && path.is_dir()))
            .unwrap_or(false);
        let item = json!({
            "name": name,
            "path": path.to_string_lossy(),
            "isDir": is_dir,
        });
        if is_dir {
            dirs.push((name.to_lowercase(), item));
        } else {
            files.push((name.to_lowercase(), item));
        }
    }
    // 目录优先、各自按名称（不区分大小写）排序：文件浏览器里「先找目录」是
    // 唯一符合直觉的顺序，混排会让用户在几十个文件里翻不到子目录。
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let entries: Vec<Value> = dirs.into_iter().chain(files).map(|(_, v)| v).collect();
    let parent = canonical.parent().map(|p| p.to_string_lossy().into_owned());
    Ok(json!({
        "path": canonical.to_string_lossy(),
        "parent": parent,
        "entries": entries,
    }))
}

/// 在指定父目录下新建一个空目录并返回 `fs/listDir` 同形的条目元数据。
///
/// - `name` trim 后必须是非空单段名：拒绝 `.`、`..` 与路径分隔符/NUL，避免
///   借名字越级创建。
/// - `parent` 经 `resolve_target_path` 解析并 `canonicalize`，必须已存在且为目录。
/// - 用 `create_dir` 而非 `create_dir_all`：父目录不存在时直接报错，不悄悄
///   越级创建。
pub(crate) fn create_dir_entry(
    raw_parent: Option<&str>,
    raw_name: &str,
    home: Option<&Path>,
) -> Result<Value, String> {
    let name = raw_name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("invalid directory name `{raw_name}`"));
    }
    let parent_path = resolve_target_path(raw_parent, home)?;
    let canonical_parent = std::fs::canonicalize(&parent_path)
        .map_err(|e| format!("cannot access `{}`: {e}", parent_path.display()))?;
    if !canonical_parent.is_dir() {
        return Err(format!(
            "`{}` is not a directory",
            canonical_parent.display()
        ));
    }
    let target = canonical_parent.join(name);
    if target.exists() {
        return Err(format!("`{}` already exists", target.display()));
    }
    std::fs::create_dir(&target)
        .map_err(|e| format!("cannot create `{}`: {e}", target.display()))?;
    Ok(json!({
        "name": name,
        "path": target.to_string_lossy(),
        "isDir": true,
    }))
}

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答，主循环回到下一轮」；
/// [`Flow::Unknown`] 表示方法不在本域内，交回 `serve()` 的原始 dispatch。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "fs/listDir" => {
            // 只读不等于无害：这能把整台机器的目录树枚举给调用方，比 `workspace/*`
            // 这类「只看已登记项目」的只读方法暴露面大得多。桌面（stdio）永远是
            // `Admin`，所以提到 `Admin` 不挡正常使用，却挡住配对设备（默认
            // `Control`）在局域网/中继上按路径扫本机文件系统。
            if !state
                .require_scope(&id, crate::protocol::Scope::Admin)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let raw_path = req.params.get("path").and_then(Value::as_str);
            let include_hidden = req
                .params
                .get("includeHidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // 本进程自己的 `$HOME`：远端槽位里这就是那台服务器的家目录。
            let home = crate::server::home_dir();
            // 目录枚举是纯阻塞 I/O（canonicalize + read_dir + 逐条 stat），大目录
            // 或慢盘会占住主循环。参数先拷成 owned 再搬进阻塞线程。
            let raw_path = raw_path.map(str::to_string);
            let listed = tokio::task::spawn_blocking(move || {
                list_dir_entries(raw_path.as_deref(), include_hidden, Some(home.as_path()))
            })
            .await;
            let result = match listed {
                Ok(result) => result,
                Err(join_err) => Err(join_err.to_string()),
            };
            state
                .respond(
                    id,
                    result.map_err(crate::protocol::RpcError::invalid_params),
                )
                .await?;
        }
        "fs/createDir" => {
            // 与 `fs/listDir` 同口径：写文件系统并暴露任意路径，要求 `Admin`。
            if !state
                .require_scope(&id, crate::protocol::Scope::Admin)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let raw_parent = req
                .params
                .get("parent")
                .and_then(Value::as_str)
                .map(str::to_string);
            let raw_name = match req.params.get("name").and_then(Value::as_str) {
                Some(n) => n.to_string(),
                None => {
                    state
                        .respond(
                            id,
                            Err(crate::protocol::RpcError::invalid_params("missing `name`")),
                        )
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            let home = crate::server::home_dir();
            let created = tokio::task::spawn_blocking(move || {
                create_dir_entry(raw_parent.as_deref(), &raw_name, Some(home.as_path()))
            })
            .await;
            let result = match created {
                Ok(res) => res,
                Err(join_err) => Err(join_err.to_string()),
            };
            state
                .respond(
                    id,
                    result.map_err(crate::protocol::RpcError::invalid_params),
                )
                .await?;
        }
        // 域内兜底：本模块只实现上面列出的方法。
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 每次测试一个全新的顶层目录，用完尽力清理。
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yi-agent-fs-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(value: &Value) -> Vec<String> {
        value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn empty_path_lists_the_given_home() {
        let home = scratch();
        fs::create_dir_all(home.join("projects")).unwrap();
        fs::write(home.join("notes.txt"), b"x").unwrap();

        let value = list_dir_entries(None, false, Some(&home)).unwrap();
        // `path` 是 canonical 后的家目录（macOS 上 /var → /private/var）。
        assert_eq!(
            value["path"].as_str().unwrap(),
            fs::canonicalize(&home).unwrap().to_string_lossy()
        );
        assert_eq!(names(&value), vec!["projects", "notes.txt"]);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn empty_string_and_tilde_both_mean_home() {
        let home = scratch();
        fs::create_dir_all(home.join("a")).unwrap();

        for raw in [Some(""), Some("   "), Some("~")] {
            let value = list_dir_entries(raw, false, Some(&home)).unwrap();
            assert_eq!(names(&value), vec!["a"], "raw={raw:?}");
        }

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn tilde_prefix_is_expanded_against_home() {
        let home = scratch();
        fs::create_dir_all(home.join("sub").join("inner")).unwrap();

        let value = list_dir_entries(Some("~/sub"), false, Some(&home)).unwrap();
        assert_eq!(
            value["path"].as_str().unwrap(),
            fs::canonicalize(home.join("sub"))
                .unwrap()
                .to_string_lossy()
        );
        assert_eq!(names(&value), vec!["inner"]);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn home_is_required_when_path_is_relative_or_tilde() {
        // 既没有 home、路径又不是绝对 → 报错，而不是悄悄列 `/`。
        assert!(list_dir_entries(None, false, None).is_err());
        assert!(list_dir_entries(Some("~/x"), false, None).is_err());
        assert!(resolve_target_path(Some("relative/dir"), None).is_err());
    }

    #[test]
    fn hidden_entries_are_filtered_unless_requested() {
        let home = scratch();
        fs::create_dir_all(home.join(".cache")).unwrap();
        fs::write(home.join(".env"), b"x").unwrap();
        fs::create_dir_all(home.join("visible")).unwrap();

        let hidden = names(&list_dir_entries(None, false, Some(&home)).unwrap());
        assert_eq!(hidden, vec!["visible"]);

        let shown = names(&list_dir_entries(None, true, Some(&home)).unwrap());
        assert_eq!(shown, vec![".cache", "visible", ".env"]);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn directories_sort_before_files_case_insensitively() {
        let home = scratch();
        for dir in ["zeta", "Alpha", "beta"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        for file in ["delta.txt", "Charlie.md"] {
            fs::write(home.join(file), b"x").unwrap();
        }

        // 目录按小写名排在前：Alpha, beta, zeta；随后文件：Charlie.md, delta.txt。
        let value = list_dir_entries(None, false, Some(&home)).unwrap();
        assert_eq!(
            names(&value),
            vec!["Alpha", "beta", "zeta", "Charlie.md", "delta.txt"]
        );
        let is_dirs: Vec<bool> = value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["isDir"].as_bool().unwrap())
            .collect();
        assert_eq!(is_dirs, vec![true, true, true, false, false]);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn parent_is_reported_and_root_has_none() {
        let home = scratch();
        fs::create_dir_all(home.join("sub")).unwrap();

        let sub =
            list_dir_entries(Some(home.join("sub").to_str().unwrap()), false, Some(&home)).unwrap();
        assert_eq!(
            sub["parent"].as_str().unwrap(),
            fs::canonicalize(&home).unwrap().to_string_lossy()
        );

        let root = list_dir_entries(Some("/"), false, Some(&home)).unwrap();
        assert!(root["parent"].is_null(), "{root}");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn nonexistent_path_errors() {
        let home = scratch();
        let missing = home.join("nope");
        let error =
            list_dir_entries(Some(missing.to_str().unwrap()), false, Some(&home)).unwrap_err();
        assert!(error.contains("cannot access"), "{error}");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn a_file_path_errors_because_it_is_not_a_directory() {
        let home = scratch();
        let file = home.join("a-file");
        fs::write(&file, b"x").unwrap();

        let error = list_dir_entries(Some(file.to_str().unwrap()), false, Some(&home)).unwrap_err();
        assert!(error.contains("is not a directory"), "{error}");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn create_dir_entry_creates_child_and_returns_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let res = create_dir_entry(
            Some(tmp.path().to_str().unwrap()),
            "new-project",
            Some(tmp.path()),
        )
        .expect("create_dir_entry should succeed");
        assert_eq!(res["name"], "new-project");
        assert_eq!(res["isDir"], true);
        let created = PathBuf::from(res["path"].as_str().unwrap());
        assert!(created.is_dir());
    }

    #[test]
    fn create_dir_entry_rejects_invalid_names_and_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_str().unwrap();
        for bad in ["", "   ", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(
                create_dir_entry(Some(parent), bad, Some(tmp.path())).is_err(),
                "expected `{bad:?}` to be rejected"
            );
        }
        std::fs::create_dir(tmp.path().join("exists")).unwrap();
        let dup = create_dir_entry(Some(parent), "exists", Some(tmp.path()));
        assert!(dup.is_err());
    }
}
