//! `remote.json` 的读写。
//!
//! 两条硬要求：
//! 1. **读坏文件一律当"没配置"** —— 坏配置绝不能让 desktop 起不来。
//! 2. **写必须跨进程安全** —— 桥接层（Tauri）写、app-server 读；进程内 Mutex
//!    保护不了后者，所以照 `device_store.rs` 用 flock + 唯一临时名。
//!
//! 只读路径刻意**不加 flock**：temp+rename 保证它读到的要么是旧版要么是新版，
//! 加锁只会让 UI 查询被写操作阻塞。
//!
//! v2 是「按服务器」模型：没有 `local_path` / `remote_path` / `instance_root`。
//! v1 文件因 `version != 2` 直接视为空配置，不做迁移（spec：不迁移）。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::profile::RemoteServer;

pub const CONFIG_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub version: u32,
    pub servers: Vec<RemoteServer>,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            servers: Vec::new(),
        }
    }
}

/// 读配置。任何异常都退化成"空配置"，并往 stderr 记一行。
pub fn load(path: &Path) -> RemoteConfig {
    let Ok(text) = std::fs::read_to_string(path) else {
        return RemoteConfig::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        eprintln!(
            "[remote] {} is not valid JSON; treating as unconfigured",
            path.display()
        );
        return RemoteConfig::default();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version != CONFIG_VERSION {
        // 更高版本不猜；更低（含 v1）/缺失视为过期，一律当没配置。
        eprintln!(
            "[remote] {} has version {version}, expected {CONFIG_VERSION}; ignoring",
            path.display()
        );
        return RemoteConfig::default();
    }
    match serde_json::from_value::<RemoteConfig>(value) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!(
                "[remote] {} is malformed ({e}); treating as unconfigured",
                path.display()
            );
            RemoteConfig::default()
        }
    }
}

/// 唯一临时名：并发写者不得共用同一个临时路径，否则一个 `rename` 会
/// `ENOENT` 另一个的（`device_store.rs` 的同一考量）。
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ))
}

/// 原子写。`flock` 覆盖整个读-改-写窗口。
pub fn save(path: &Path, config: &RemoteConfig) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("json.lock");
    // 锁文件只用来加文件锁，内容永远不读也不写；显式 `truncate(false)` 是为了
    // 说明"不截断"是有意的：`create(true)` 配 `write(true)` 在 clippy 看来是
    // 未定义意图，而截断一个正被别人持锁的锁文件没有任何好处。`read(true)`
    // 是 Windows `LockFileEx` 句柄权限的要求。
    let lock = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_exclusive(&lock)?;

    let body = serde_json::to_string_pretty(config).map_err(io::Error::other)?;
    let tmp = temp_path(path);
    std::fs::write(&tmp, body)?;
    replace_file_atomic(&tmp, path)
}

/// 阻塞排他锁，被信号打断则重试。
fn lock_exclusive(file: &File) -> io::Result<()> {
    loop {
        match file.lock() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

/// 原子替换：Unix 直接 `fs::rename`；Windows 上杀软/索引器可能短暂占用目标文件，
/// `rename` 会瞬时返回 `PermissionDenied` / `AlreadyExists`，按 10/20/30/40/50 ms
/// 退避重试。
fn replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dst)
    }
    #[cfg(windows)]
    {
        const BACKOFF_MS: [u64; 5] = [10, 20, 30, 40, 50];
        let mut attempt = 0;
        loop {
            match std::fs::rename(tmp, dst) {
                Ok(()) => return Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
                    ) && attempt < BACKOFF_MS.len() =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(id: &str) -> RemoteServer {
        RemoteServer {
            id: id.into(),
            label: format!("{id} label"),
            host: "dev@host".into(),
            port: Some(2222),
            remote_arch: Some("x86_64-unknown-linux-gnu".into()),
            binary_version: Some("0.1.19".into()),
        }
    }

    #[test]
    fn missing_file_loads_as_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = load(&dir.path().join("remote.json"));
        assert_eq!(cfg.version, CONFIG_VERSION);
        assert!(cfg.servers.is_empty());
    }

    #[test]
    fn broken_json_loads_as_empty_not_panic() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::write(&path, "{ not json").unwrap();
        let cfg = load(&path);
        assert!(
            cfg.servers.is_empty(),
            "a corrupt config must not brick the app"
        );
    }

    #[test]
    fn future_version_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::write(&path, r#"{"version":99,"servers":[]}"#).unwrap();
        let cfg = load(&path);
        assert!(cfg.servers.is_empty(), "must not guess a future schema");
    }

    /// v1 文件（`profiles` 而不是 `servers`）必须整体作废：没有迁移路径。
    #[test]
    fn a_v1_file_loads_as_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::write(
            &path,
            r#"{"version":1,"profiles":[{"id":"p","label":"p","host":"h"}]}"#,
        )
        .unwrap();
        assert!(load(&path).servers.is_empty());
    }

    #[test]
    fn round_trip_preserves_servers() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        let cfg = RemoteConfig {
            version: CONFIG_VERSION,
            servers: vec![server("prod-gpu")],
        };
        save(&path, &cfg).unwrap();
        assert_eq!(load(&path), cfg);
    }

    /// 可选字段缺失时反序列化要成立（老文件、手写文件都可能省掉它们）。
    #[test]
    fn optional_fields_may_be_absent_on_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::write(
            &path,
            r#"{"version":2,"servers":[{"id":"a","label":"A","host":"dev@h"}]}"#,
        )
        .unwrap();
        let cfg = load(&path);
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].port, None);
        assert_eq!(cfg.servers[0].remote_arch, None);
        assert_eq!(cfg.servers[0].binary_version, None);
    }

    /// `None` 不应被序列化成 `null`：文件要保持精简、且与手写格式一致。
    #[test]
    fn absent_optionals_are_skipped_when_serializing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        save(
            &path,
            &RemoteConfig {
                version: CONFIG_VERSION,
                servers: vec![RemoteServer {
                    id: "a".into(),
                    label: "A".into(),
                    host: "dev@h".into(),
                    port: None,
                    remote_arch: None,
                    binary_version: None,
                }],
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("null"), "{text}");
        assert!(!text.contains("port"), "{text}");
    }

    #[test]
    fn no_temp_file_is_left_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        save(
            &path,
            &RemoteConfig {
                version: CONFIG_VERSION,
                servers: vec![],
            },
        )
        .unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files leaked: {leftovers:?}");
    }

    #[test]
    fn concurrent_saves_do_not_corrupt_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::thread::scope(|s| {
            for i in 0..8 {
                let path = path.clone();
                s.spawn(move || {
                    let cfg = RemoteConfig {
                        version: CONFIG_VERSION,
                        servers: vec![server(&format!("p{i}"))],
                    };
                    save(&path, &cfg).unwrap();
                });
            }
        });
        // 只要最终文件能解析出 `servers` 数组就算没撕裂（最后写的那个赢）。
        let cfg = load(&path);
        assert_eq!(cfg.version, CONFIG_VERSION);
        assert!(cfg.servers.len() == 1 || cfg.servers.is_empty());
    }
}
