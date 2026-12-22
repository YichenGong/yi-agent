//! 静态资源托管：`--dist <dir>` 磁盘目录或 `embed-web-ui` 内嵌产物。
//!
//! 只托管主应用产物（不暴露 `island.html`）。所有请求路径先经统一清洗：
//! 百分号解码后按 `/` 切段，拒绝 `.` / `..` / 反斜杠 / 冒号 / `island.html`；
//! `Disk` 模式再对目标做 `canonicalize()` 并校验仍在根目录内，防符号链接穿越。

use std::path::PathBuf;

use anyhow::{Result, bail};
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{Method, StatusCode, Uri};
use axum::response::Response;

/// 静态资源来源。
#[derive(Clone, Debug)]
pub enum AssetSource {
    /// 从磁盘目录读取（`--dist <dir>`）。
    Disk(PathBuf),
    /// 使用 `embed-web-ui` 在编译期内嵌的 `desktop/dist` 产物。
    // 未启用 feature 时该变体不会被构造，但接口必须保留（测试也显式构造它）。
    #[cfg_attr(not(feature = "embed-web-ui"), allow(dead_code))]
    Embedded,
}

/// 解析启动时的静态资源来源。
///
/// - `Some(dir)`：必须是含 `index.html` 的目录；否则立即报错（不绑端口）。
/// - `None`：启用 `embed-web-ui` 且产物存在时用内嵌资源；否则给出可操作指引。
pub fn resolve_asset_source(dist: Option<PathBuf>) -> Result<AssetSource> {
    match dist {
        Some(dir) => {
            if !dir.join("index.html").is_file() {
                bail!(
                    "`--dist {}` does not contain an index.html; run `cd desktop && npm run build` \
                     first or point `--dist` at the built frontend directory",
                    dir.display()
                );
            }
            Ok(AssetSource::Disk(dir))
        }
        None => resolve_embedded(),
    }
}

#[cfg(feature = "embed-web-ui")]
fn resolve_embedded() -> Result<AssetSource> {
    if embedded_get("index.html").is_none() {
        bail!(
            "embedded Web UI assets are unavailable in this build (desktop/dist was missing at \
             build time); run `cd desktop && npm run build` and rebuild with `--features \
             embed-web-ui`, or pass `--dist desktop/dist`"
        );
    }
    Ok(AssetSource::Embedded)
}

#[cfg(not(feature = "embed-web-ui"))]
fn resolve_embedded() -> Result<AssetSource> {
    bail!(
        "no Web UI assets: pass `--dist desktop/dist` (run `cd desktop && npm run build` first) \
         or build yi-agent with `--features embed-web-ui` for embedded assets"
    );
}

/// 按扩展名返回 `Content-Type`。
pub fn content_type_for(path: &str) -> &'static str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let ext = match file.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => return "application/octet-stream",
    };
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cache_control_for(path: &str) -> &'static str {
    // Vite 产物落在 assets/ 下且文件名带内容哈希，可永久缓存；
    // 其余（含 index.html 与 SPA fallback）一律 no-cache，避免升级后拿旧壳。
    if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// 构造静态资源 + SPA fallback 路由器。抽出来让测试不必绑定端口。
pub fn static_router(source: AssetSource) -> axum::Router {
    axum::Router::<AssetSource>::new()
        .fallback(serve_static)
        .with_state(source)
}

async fn serve_static(State(source): State<AssetSource>, method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return plain_status(StatusCode::METHOD_NOT_ALLOWED);
    }
    let rel = match sanitize_path(uri.path()) {
        Ok(rel) => rel,
        Err(PathError::Hidden) => return plain_status(StatusCode::NOT_FOUND),
        Err(PathError::Traversal) => return plain_status(StatusCode::BAD_REQUEST),
    };
    let rel = if rel.is_empty() {
        "index.html".to_string()
    } else {
        rel
    };

    if let Some(bytes) = load_asset(&source, &rel) {
        return asset_response(&rel, bytes);
    }

    // SPA fallback：最后一段不含 `.` 视为前端路由，返回 index.html；
    // 带扩展名的缺失静态资源必须 404，避免把 JS/CSS 请求伪装成 HTML。
    let last = rel.rsplit('/').next().unwrap_or(&rel);
    if last.contains('.') {
        return plain_status(StatusCode::NOT_FOUND);
    }
    match load_asset(&source, "index.html") {
        Some(bytes) => asset_response("index.html", bytes),
        None => plain_status(StatusCode::NOT_FOUND),
    }
}

enum PathError {
    Traversal,
    Hidden,
}

fn sanitize_path(raw_path: &str) -> std::result::Result<String, PathError> {
    let decoded = percent_decode(raw_path).ok_or(PathError::Traversal)?;
    if decoded.contains('\\') || decoded.contains('\0') || decoded.contains(':') {
        return Err(PathError::Traversal);
    }
    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(PathError::Traversal);
        }
        if segment.eq_ignore_ascii_case("island.html") {
            return Err(PathError::Hidden);
        }
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_value(*bytes.get(i + 1)?)?;
            let lo = hex_value(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn load_asset(source: &AssetSource, rel: &str) -> Option<Vec<u8>> {
    match source {
        AssetSource::Disk(root) => {
            let canonical_root = std::fs::canonicalize(root).ok()?;
            let candidate = root.join(rel);
            let canonical = std::fs::canonicalize(&candidate).ok()?;
            // 符号链接指向根目录外时 canonicalize 会落到外面，必须拒绝。
            if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
                return None;
            }
            std::fs::read(&canonical).ok()
        }
        AssetSource::Embedded => embedded_get(rel).map(|bytes| bytes.to_vec()),
    }
}

#[cfg(feature = "embed-web-ui")]
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded_web_ui.rs"));
}

#[cfg(feature = "embed-web-ui")]
fn embedded_get(path: &str) -> Option<&'static [u8]> {
    embedded::get(path)
}

#[cfg(not(feature = "embed-web-ui"))]
fn embedded_get(_path: &str) -> Option<&'static [u8]> {
    None
}

fn asset_response(rel: &str, bytes: Vec<u8>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type_for(rel))
        .header(CACHE_CONTROL, cache_control_for(rel))
        .body(Body::from(bytes))
        .expect("static asset response is well-formed")
}

fn plain_status(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .expect("status-only response is well-formed")
}
