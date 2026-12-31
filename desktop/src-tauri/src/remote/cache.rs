//! 本机下载缓存的位置派生。
//!
//! 全是纯字符串/路径拼接，没有 IO——所以能穷举测试。实际写盘在 `fetch.rs`
//! （本机下载）与 `install.rs`（远端解压，经 ssh）。
//!
//! v2 去掉「按项目派生远端路径」的两组函数：远端位置现在固定为
//! `$HOME/.yi-agent/bin/<version>/yi-agent`，由 `argv::remote_binary_expr`
//! 一处给出。

use std::path::{Path, PathBuf};

/// 本机缓存。**放在 `instance_home` 下**，跨 App 重装存活。
pub fn cache_path(home: &Path, version: &str, target: &str) -> PathBuf {
    home.join("remote-cache")
        .join(version)
        .join(format!("yi-agent-{target}.tar.gz"))
}

/// 删掉除 `keep_version` 之外的缓存目录，返回被删的路径。
///
/// 没有清理逻辑时缓存会无限增长（每次升级多十几 MB）。只删
/// `remote-cache/` 下**看起来像版本号**的目录（首字符是数字），避免误删用户
/// 自己放进来的东西。
pub fn prune(home: &Path, keep_version: &str) -> std::io::Result<Vec<PathBuf>> {
    let root = home.join("remote-cache");
    let mut removed = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || name == keep_version || !name.starts_with(|c: char| c.is_ascii_digit())
        {
            continue;
        }
        std::fs::remove_dir_all(&path)?;
        removed.push(path);
    }
    Ok(removed)
}

/// 保留 `keep_version` 以及最多 `keep_count - 1` 个最近修改的旧版本目录，
/// 删除其余「像版本号」的目录，返回被删路径。
///
/// 与 `prune` 的区别：`prune` 只留当前版本；这里允许保留上一版，离线回退或
/// 重复安装时不用重新下载。非版本目录（首字符不是数字）一律不动。
pub fn prune_keeping_recent(
    home: &Path,
    keep_version: &str,
    keep_count: usize,
) -> std::io::Result<Vec<PathBuf>> {
    let root = home.join("remote-cache");
    let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || name == keep_version || !name.starts_with(|c: char| c.is_ascii_digit())
        {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        candidates.push((path, modified));
    }
    // 新→旧；mtime 相同时按路径名兜底，保证确定性。
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let keep_others = keep_count.saturating_sub(1);
    let mut removed = Vec::new();
    for (path, _) in candidates.into_iter().skip(keep_others) {
        std::fs::remove_dir_all(&path)?;
        removed.push(path);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_lives_under_the_instance_home() {
        assert_eq!(
            cache_path(
                Path::new("/Users/y/.yi-agent"),
                "0.1.19",
                "x86_64-unknown-linux-gnu"
            ),
            PathBuf::from(
                "/Users/y/.yi-agent/remote-cache/0.1.19/yi-agent-x86_64-unknown-linux-gnu.tar.gz"
            )
        );
    }

    #[test]
    fn different_versions_do_not_collide() {
        let a = cache_path(Path::new("/h"), "0.1.18", "t");
        let b = cache_path(Path::new("/h"), "0.1.19", "t");
        assert_ne!(a, b);
    }

    #[test]
    fn prune_keeps_the_requested_version_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        for version in ["0.1.18", "0.1.19"] {
            let path = cache_path(home, version, "t");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        }

        let removed = prune(home, "0.1.19").unwrap();

        assert_eq!(removed.len(), 1, "{removed:?}");
        assert!(cache_path(home, "0.1.19", "t").exists());
        assert!(!cache_path(home, "0.1.18", "t").exists());
    }

    #[test]
    fn prune_on_a_missing_cache_dir_is_a_noop() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(prune(dir.path(), "0.1.19").unwrap().is_empty());
    }

    #[test]
    fn prune_keeping_recent_keeps_current_and_one_previous_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let versions = ["0.1.17", "0.1.18", "0.1.19"];
        for version in versions {
            let path = cache_path(home, version, "t");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        }
        let set_mtime = |version: &str, secs: u64| {
            let dir_path = home.join("remote-cache").join(version);
            let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            std::fs::File::open(&dir_path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        // 当前版本的 mtime 反而最老：保留「当前版本」必须按名字，而不是按时间。
        set_mtime("0.1.19", 1_000_000);
        set_mtime("0.1.18", 3_000_000);
        set_mtime("0.1.17", 2_000_000);

        let notes = home.join("remote-cache").join("notes");
        std::fs::create_dir_all(&notes).unwrap();

        let removed = prune_keeping_recent(home, "0.1.19", 2).unwrap();

        assert_eq!(
            removed,
            vec![home.join("remote-cache").join("0.1.17")],
            "{removed:?}"
        );
        assert!(cache_path(home, "0.1.19", "t").exists(), "current kept");
        assert!(cache_path(home, "0.1.18", "t").exists(), "recent kept");
        assert!(!cache_path(home, "0.1.17", "t").exists(), "oldest removed");
        assert!(notes.exists(), "a non-version directory must survive");
    }

    #[test]
    fn prune_keeping_recent_on_a_missing_cache_dir_is_a_noop() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(prune_keeping_recent(dir.path(), "0.1.19", 2)
            .unwrap()
            .is_empty());
    }

    /// 只删「像版本号」的目录：用户可能把别的东西放进 remote-cache。
    #[test]
    fn prune_leaves_directories_that_do_not_look_like_versions() {
        let dir = tempfile::TempDir::new().unwrap();
        let keep = dir.path().join("remote-cache").join("notes");
        std::fs::create_dir_all(&keep).unwrap();

        let removed = prune(dir.path(), "0.1.19").unwrap();

        assert!(removed.is_empty(), "{removed:?}");
        assert!(keep.exists(), "a non-version directory must survive");
    }
}
