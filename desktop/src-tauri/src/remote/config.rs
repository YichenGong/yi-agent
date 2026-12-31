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

use std::io;
use std::path::Path;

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

/// 原子写。跨进程锁覆盖整个读-改-写窗口，落盘走共享的 `fs_atomic`。
pub fn save(path: &Path, config: &RemoteConfig) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("json.lock");
    let _lock = crate::fs_atomic::acquire_exclusive_lock(&lock_path)?;

    let body = serde_json::to_string_pretty(config).map_err(io::Error::other)?;
    crate::fs_atomic::write_file_atomic(path, body.as_bytes())
}

/// 合并一条已校验的服务器配置：同 `id` 已存在时更新该条，`workspaces` 永远
/// 沿用磁盘上的既有列表（编辑表单的 payload 不参与它）；host 与 port 未变且
/// 新 payload 未显式覆盖 `remote_arch` 时，保留已探测到的架构。新 `id` 追加。
pub fn upsert_server(cfg: &mut RemoteConfig, mut validated: RemoteServer) -> RemoteServer {
    match cfg
        .servers
        .iter()
        .position(|existing| existing.id == validated.id)
    {
        Some(index) => {
            let existing = &cfg.servers[index];
            if validated.remote_arch.is_none()
                && existing.host == validated.host
                && existing.port == validated.port
            {
                validated.remote_arch = existing.remote_arch.clone();
            }
            validated.workspaces = existing.workspaces.clone();
            cfg.servers[index] = validated.clone();
        }
        None => cfg.servers.push(validated.clone()),
    }
    validated
}

/// 远端工作区路径必须是规范化的绝对路径：只读账本、不碰磁盘，但相对路径在
/// 远端没有唯一含义，NUL 则会污染 JSON/命令行。
fn normalize_workspace_path(raw_path: &str) -> Result<String, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') || trimmed.contains('\0') {
        return Err(format!(
            "workspace path `{raw_path}` must be an absolute path without NUL"
        ));
    }
    Ok(trimmed.to_string())
}

fn server_mut<'a>(
    cfg: &'a mut RemoteConfig,
    server_id: &str,
) -> Result<&'a mut RemoteServer, String> {
    cfg.servers
        .iter_mut()
        .find(|server| server.id == server_id)
        .ok_or_else(|| format!("unknown remote server `{server_id}`"))
}

/// 给一台服务器登记一个远端工作区目录。去重后插到队首（最近添加在前）。
pub fn add_workspace(
    cfg: &mut RemoteConfig,
    server_id: &str,
    raw_path: &str,
) -> Result<(), String> {
    let path = normalize_workspace_path(raw_path)?;
    let server = server_mut(cfg, server_id)?;
    server.workspaces.retain(|existing| existing != &path);
    server.workspaces.insert(0, path);
    Ok(())
}

/// 从一台服务器名下移除一个远端工作区目录（幂等；不删远端磁盘目录）。
pub fn remove_workspace(
    cfg: &mut RemoteConfig,
    server_id: &str,
    raw_path: &str,
) -> Result<(), String> {
    let path = normalize_workspace_path(raw_path)?;
    let server = server_mut(cfg, server_id)?;
    server.workspaces.retain(|existing| existing != &path);
    Ok(())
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
            workspaces: Vec::new(),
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
                    workspaces: Vec::new(),
                }],
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("null"), "{text}");
        assert!(!text.contains("port"), "{text}");
        assert!(!text.contains("workspaces"), "{text}");
    }

    /// 旧 v2 文件没有 `workspaces` 字段：必须反序列化为空列表，而不是报错。
    #[test]
    fn v2_without_workspaces_field_loads_as_empty_vec() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::write(
            &path,
            r#"{"version":2,"servers":[{"id":"gpu","label":"GPU","host":"u@h"}]}"#,
        )
        .unwrap();
        let cfg = load(&path);
        assert_eq!(cfg.servers.len(), 1);
        assert!(cfg.servers[0].workspaces.is_empty());
    }

    #[test]
    fn add_and_remove_server_workspace_dedupes_and_is_idempotent() {
        let mut cfg = RemoteConfig {
            version: CONFIG_VERSION,
            servers: vec![server("gpu")],
        };
        add_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
        add_workspace(&mut cfg, "gpu", "/home/u/b").unwrap();
        add_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
        assert_eq!(cfg.servers[0].workspaces, vec!["/home/u/a", "/home/u/b"]);
        assert!(add_workspace(&mut cfg, "gpu", "relative/path").is_err());
        assert!(add_workspace(&mut cfg, "gpu", "   ").is_err());
        assert!(add_workspace(&mut cfg, "gpu", "/home/u/a\0b").is_err());
        assert!(add_workspace(&mut cfg, "missing", "/home/u/a").is_err());
        remove_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
        remove_workspace(&mut cfg, "gpu", "/home/u/a").unwrap();
        assert_eq!(cfg.servers[0].workspaces, vec!["/home/u/b"]);
        assert!(remove_workspace(&mut cfg, "missing", "/home/u/b").is_err());
    }

    /// 编辑同一台服务器时：已添加的远端工作区不能被空 `workspaces` 覆盖清空；
    /// host/port 未变且未显式带 `remote_arch` 时，缓存架构也要保留。
    #[test]
    fn upsert_server_preserves_workspaces_and_cached_arch() {
        let mut cfg = RemoteConfig {
            version: CONFIG_VERSION,
            servers: vec![RemoteServer {
                workspaces: vec!["/home/u/a".into()],
                ..server("gpu")
            }],
        };

        let mut edited = server("gpu");
        edited.label = "renamed".into();
        edited.remote_arch = None;
        edited.workspaces = Vec::new();
        let merged = upsert_server(&mut cfg, edited);

        assert_eq!(merged.workspaces, vec!["/home/u/a"]);
        assert_eq!(
            merged.remote_arch.as_deref(),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(cfg.servers[0].label, "renamed");
        assert_eq!(cfg.servers[0].workspaces, vec!["/home/u/a"]);

        // 换了 host：缓存架构不再适用，但已添加的工作区仍保留。
        let mut moved = server("gpu");
        moved.host = "dev@other".into();
        moved.remote_arch = None;
        moved.workspaces = Vec::new();
        let merged = upsert_server(&mut cfg, moved);
        assert_eq!(merged.remote_arch, None);
        assert_eq!(merged.workspaces, vec!["/home/u/a"]);

        // 新 id：原样追加。
        let added = upsert_server(&mut cfg, server("gpu-2"));
        assert_eq!(added.workspaces, Vec::<String>::new());
        assert_eq!(cfg.servers.len(), 2);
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
