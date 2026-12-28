//! `yi-agent web`：单端口同源托管浏览器 Web UI 静态资源与 `/ws` JSON-RPC 服务。
//!
//! 静态资源来自 `--dist <dir>` 或编译期 `embed-web-ui` 内嵌产物（见 [`assets`]）；
//! 后端传输复用 `yi-agent-app-server` 的 ws 主循环（`serve_ws`），
//! 启动时按监听地址铸造一次性配对码：回环地址铸 `Scope::Admin`（与桌面 App 同权），
//! 非回环地址铸 `Scope::Control` 并打印安全警告。

pub mod assets;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use yi_agent_app_server::ws::{WsFrontendOptions, WsServerConfig, serve_ws};
use yi_agent_app_server::{device_store, pairing::PairingState, protocol::Scope, workspace_index};

use crate::config::{self, Cli};

/// `yi-agent web` 的启动参数（来自 CLI 子命令）。
#[derive(Debug, Clone)]
pub struct WebServeOptions {
    pub host: String,
    pub port: u16,
    pub dist: Option<PathBuf>,
    pub open: bool,
}

/// 监听地址对应的启动配对码权限级：回环 → `Admin`，非回环 → `Control`。
pub fn scope_for_addr(addr: SocketAddr) -> Scope {
    if addr.ip().is_loopback() {
        Scope::Admin
    } else {
        Scope::Control
    }
}

/// 启动浏览器 Web UI 服务器。
///
/// `source` 先于端口绑定解析，失败立即返回（不占端口）；随后绑定、组装与
/// `run_app_server` 同一套运行时依赖（`WorkspaceIndex` / 共享设备表的
/// `PairingState` / `RuntimeConfig` + `RuntimeSettingsBinding`）、铸造配对码、
/// 打印横幅，最后交给 `serve_ws` 挂静态资源 fallback。
pub async fn serve(cli: Cli, opts: WebServeOptions) -> Result<()> {
    let source = assets::resolve_asset_source(opts.dist.clone())?;

    let (cfg, binding) = config::load_lenient_with_binding(&cli)?;

    let listener = tokio::net::TcpListener::bind((opts.host.as_str(), opts.port))
        .await
        .with_context(|| format!("failed to bind {}:{}", opts.host, opts.port))?;
    let local_addr = listener.local_addr()?;

    let workspaces = std::sync::Arc::new(workspace_index::WorkspaceIndex::new(
        workspace_index::default_path(),
    ));
    register_explicit_workdir(&workspaces, cli.workdir.as_deref());
    // 与桌面/既有 ws 入口共享 `~/.yi-agent/devices.json`。
    let pairing = std::sync::Arc::new(PairingState::new(device_store::DeviceStore::new(
        device_store::default_path(),
    )));

    let scope = scope_for_addr(local_addr);
    let pair_code = pairing.create_code_with_scope(scope);

    let port = local_addr.port();
    let (pair_url, plain_url, local_pair_url) = banner_urls(&opts.host, port, &pair_code.code);
    let lines = banner_lines(
        &opts.host,
        &pair_url,
        &plain_url,
        local_pair_url.as_deref(),
        scope,
    );
    for line in &lines {
        println!("{line}");
    }

    if opts.open {
        open_browser_best_effort(open_target_url(&pair_url, local_pair_url.as_deref()).to_string());
    }

    serve_ws(
        listener,
        cfg,
        workspaces,
        pairing,
        WsServerConfig {
            binding: Some(binding),
            options: WsFrontendOptions {
                require_same_origin: true,
            },
            fallback: Some(assets::static_router(source)),
        },
    )
    .await
}

