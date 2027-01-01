//! 生成构建标识（`dev` / `release`），供运行期写进 `yi-agent-flags`。
//!
//! **为什么桌面壳需要自己算一遍**：`yi-agent-flags` 的 `build_kind()` 默认
//! 返回 `"release"`，必须由进程在 `main` 里显式 `set_build_info` 注入。
//! `yi-agent` 二进制由它自己的 build script 注入，而 Tauri 壳是另一个包，
//! 不注入就等于**任何开关都恒为关**——包括在 `tauri dev` 里。
//!
//! 判定规则：
//! - `YI_AGENT_BUILD_KIND` 显式指定时优先（打包实验版
//!   `YI_AGENT_BUILD_KIND=dev npx tauri build`）。
//! - 否则按 cargo profile：`debug` → `dev`，其余 → `release`。
//!   这里刻意不用 git tag 判定：Tauri 壳的版本号来自 `tauri.conf.json`，
//!   与 workspace 的 tag 无强绑定，按 tag 猜只会让结果更难解释。

use std::path::Path;

/// 应用自定义命令的 ACL 清单。
///
/// **为什么必须有它。** Tauri 只在三种情况下对自定义命令做 ACL 检查：命令是
/// `plugin:` 命令、应用声明了 app manifest、或来源不是 local。本仓库原先没有
/// `permissions/`，`has_app_acl_manifest` 恒为 false，于是 `rpc`、`set_relay_url`
/// 等命令**完全不经过 ACL**。
///
/// 声明 manifest 后，自定义命令默认不被任何窗口允许，必须在 capability 里逐个
/// 列出。新增 `bridge::*` 命令时必须同步加到
/// 这里和 `capabilities/default.json`，否则主窗口会调不动它。
/// Every command `invoke_handler` exposes must be listed here: declaring an app ACL
/// manifest makes every custom command denied by default, so a missing entry is not
/// a cosmetic omission -- the window gets `not allowed by ACL` at the first call.
///
/// Keep this list a flat array of string literals: the capability test parses it
/// naively and a comment between entries would silently drop the one that follows.
const APP_COMMANDS: &[&str] = &[
    "rpc",
    "rpc_respond",
    "set_relay_url",
    "restart_sidecar",
    "kill_remote_slots",
    "remote_connect",
    "remote_disconnect",
    "remote_stop_server",
    "remote_status",
    "remote_enabled",
    "remote_list",
    "remote_upsert",
    "remote_remove",
    "remote_workspace_add",
    "remote_workspace_remove",
    "remote_trust_host",
    "island_report",
    "island_open_thread",
    "island_resize",
    "island_state",
    "island_screen_info",
    "island_set_enabled",
    "prepare_for_update",
];

fn main() {
    let mut attributes = tauri_build::Attributes::new();
    attributes = attributes.app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS));
    tauri_build::try_build(attributes).expect("failed to run tauri-build");

    println!("cargo:rerun-if-env-changed=YI_AGENT_BUILD_KIND");

    let forced = std::env::var("YI_AGENT_BUILD_KIND")
        .ok()
        .filter(|value| !value.is_empty());
    let kind = match forced.as_deref() {
        Some("dev") => "dev",
        Some("release") => "release",
        Some(other) => panic!("YI_AGENT_BUILD_KIND must be `dev` or `release`, got `{other}`"),
        None if std::env::var("PROFILE").as_deref() == Ok("debug") => "dev",
        None => "release",
    };
    println!("cargo:rustc-env=YI_AGENT_BUILD_KIND={kind}");

    // 版本号与 `tauri.conf.json` 同源：CI 会断言两边相等。
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    println!("cargo:rustc-env=YI_AGENT_WRAPPER_VERSION={version}");

    // dev 桌面端要锁定「编译它的那个 clean commit」：远端通道用它拼出
    // `0.1.31-dev+<sha>`，本地交叉编译前也用它校验仓库 HEAD 是否一致。
    // release 构建一律写空串，二进制里不留开发者机器路径。
    if kind == "dev" {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let repo_root = Path::new(&manifest_dir).join("../..");
        if let Some(git_dir) = git_output(&repo_root, &["rev-parse", "--absolute-git-dir"]) {
            for rel in ["HEAD", "index"] {
                let p = Path::new(&git_dir).join(rel);
                if p.exists() {
                    println!("cargo:rerun-if-changed={}", p.display());
                }
            }
        }
        let sha = git_output(&repo_root, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
        let dirty = git_output(
            &repo_root,
            &["status", "--porcelain", "--untracked-files=no"],
        )
        .is_some_and(|s| !s.trim().is_empty());
        let canonical_root = std::fs::canonicalize(&repo_root)
            .unwrap_or(repo_root)
            .to_string_lossy()
            .into_owned();
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_SHA={sha}");
        println!(
            "cargo:rustc-env=YI_AGENT_DEV_GIT_DIRTY={}",
            if dirty { "1" } else { "0" }
        );
        println!("cargo:rustc-env=YI_AGENT_DEV_REPO_ROOT={canonical_root}");
    } else {
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_SHA=");
        println!("cargo:rustc-env=YI_AGENT_DEV_GIT_DIRTY=0");
        println!("cargo:rustc-env=YI_AGENT_DEV_REPO_ROOT=");
    }

    println!(
        "cargo:rerun-if-changed={}",
        Path::new("tauri.conf.json").display()
    );

    // `tauri.conf.json` 的 `version` 是发版版本的唯一真源；Cargo.toml 的
    // `CARGO_PKG_VERSION` 必须逐字相等，否则 updater 里写入的版本与安装包
    // 自报版本会漂移（曾出现 0.1.0 vs 0.1.26）。这里不走 serde（build 脚本
    // 不引额外依赖），只抓第一个顶层 `"version"` 字面量即可。
    let tauri_conf = std::fs::read_to_string("tauri.conf.json").expect("read tauri.conf.json");
    let conf_version = tauri_conf
        .split('"')
        .skip_while(|part| *part != "version")
        .nth(2)
        .unwrap_or_default()
        .trim()
        .to_string();
    assert!(
        !conf_version.is_empty(),
        "tauri.conf.json must declare a top-level version"
    );
    println!("cargo:rustc-env=YI_AGENT_TAURI_CONF_VERSION={conf_version}");
    if conf_version != version {
        panic!(
            "version drift: Cargo.toml is {version} but tauri.conf.json is {conf_version}; \
             align them (release scripts rewrite both)"
        );
    }
}

/// 在 `repo_root` 下跑一条 git 命令并取 stdout（失败或空输出一律 `None`）。
fn git_output(repo_root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
