//! 生成构建标识：release / dev / nogit。
//!
//! `Cargo.toml` 的版本永远是下一个正式版的干净号；是否发布由 git 状态判定，
//! 不写进版本字段——发布流水线要求 tag 与 Cargo 版本严格相等。

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let repo_root = Path::new(&manifest_dir).join("../..");

    // 只监听**确实存在**的路径。cargo 把不存在的 rerun-if-changed 路径当作
    // 「永远变化」，于是 build script 每次重跑——行为看着对，实际是巧合。
    //
    // 监听目标的选择：
    // - `refs/tags/`：创建/删除 tag 会改这个目录，而这正是 release/dev 的
    //   判定依据。不监听它，打了 tag 也不会重建，`--version` 继续报 `-dev`。
    // - `HEAD`：切分支/提交会改它。
    // - `index`：暂存区变化会影响 dirty 标记。
    //
    // worktree 里 `.git` 是一个文件而非目录（内容是 `gitdir: <path>`），所以
    // 这里用 `git rev-parse --git-dir` 取真实位置，而不是硬拼 `repo_root/.git`。
    // worktree 有两套 git dir：HEAD/index 在 per-worktree 的 `.git/worktrees/<n>/`，
    // 而 refs（含 tags）在共享的 common dir。取错一个就会监听不存在的路径。
    let per_worktree =
        git(&repo_root, &["rev-parse", "--absolute-git-dir"]).map(std::path::PathBuf::from);
    let common = git(
        &repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(std::path::PathBuf::from);
    let mut watched: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = common.as_deref() {
        watched.push(dir.join("refs").join("tags"));
    }
    if let Some(dir) = per_worktree.as_deref() {
        watched.push(dir.join("HEAD"));
        watched.push(dir.join("index"));
    }
    let mut declared = false;
    for path in &watched {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
            declared = true;
        }
    }
    if !declared {
        // 没有可监听的 git 信息（如从打包源码构建）：退回「每次重跑」，
        // 宁可多跑一次也不要给出过期版本号。
        println!("cargo:rerun-if-changed=build.rs");
        println!("cargo:warning=no git metadata found; version is derived without it");
    }

    // 发布流水线可显式指定，避免浅克隆下误判。
    println!("cargo:rerun-if-env-changed=YI_AGENT_BUILD_KIND");
    // `Cargo.toml` 的版本号在发布 bump 时会变，必须监听。
    println!(
        "cargo:rerun-if-changed={}",
        Path::new(&manifest_dir).join("Cargo.toml").display()
    );

    let cargo_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let forced = std::env::var("YI_AGENT_BUILD_KIND")
        .ok()
        .filter(|v| !v.is_empty());

    let (version, kind) = match forced.as_deref() {
        Some("release") => (cargo_version, "release"),
        Some(other) => panic!("YI_AGENT_BUILD_KIND must be `release`, got `{other}`"),
        None => {
            let tag = git(&repo_root, &["describe", "--tags", "--exact-match"]);
            match tag {
                Some(tag) if tag == format!("v{cargo_version}") => {
                    (cargo_version.clone(), "release")
                }
                _ => {
                    let sha = git(&repo_root, &["rev-parse", "--short", "HEAD"]);
                    match sha {
                        Some(sha) => {
                            let dirty = git(
                                &repo_root,
                                &["status", "--porcelain", "--untracked-files=no"],
                            )
                            .filter(|s| !s.trim().is_empty())
                            .map(|_| "-dirty")
                            .unwrap_or("");
                            (format!("{cargo_version}-dev+{sha}{dirty}"), "dev")
                        }
                        None => (format!("{cargo_version}+nogit"), "nogit"),
                    }
                }
            }
        }
    };

    println!("cargo:rustc-env=YI_AGENT_VERSION={version}");
    println!("cargo:rustc-env=YI_AGENT_BUILD_KIND={kind}");

    embed_web_ui();
}