/// 命令行显式指定了 `--workdir` 时，将该目录规范化并置顶登记到全局工作区索引，
/// 令浏览器 Web UI 打开后即可在侧栏/目录列表中直接看到它；未显式指定时不动索引。
fn register_explicit_workdir(
    workspaces: &workspace_index::WorkspaceIndex,
    explicit_workdir: Option<&std::path::Path>,
) {
    let Some(dir) = explicit_workdir else {
        return;
    };
    // `canonicalize_clean` strips the Windows `\\?\` verbatim prefix the raw
    // `fs::canonicalize` produces, which would otherwise leak into
    // `workspaces.json` and the browser UI (and break `cmd.exe` as a cwd).
    let canonical = yi_agent_paths::canonicalize_clean(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Err(error) = workspaces.add(&canonical) {
        tracing::warn!(
            %error,
            workdir = %canonical.display(),
            "failed to register explicit --workdir into workspace index"
        );
    }
}

/// 计算横幅中的 URL：`(首次登录 URL, 常规 URL, 0.0.0.0 时的本机访问 URL)`。
fn banner_urls(host: &str, port: u16, code: &str) -> (String, String, Option<String>) {
    let display_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let base = format!("http://{display_host}:{port}");
    let pair_url = format!("{base}/?pair={code}");
    let plain_url = format!("{base}/");
    let local_pair_url = if host == "0.0.0.0" || host == "::" {
        Some(format!("http://127.0.0.1:{port}/?pair={code}"))
    } else {
        None
    };
    (pair_url, plain_url, local_pair_url)
}

/// 组装横幅输出行。安全警告只看实际铸造的权限级 `scope`（回环地址即 `Admin`），
/// 而不是主机名字符串——`--host 127.0.0.2` 或解析到回环的主机名同样是 `Admin`。
fn banner_lines(
    host: &str,
    pair_url: &str,
    plain_url: &str,
    local_pair_url: Option<&str>,
    scope: Scope,
) -> Vec<String> {
    let mut lines = vec![
        "yi-agent Web UI 已启动".to_string(),
        "  首次打开（一次性自动登录，5 分钟内有效）:".to_string(),
        format!("    {pair_url}"),
    ];
    if let Some(local) = local_pair_url {
        lines.push(format!("  本机访问（监听 {host}）:"));
        lines.push(format!("    {local}"));
    }
    lines.push("  已登录浏览器可直接访问:".to_string());
    lines.push(format!("    {plain_url}"));
    if scope != Scope::Admin {
        lines.push(format!(
            "  安全提示: 正在监听非回环地址 {host}，启动配对码权限降级为 Control，\
             同一网络中的其他设备可访问此页面"
        ));
    }
    lines.push("按 Ctrl+C 停止".to_string());
    lines
}

/// `--open` 打开的目标：`0.0.0.0` / `::` 监听时优先用本机回环 URL（部分浏览器
/// 与 Windows 上 0.0.0.0 不可访问），否则用横幅里的首次登录 URL。
fn open_target_url<'a>(pair_url: &'a str, local_pair_url: Option<&'a str>) -> &'a str {
    local_pair_url.unwrap_or(pair_url)
}

/// 尝试用系统默认浏览器打开 URL；失败只 warn，不中止服务。
fn open_browser_best_effort(url: String) {
    tokio::spawn(async move {
        let result = spawn_browser(&url);
        if let Err(error) = result {
            tracing::warn!(%error, url = %url, "failed to open system browser");
        }
    });
}

/// Validate a URL before handing it to the system browser launcher.
///
/// Only `http` / `https` URLs are accepted. Shell metacharacters and
/// whitespace / control characters are rejected even though the Windows
/// launcher does not go through a shell, so a URL that would be dangerous in
/// a shell can never reach any launcher.
pub(crate) fn validate_browser_url(url: &str) -> Result<url::Url> {
    if url.is_empty()
        || url.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(
                    ch,
                    '&' | ';' | '|' | '$' | '`' | '<' | '>' | '"' | '\'' | '\\' | '^' | '%'
                )
        })
    {
        anyhow::bail!("refusing to open unsafe browser URL: {url:?}");
    }
    let parsed = url::Url::parse(url).with_context(|| format!("invalid browser URL: {url:?}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        scheme => anyhow::bail!("refusing to open non-http(s) browser URL scheme {scheme:?}"),
    }
}

