//! 看板面板的宿主侧支撑。
//!
//! 两件事：把看板自述的监督清单部署到项目里（让既有 supervisor 管起进程），
//! 以及经通用的 `plugin.query` 通道读一次看板数据。
//!
//! 这里**不认识**看板的数据形状：`board/list` 的应答原样转交给桌面。宿主一旦
//! 解析卡片字段，就等于把看板业务复制一份进宿主，下次看板改字段宿主得跟着改。

// Task 3/4 才会把这两个入口接到 RPC / 开关上；在此之前它们是活代码但没有调用方。
// 接线完成后删掉这一行（连同 `mod kanban_rpc;` 上的 `mod` 可见性调整一起收尾）。
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// 清单名。与看板二进制的 `MANIFEST_NAME`、`switch_key` 是同一套约定。
const MANIFEST_NAME: &str = "superpowers-kanban";
/// 开关名。只在开发版可能为真，闸门在 `yi-agent-flags::store`。
const SWITCH_KEY: &str = "superpowers_kanban";

/// 部署结果。`AlreadyCurrent` 让调用方不必关心「写没写」，只需知道可用了。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ManifestOutcome {
    Deployed { path: PathBuf },
    AlreadyCurrent { path: PathBuf },
}

/// 在 `PATH` 上找一个可执行文件，返回绝对路径。
///
/// 抽出来是为了测试能用一个必然不存在的名字验证「找不到就是找不到」，
/// 而不必去伪造整个 `PATH`。
fn resolve_named_binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// 解析当前构建的看板二进制。
///
/// 优先用与本进程**同目录**的那份：`cargo build` 把 workspace 所有 bin 放在
/// 同一个 `target/<profile>/` 里，所以 app-server 旁边就是 `superpowers-kanban`。
/// 这条优先于 `PATH`，因为用户机器上的 `PATH` 可能指向一个旧版本（插件平台
/// 时代装到 `~/.cargo/bin` 的那种），那会让「改了代码却没生效」变成常态。
pub(crate) fn resolve_kanban_binary() -> Option<PathBuf> {
    const NAME: &str = "superpowers-kanban";

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(NAME);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    resolve_named_binary(NAME)
}

/// 构造清单。抽成纯函数，测试能直接比对字段而不写盘。
fn manifest_json(kanban_bin: &Path) -> Value {
    json!({
        "name": MANIFEST_NAME,
        "command": kanban_bin.to_string_lossy(),
        "args": [
            "run",
            "--runtime-dir", "{runtime_dir}",
            "--state-dir", "{state_dir}",
            "--project-root", "{workdir}"
        ],
        "switch_key": SWITCH_KEY,
        "stop_when_disabled": true,
        "session_driver": true,
        "restart_backoff_ms": 1000,
        "restart_backoff_max_ms": 30000,
        "query_socket": "{state_dir}/superpowers-kanban.sock"
    })
}

/// 确保 `<workdir>/.yi-agent/supervisors/superpowers-kanban.json` 存在且指向
/// `kanban_bin`。已一致则不动文件。
///
/// `command` 必须是绝对路径：supervisor 用 daemon 的 `PATH` 拉子进程，
/// 而构建产物在哪个 `target/` 下与那个 `PATH` 不保证一致。
pub(crate) fn ensure_supervisor_manifest(
    workdir: &Path,
    kanban_bin: &Path,
) -> Result<ManifestOutcome, String> {
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir);
    let dir = layout.manifests_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let path = dir.join(format!("{MANIFEST_NAME}.json"));

    let wanted = serde_json::to_string_pretty(&manifest_json(kanban_bin))
        .map_err(|error| format!("cannot encode the manifest: {error}"))?;

    if let Ok(existing) = std::fs::read_to_string(&path)
        && existing.trim() == wanted.trim()
    {
        return Ok(ManifestOutcome::AlreadyCurrent { path });
    }

    std::fs::write(&path, format!("{wanted}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(ManifestOutcome::Deployed { path })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 清单缺席时必须写出来，且能被既有加载器读回。
    #[test]
    fn a_missing_manifest_is_deployed_and_loadable() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");

        let outcome = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a missing manifest must be deployed, got {outcome:?}");
        };

        let loaded = yi_agent_supervisors::manifest::load_manifests(path.parent().unwrap());
        let manifest = loaded
            .iter()
            .find(|m| m.name == "superpowers-kanban")
            .expect("the deployed manifest must be loadable by name");
        assert_eq!(manifest.switch_key, "superpowers_kanban");
        assert!(manifest.stop_when_disabled);
        assert!(manifest.session_driver);
        assert_eq!(
            manifest.command, "/opt/kanban/superpowers-kanban",
            "the command must be the absolute path it was given, never a bare name"
        );
    }

    /// 内容已一致时不再重写，避免每次开开关都动文件。
    #[test]
    fn a_current_manifest_is_left_alone() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        let first = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = first else {
            panic!("first call must deploy");
        };
        let before = std::fs::read_to_string(&path).unwrap();

        let second = ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        assert!(
            matches!(second, ManifestOutcome::AlreadyCurrent { .. }),
            "an unchanged manifest must not be rewritten, got {second:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    /// 二进制找不到时必须返回 None，而不是编一个路径让 supervisor 反复重启失败。
    #[test]
    fn a_missing_binary_resolves_to_none() {
        assert!(
            resolve_named_binary("yi-agent-kanban-must-not-exist-9f3a").is_none(),
            "an absent binary must resolve to None"
        );
    }

    /// 找得到就返回绝对路径。
    #[test]
    fn an_existing_binary_resolves_to_an_absolute_path() {
        let found = resolve_named_binary("sh").expect("`sh` is on PATH in any test env");
        assert!(
            found.is_absolute(),
            "got a relative path: {}",
            found.display()
        );
    }

    /// 二进制换路径（重建后 target 变了）必须重写清单，否则会一直跑旧产物。
    #[test]
    fn a_changed_binary_path_rewrites_the_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        ensure_supervisor_manifest(workdir.path(), Path::new("/old/bin")).unwrap();

        let outcome = ensure_supervisor_manifest(workdir.path(), Path::new("/new/bin")).unwrap();

        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a different command must redeploy, got {outcome:?}");
        };
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("/new/bin"),
            "manifest still points at the old binary: {text}"
        );
    }
}