/// `embed-web-ui`：把 `desktop/dist` 的前端产物生成一张 `include_bytes!`
/// 映射表到 `OUT_DIR/embedded_web_ui.rs`，供 `web::assets::AssetSource::Embedded`
/// 使用。默认不启用；未启用时这里什么也不做。
///
/// 目录缺失时**不 panic**，而是生成一个 `get` 恒返回 `None` 的桩并打
/// `cargo:warning`。原因：CI 与 `just ci` 用 `--all-features` 跑 clippy/测试，
/// 干净 checkout 上没有 `desktop/dist`；在这里 panic 会让纯 Rust 门禁强依赖
/// 前端产物（与 spec §2.3「默认关闭，避免 pure Rust 开发与 just ci 强依赖
/// desktop/dist 存在」直接冲突）。运行时 `resolve_asset_source` 会检测到
/// 内嵌资源缺失并给出 `cd desktop && npm run build` 的清晰指引。
fn embed_web_ui() {
    if std::env::var_os("CARGO_FEATURE_EMBED_WEB_UI").is_none() {
        return;
    }
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist = manifest_dir.join("../../../desktop/dist");
    let out_path = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("embedded_web_ui.rs");

    // 监听环境变量开关：切换 strict 模式必须重跑 build script。
    println!("cargo:rerun-if-env-changed=YI_EMBED_WEB_UI_STRICT");
    // 无论目录当前是否存在都监听它：不存在时 cargo 会把它当作「总是变化」，
    // 于是用户先 `npm run build` 之后下一次构建会自动重写映射表，而不是
    // 复用之前生成的空桩。
    println!("cargo:rerun-if-changed=../../../desktop/dist");
    // 目录 mtime 在目录内文件内容被覆盖时不一定会变，显式监听入口与资源目录
    // 才能可靠触发重编译；下面的逐文件 emit 再补上内容级追踪。
    println!("cargo:rerun-if-changed=../../../desktop/dist/index.html");
    println!("cargo:rerun-if-changed=../../../desktop/dist/assets");

    if !dist.is_dir() || !dist.join("index.html").is_file() {
        // 发布构建必须内嵌真实 Web UI，不能静默发空桩：只有显式设置
        // `YI_EMBED_WEB_UI_STRICT=1` 的发布流水线（justfile build-target 与
        // release.yml Windows 步骤）会走 panic 路径；`just ci` / 纯 Rust 开发
        // 未设置该变量，仍保持 warning + 空桩以免强依赖 desktop/dist。
        if std::env::var("YI_EMBED_WEB_UI_STRICT")
            .ok()
            .is_some_and(|v| !v.is_empty())
        {
            panic!(
                "embed-web-ui: {} or its index.html is missing, but YI_EMBED_WEB_UI_STRICT is set; \
                 run `cd desktop && npm run build` before the release build",
                dist.display()
            );
        }
        println!(
            "cargo:warning=embed-web-ui: {} or its index.html is missing; run `cd desktop && npm run build` first (embedded Web UI unavailable in this build)",
            dist.display()
        );
        std::fs::write(
            &out_path,
            "// @generated by build.rs: desktop/dist missing.\npub fn get(_path: &str) -> Option<&'static [u8]> {\n    None\n}\n",
        )
        .expect("write embedded_web_ui.rs stub");
        return;
    }

    let mut files: Vec<String> = Vec::new();
    collect_dist_files(&dist, &dist, &mut files);
    files.sort();
    // 逐文件监听：覆盖 `dist/index.html` 被覆盖写（内容变化但目录 mtime 不变）
    // 以及任意哈希资源内容被替换的场景。
    for rel in &files {
        println!(
            "cargo:rerun-if-changed={}",
            dist.join(rel).to_string_lossy()
        );
    }

    let mut source = String::from(
        "// @generated by build.rs from desktop/dist; do not edit.\npub fn get(path: &str) -> Option<&'static [u8]> {\n    match path {\n",
    );
    for rel in &files {
        let abs = dist.join(rel);
        let abs = abs
            .to_str()
            .expect("desktop/dist path must be valid UTF-8 for include_bytes!");
        source.push_str(&format!(
            "        {:?} => Some(include_bytes!({:?})),\n",
            rel, abs
        ));
    }
    source.push_str("        _ => None,\n    }\n}\n");
    std::fs::write(&out_path, source).expect("write embedded_web_ui.rs");
}

fn collect_dist_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_dist_files(root, &path, out);
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // 灵动岛页面刻意不打包进浏览器 Web UI；sourcemap 对单二进制发布无意义。
        if name == "island.html" || name.ends_with(".map") {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(root) {
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push(rel);
        }
    }
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}