fn spawn_browser(url: &str) -> Result<()> {
    validate_browser_url(url)?;
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    yi_agent_paths::process_util::configure_no_window(&mut cmd);

    cmd.spawn()
        .map(|_child| ())
        .with_context(|| format!("could not launch browser for {url}"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::body::Body;
    use axum::http::{HeaderMap, Request, StatusCode};
    use clap::Parser;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::config::{Cli, Command};
    use crate::web::assets::{AssetSource, static_router};
    use crate::web::{banner_lines, open_target_url, scope_for_addr, validate_browser_url};
    use yi_agent_app_server::protocol::Scope;

    async fn get(app: &axum::Router, path: &str) -> (StatusCode, HeaderMap, String) {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn disk_static_router_serves_index_assets_spa_fallback_and_blocks_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let dist = tmp.path().join("dist");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::write(dist.join("index.html"), "<html>INDEX-MARKER</html>").unwrap();
        std::fs::write(
            dist.join("assets/main-abc.js"),
            "console.log('ASSET-MARKER');",
        )
        .unwrap();
        std::fs::write(dist.join("island.html"), "<html>ISLAND-MARKER</html>").unwrap();
        std::fs::write(tmp.path().join("secret.txt"), "SECRET-MARKER").unwrap();

        let app = static_router(AssetSource::Disk(dist.clone()));

        // GET / -> index.html
        let (status, headers, body) = get(&app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get("content-type").unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
        assert!(body.contains("INDEX-MARKER"), "body: {body}");

        // GET /assets/main-abc.js -> hashed asset, immutable cache
        let (status, headers, body) = get(&app, "/assets/main-abc.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get("content-type").unwrap(),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            headers.get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(body.contains("ASSET-MARKER"), "body: {body}");

        // GET /threads/123 -> extensionless SPA fallback returns index.html
        let (status, headers, body) = get(&app, "/threads/123").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get("content-type").unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
        assert!(body.contains("INDEX-MARKER"), "body: {body}");

        // GET /assets/missing.js -> missing static asset with extension is 404
        let (status, _headers, body) = get(&app, "/assets/missing.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("INDEX-MARKER"), "must not fall back: {body}");

        // GET /island.html -> never exposed
        let (status, _headers, body) = get(&app, "/island.html").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("ISLAND-MARKER"), "island leaked: {body}");

        // Traversal attempts: raw and percent-decoded
        for path in ["/../secret.txt", "/%2e%2e/secret.txt", "/..%2fsecret.txt"] {
            let (status, _headers, body) = get(&app, path).await;
            assert!(
                status == StatusCode::NOT_FOUND || status == StatusCode::BAD_REQUEST,
                "{path} should be rejected, got {status}"
            );
            assert!(
                !body.contains("SECRET-MARKER"),
                "{path} leaked a file outside the dist root: {body}"
            );
        }

        // Symlink escape must also be refused.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("secret.txt"), dist.join("escape.txt"))
                .unwrap();
            let (status, _headers, body) = get(&app, "/escape.txt").await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(!body.contains("SECRET-MARKER"), "symlink leaked: {body}");
        }
    }

    #[test]
    fn banner_omits_downgrade_warning_when_scope_is_admin_on_other_loopback_hosts() {
        // `--host 127.0.0.2`（或解析到回环的主机名）仍铸造 Admin：横幅不能只看
        // 字符串字面量而误报「降级为 Control」。
        let lines = banner_lines(
            "127.0.0.2",
            "http://127.0.0.2:7292/?pair=CODE",
            "http://127.0.0.2:7292/",
            None,
            Scope::Admin,
        );
        assert!(
            lines.iter().all(|line| !line.contains("降级为 Control")),
            "loopback host must not print a downgrade warning: {lines:?}"
        );
        assert!(lines.iter().any(|line| line.contains("127.0.0.2:7292")));
    }

    #[test]
    fn banner_warns_downgrade_for_control_scope_and_keeps_host() {
        let lines = banner_lines(
            "0.0.0.0",
            "http://0.0.0.0:7292/?pair=CODE",
            "http://0.0.0.0:7292/",
            Some("http://127.0.0.1:7292/?pair=CODE"),
            Scope::Control,
        );
        let warning = lines
            .iter()
            .find(|line| line.contains("降级为 Control"))
            .expect("non-loopback scope must print a downgrade warning");
        assert!(
            warning.contains("0.0.0.0"),
            "warning should name the bound host: {warning}"
        );
        // 同时仍提示本机访问 URL。
        assert!(lines.iter().any(|line| line.contains("127.0.0.1:7292")));
    }

    #[test]
    fn open_target_prefers_local_loopback_url_for_wildcard_bind() {
        let local = "http://127.0.0.1:7292/?pair=CODE";
        assert_eq!(
            open_target_url("http://0.0.0.0:7292/?pair=CODE", Some(local)),
            local
        );
        assert_eq!(
            open_target_url("http://[::]:7292/?pair=CODE", Some(local)),
            local
        );
        assert_eq!(
            open_target_url("http://127.0.0.1:7292/?pair=CODE", None),
            "http://127.0.0.1:7292/?pair=CODE"
        );
    }

    #[test]
    fn startup_scope_is_admin_for_loopback_and_control_for_non_loopback() {
        assert_eq!(
            scope_for_addr("127.0.0.1:7292".parse().unwrap()),
            Scope::Admin
        );
        assert_eq!(scope_for_addr("[::1]:7292".parse().unwrap()), Scope::Admin);
        assert_eq!(
            scope_for_addr("0.0.0.0:7292".parse().unwrap()),
            Scope::Control
        );
        assert_eq!(
            scope_for_addr("192.168.1.20:7292".parse().unwrap()),
            Scope::Control
        );
    }

    #[test]
    fn cli_parses_web_flags_dist_and_open() {
        let cli = Cli::try_parse_from([
            "yi-agent",
            "web",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--dist",
            "/tmp/dist",
            "--open",
        ])
        .expect("web flags must parse");
        match cli.command {
            Some(Command::Web {
                host,
                port,
                dist,
                open,
            }) => {
                assert_eq!(host, "127.0.0.1");
                assert_eq!(port, 8080);
                assert_eq!(dist, Some(PathBuf::from("/tmp/dist")));
                assert!(open);
            }
            other => panic!("expected Web command, got {other:?}"),
        }
    }

    #[test]
    fn resolve_asset_source_prefers_embedded_then_falls_back_to_auto_discovered_dist() {
        let tmp = tempfile::tempdir().unwrap();
        let fallback_dir = tmp.path().join("desktop/dist");
        std::fs::create_dir_all(&fallback_dir).unwrap();
        std::fs::write(fallback_dir.join("index.html"), "<html></html>").unwrap();

        // 1. 有内嵌资源时优先使用 Embedded，不依赖磁盘目录。
        let embedded = super::assets::resolve_asset_source_with_fallbacks(
            None,
            true,
            std::slice::from_ref(&fallback_dir),
        )
        .expect("embedded assets should resolve");
        assert!(matches!(embedded, super::assets::AssetSource::Embedded));

        // 2. 无内嵌资源时自动探测 fallback 目录，无需手动传 `--dist`。
        let missing_dir = tmp.path().join("nonexistent");
        let discovered = super::assets::resolve_asset_source_with_fallbacks(
            None,
            false,
            &[missing_dir, fallback_dir.clone()],
        )
        .expect("fallback dist should be auto-discovered");
        match discovered {
            super::assets::AssetSource::Disk(dir) => assert_eq!(dir, fallback_dir),
            other => panic!("expected Disk fallback, got {other:?}"),
        }

        // 3. 既无内嵌也无 fallback 时返回清晰错误。
        let err = super::assets::resolve_asset_source_with_fallbacks(
            None,
            false,
            &[tmp.path().join("still-missing")],
        )
        .expect_err("missing both embedded and fallback must fail");
        assert!(
            err.to_string().contains("npm run build"),
            "error should guide user to build frontend: {err}"
        );
    }

    #[test]
    fn register_explicit_workdir_adds_and_promotes_canonical_path_only_when_specified() {
        let tmp = tempfile::tempdir().unwrap();
        let index_path = tmp.path().join("workspaces.json");
        let existing = tmp.path().join("existing");
        let target = tmp.path().join("target");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::create_dir_all(&target).unwrap();

        let workspaces = yi_agent_app_server::workspace_index::WorkspaceIndex::new(index_path);
        let existing_canon = yi_agent_paths::canonicalize_clean(&existing).unwrap();
        workspaces.add(&existing_canon).unwrap();

        // 未显式传 `--workdir`：不改写既有工作区列表。
        super::register_explicit_workdir(&workspaces, None);
        assert_eq!(
            workspaces.list(),
            vec![existing_canon.to_string_lossy().to_string()]
        );

        // 显式传 `--workdir`：规范化并置顶写入工作区列表。
        super::register_explicit_workdir(&workspaces, Some(&target));
        let target_canon = yi_agent_paths::canonicalize_clean(&target).unwrap();
        assert_eq!(
            workspaces.list(),
            vec![
                target_canon.to_string_lossy().to_string(),
                existing_canon.to_string_lossy().to_string(),
            ]
        );
    }

    #[test]
    fn validate_browser_url_accepts_http_loopback_pair_url() {
        assert!(validate_browser_url("http://127.0.0.1:8080/?pair=abc").is_ok());
        assert!(validate_browser_url("https://example.com/path?pair=abc").is_ok());
    }

    #[test]
    fn validate_browser_url_rejects_shell_metacharacters_and_non_http_schemes() {
        for url in [
            "http://127.0.0.1:8080/?pair=abc&x=1",
            "http://127.0.0.1:8080/;rm -rf /",
            "http://127.0.0.1:8080/|calc",
            "http://127.0.0.1:8080/$(whoami)",
            "http://127.0.0.1:8080/`whoami`",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com/",
            "http://127.0.0.1:8080/\nfoo",
        ] {
            assert!(
                validate_browser_url(url).is_err(),
                "browser URL {url:?} must be rejected"
            );
        }
    }
}
