//! 下载远端二进制并校验。
//!
//! `Fetcher` 是注入点：生产用 `HttpFetcher`，测试用假实现，这样「校验失败不
//! 落盘」这类关键分支不需要真的下载 15MB，单测也完全不联网。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// 发布渠道前缀。实际 URL 是 `<BASE>/v<version>/yi-agent-<target>.tar.gz`。
pub const RELEASE_BASE: &str = "https://github.com/YichenGong/yi-agent/releases/download";

/// 把 `std::error::Error` 的整条 `source()` 链拼成一行。
///
/// `reqwest::Error` 的顶层 `Display` 只有一句笼统的 `error sending request for url (...)`，
/// 真正的根因（DNS 失败、连接超时、代理拒绝、TLS 校验失败等）藏在 `source()` 里。
fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut current = err.source();
    while let Some(source) = current {
        out.push_str(": ");
        out.push_str(&source.to_string());
        current = source.source();
    }
    out
}

/// 环境变量：用镜像源覆盖默认发布地址（例如内网 GitHub 代理）。
pub const RELEASE_BASE_ENV: &str = "YI_AGENT_RELEASE_BASE";

/// 纯函数版本：给 `resolve_release_base` 用，单测不用碰进程环境变量。
///
/// 去掉尾部 `/`（拼接时会自带 `/v<version>/...`）；空串或缺失回落 `RELEASE_BASE`。
pub fn resolve_release_base_from(value: Option<&str>) -> String {
    let trimmed = value.map(|v| v.trim().trim_end_matches('/')).unwrap_or("");
    if trimmed.is_empty() {
        RELEASE_BASE.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 实际下载前缀：`YI_AGENT_RELEASE_BASE` 可覆盖为镜像源。
pub fn resolve_release_base() -> String {
    let raw = std::env::var(RELEASE_BASE_ENV).ok();
    resolve_release_base_from(raw.as_deref())
}

/// 下载进度事件。`transferred_bytes` 是**文件当前已有**的字节数（续传时从
/// 已有偏移起步并单调递增），`total_bytes` 从 `Content-Range` / `Content-Length`
/// 推得（服务端不给就是 `None`），`resumed` 标记这次下载是否接着半截文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub transferred_bytes: u64,
    pub total_bytes: Option<u64>,
    pub resumed: bool,
}

/// 取一个 URL 的全部字节。只用于小文件（`.sha256`）。
///
/// `download_to_file` 有默认实现（整块 `get` 后写盘），既有假实现不必实现它；
/// 真实下载器覆写它以拿到流式进度与 Range 续传。
pub trait Fetcher {
    fn get(&self, url: &str) -> Result<Vec<u8>, String>;

    fn download_to_file(
        &self,
        url: &str,
        part: &Path,
        on_progress: Option<&dyn Fn(DownloadProgress)>,
    ) -> Result<(), String> {
        let bytes = self.get(url)?;
        if let Some(parent) = part.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // `write` 截断重写：这个默认实现不续传。
        std::fs::write(part, &bytes).map_err(|e| e.to_string())?;
        if let Some(callback) = on_progress {
            callback(DownloadProgress {
                transferred_bytes: bytes.len() as u64,
                total_bytes: Some(bytes.len() as u64),
                resumed: false,
            });
        }
        Ok(())
    }
}

/// 生产实现。
///
/// `blocking` 是刻意的：安装流程整体是阻塞的（还要串行跑 ssh/scp），调用方在
/// Tauri 命令里自己 `spawn_blocking`；这里再套一层 async 只会让测试变复杂。
///
/// `Client` 建一次复用（连接池 / TLS 会话复用），不再每个请求新建。
pub struct HttpFetcher {
    // 存 `Result` 而不是直接存 `Client`：`Default` 必须是全函数（既有调用点是
    // `HttpFetcher` 单元结构体风格），Client 构建失败时不 panic，等真正发请求时
    // 再报同一条错误。
    client: Result<reqwest::blocking::Client, String>,
}

impl HttpFetcher {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            client: Ok(build_http_client()?),
        })
    }

    fn client(&self) -> Result<&reqwest::blocking::Client, String> {
        self.client.as_ref().map_err(Clone::clone)
    }
}

impl Default for HttpFetcher {
    fn default() -> Self {
        match Self::new() {
            Ok(fetcher) => fetcher,
            Err(error) => Self { client: Err(error) },
        }
    }
}

fn build_http_client() -> Result<reqwest::blocking::Client, String> {
    // 裸 `reqwest::blocking::get` 没有**任何**超时：DNS 黑洞或对端静默丢包
    // 会让安装永远停在「下载中」，UI 也无法据此报错。两道超时缺一不可：
    // connect 管建连，整体管慢速流（十几 MB 在坏网络下可以拖很久，但 300s
    // 之后仍然该放弃）。
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

impl Fetcher for HttpFetcher {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let response = self
            .client()?
            .get(url)
            .send()
            .map_err(|e| format!("{url}: {}", format_error_chain(&e)))?;
        if !response.status().is_success() {
            return Err(format!("{url}: HTTP {}", response.status()));
        }
        response
            .bytes()
            .map(|bytes| bytes.to_vec())
            .map_err(|e| format!("{url}: {}", format_error_chain(&e)))
    }

    fn download_to_file(
        &self,
        url: &str,
        part: &Path,
        on_progress: Option<&dyn Fn(DownloadProgress)>,
    ) -> Result<(), String> {
        if let Some(parent) = part.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut last_error = String::new();
        // 初次 + 最多 3 次重试，退避 1s / 3s / 6s。每次重试都从 `.part` 现有
        // 长度继续（Range），所以网络抖动只会丢最后几 KB。
        for attempt in 0..=DOWNLOAD_RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(RETRY_BACKOFF_SECS[attempt - 1]));
            }
            match self.download_attempt(url, part, on_progress) {
                Ok(()) => return Ok(()),
                Err(AttemptError::Fatal(error)) => return Err(error),
                Err(AttemptError::Retryable(error)) => last_error = error,
            }
        }
        Err(format!(
            "{last_error} (gave up after {} attempts)",
            DOWNLOAD_RETRIES + 1
        ))
    }
}

const CHUNK_SIZE: usize = 64 * 1024;
const DOWNLOAD_RETRIES: usize = 3;
const RETRY_BACKOFF_SECS: [u64; DOWNLOAD_RETRIES] = [1, 3, 6];

enum AttemptError {
    /// 重试也没用的错误（HTTP 4xx/5xx、客户端初始化失败）。
    Fatal(String),
    /// 网络抖动 / 流被截断：保留 `.part` 重试。
    Retryable(String),
}

impl HttpFetcher {
    fn download_attempt(
        &self,
        url: &str,
        part: &Path,
        on_progress: Option<&dyn Fn(DownloadProgress)>,
    ) -> Result<(), AttemptError> {
        let client = self.client().map_err(AttemptError::Fatal)?;
        let mut cleared_for_416 = false;
        loop {
            let existing = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
            let mut request = client.get(url);
            if existing > 0 {
                request = request.header(reqwest::header::RANGE, format!("bytes={existing}-"));
            }
            let response = request.send().map_err(|e| {
                AttemptError::Retryable(format!("{url}: {}", format_error_chain(&e)))
            })?;
            let status = response.status();
            if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
                && existing > 0
                && !cleared_for_416
            {
                // 服务端说范围越界（多半是 `.part` 过期或被截断）：清空后从头再来一次。
                std::fs::remove_file(part).map_err(|e| AttemptError::Fatal(e.to_string()))?;
                cleared_for_416 = true;
                continue;
            }
            if !status.is_success() {
                return Err(AttemptError::Fatal(format!("{url}: HTTP {status}")));
            }
            // 206 且本来就有半截文件 = 真续传；否则服务端给了整份（200），覆写。
            let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT && existing > 0;
            let offset = if resumed { existing } else { 0 };
            let total = parse_total_bytes(response.headers(), offset);
            let mut file = if resumed {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(part)
                    .map_err(|e| AttemptError::Retryable(e.to_string()))?
            } else {
                std::fs::File::create(part).map_err(|e| AttemptError::Retryable(e.to_string()))?
            };
            let mut transferred = offset;
            if let Some(callback) = on_progress {
                callback(DownloadProgress {
                    transferred_bytes: transferred,
                    total_bytes: total,
                    resumed,
                });
            }
            let mut reader = response;
            let mut buf = [0u8; CHUNK_SIZE];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(read) => {
                        file.write_all(&buf[..read])
                            .map_err(|e| AttemptError::Retryable(e.to_string()))?;
                        transferred += read as u64;
                        if let Some(callback) = on_progress {
                            callback(DownloadProgress {
                                transferred_bytes: transferred,
                                total_bytes: total,
                                resumed,
                            });
                        }
                    }
                    Err(error) => {
                        return Err(AttemptError::Retryable(format!(
                            "{url}: {}",
                            format_error_chain(&error)
                        )))
                    }
                }
            }
            file.flush()
                .map_err(|e| AttemptError::Retryable(e.to_string()))?;
            if let Some(total) = total {
                if transferred < total {
                    return Err(AttemptError::Retryable(format!(
                        "{url}: interrupted at {transferred}/{total} bytes"
                    )));
                }
            }
            return Ok(());
        }
    }
}

/// 总字节数：优先 `Content-Range: bytes <a>-<b>/<total>`（续传时），
/// 否则用 `Content-Length` 加上本次起始偏移。
fn parse_total_bytes(headers: &reqwest::header::HeaderMap, offset: u64) -> Option<u64> {
    if let Some(value) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    {
        if let Some((_, total)) = value.rsplit_once('/') {
            let total = total.trim();
            return if total == "*" {
                None
            } else {
                total.parse::<u64>().ok()
            };
        }
    }
    headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|len| offset + len)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// 流式算文件 sha256（几十 MB 不整块读进内存）。
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; CHUNK_SIZE];
    loop {
        let read = file.read(&mut buf).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// `.sha256` 文件的第一段十六进制。
///
/// 真实文件是 `shasum -a 256` 的产物，形如 `<hex>  yi-agent-<target>.tar.gz`，
/// 可能还有尾随空白，所以只取第一个空白分隔的 token。
fn parse_checksum(raw: &[u8]) -> Result<String, String> {
    let text = String::from_utf8_lossy(raw);
    let token = text
        .split_whitespace()
        .next()
        .ok_or_else(|| "the .sha256 file is empty".to_string())?;
    if token.len() != 64 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("the .sha256 file is malformed: `{token}`"));
    }
    Ok(token.to_ascii_lowercase())
}

/// 下载 `yi-agent-<target>.tar.gz` 到 `dest`，核对同名 `.sha256`。
///
/// **先校验再落盘**：校验不过时 `dest` 不存在。否则调用方会把一个坏文件 scp 到
/// 远端，在远端解压失败才暴露问题——那时错误信息已经离真正的原因很远了。
pub fn download_verified(
    fetcher: &dyn Fetcher,
    base: &str,
    target: &str,
    version: &str,
    dest: &Path,
) -> Result<PathBuf, String> {
    download_verified_with_progress(fetcher, base, target, version, dest, None)
}

/// 带进度的版本：先下载到 `dest.with_extension("part")`（例如 `foo.tar.gz` ->
/// `foo.tar.part`，下次天然可续传），校验通过后原子 `rename` 到 `dest`；
/// 校验失败删除 `.part`，`dest` 不会出现坏文件。
pub fn download_verified_with_progress(
    fetcher: &dyn Fetcher,
    base: &str,
    target: &str,
    version: &str,
    dest: &Path,
    on_progress: Option<&dyn Fn(DownloadProgress)>,
) -> Result<PathBuf, String> {
    let tar_url = format!("{base}/v{version}/yi-agent-{target}.tar.gz");
    let sha_url = format!("{tar_url}.sha256");

    let expected = parse_checksum(&fetcher.get(&sha_url)?)?;
    let part = dest.with_extension("part");
    fetcher.download_to_file(&tar_url, &part, on_progress)?;

    let actual = sha256_file(&part)?;
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "checksum mismatch for {tar_url}: expected {expected}, got {actual}"
        ));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
    Ok(dest.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeFetcher {
        responses: RefCell<Vec<(String, Vec<u8>)>>,
    }

    impl FakeFetcher {
        fn new(pairs: &[(&str, &[u8])]) -> Self {
            Self {
                responses: RefCell::new(
                    pairs
                        .iter()
                        .map(|(url, body)| (url.to_string(), body.to_vec()))
                        .collect(),
                ),
            }
        }
    }

    impl Fetcher for FakeFetcher {
        fn get(&self, url: &str) -> Result<Vec<u8>, String> {
            self.responses
                .borrow()
                .iter()
                .find(|(candidate, _)| candidate == url)
                .map(|(_, body)| body.clone())
                .ok_or_else(|| format!("404 {url}"))
        }
    }

    const TARBALL: &[u8] = b"pretend tarball bytes";
    const TARGET: &str = "x86_64-unknown-linux-gnu";
    const BASE: &str = "https://example.test/v1";

    fn urls() -> (String, String) {
        let tar = format!("{BASE}/v0.1.10/yi-agent-{TARGET}.tar.gz");
        let sha = format!("{tar}.sha256");
        (tar, sha)
    }

    #[test]
    fn sha256_matches_a_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_matching_checksum_writes_the_artifact() {
        let dir = tempfile::TempDir::new().unwrap();
        let (tar_url, sha_url) = urls();
        let body = format!("  {}\n", sha256_hex(TARBALL));
        let fetcher = FakeFetcher::new(&[(&tar_url, TARBALL), (&sha_url, body.as_bytes())]);
        let dest = dir.path().join("out.tar.gz");

        let written = download_verified(&fetcher, BASE, TARGET, "0.1.10", &dest).unwrap();

        assert_eq!(written, dest);
        assert_eq!(std::fs::read(&dest).unwrap(), TARBALL);
    }

    /// 真实的 `.sha256` 是 `shasum -a 256` 的产物，带文件名与换行。
    #[test]
    fn checksum_with_trailing_filename_and_newline_still_parses() {
        let dir = tempfile::TempDir::new().unwrap();
        let (tar_url, sha_url) = urls();
        let body = format!("{}  yi-agent-{TARGET}.tar.gz\n", sha256_hex(TARBALL));
        let fetcher = FakeFetcher::new(&[(&tar_url, TARBALL), (&sha_url, body.as_bytes())]);

        download_verified(
            &fetcher,
            BASE,
            TARGET,
            "0.1.10",
            &dir.path().join("o.tar.gz"),
        )
        .unwrap();
    }

    #[test]
    fn a_mismatched_checksum_never_writes_the_artifact() {
        let dir = tempfile::TempDir::new().unwrap();
        let (tar_url, sha_url) = urls();
        let zeroes = "0".repeat(64);
        let fetcher = FakeFetcher::new(&[(&tar_url, TARBALL), (&sha_url, zeroes.as_bytes())]);
        let dest = dir.path().join("out.tar.gz");

        assert!(download_verified(&fetcher, BASE, TARGET, "0.1.10", &dest).is_err());
        assert!(
            !dest.exists(),
            "a bad checksum must not leave the file behind"
        );
    }

    #[test]
    fn a_missing_artifact_surfaces_the_http_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let fetcher = FakeFetcher::new(&[]);
        let err = download_verified(
            &fetcher,
            BASE,
            TARGET,
            "0.1.10",
            &dir.path().join("o.tar.gz"),
        )
        .unwrap_err();
        assert!(err.contains("404"), "{err}");
    }

    #[test]
    fn a_malformed_checksum_file_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let (tar_url, sha_url) = urls();
        let fetcher = FakeFetcher::new(&[(&tar_url, TARBALL), (&sha_url, b"not-a-checksum\n")]);
        let err = download_verified(
            &fetcher,
            BASE,
            TARGET,
            "0.1.10",
            &dir.path().join("o.tar.gz"),
        )
        .unwrap_err();
        assert!(err.contains("malformed"), "{err}");
    }

    #[test]
    fn the_version_is_part_of_the_url() {
        let dir = tempfile::TempDir::new().unwrap();
        let (tar_url, sha_url) = urls();
        let body = sha256_hex(TARBALL);
        // 请求的是 0.1.10，但假源里只有 0.1.9 的产物：必须失败，
        // 证明版本号真的进了 URL（否则升级时会静默复用旧缓存）。
        let old = format!("{BASE}/v0.1.9/yi-agent-{TARGET}.tar.gz");
        let fetcher = FakeFetcher::new(&[
            (&old, TARBALL),
            (&sha_url, body.as_bytes()),
            (&tar_url, TARBALL),
        ]);
        assert!(download_verified(&fetcher, BASE, TARGET, "0.1.10", &dir.path().join("o")).is_ok());
        let fetcher =
            FakeFetcher::new(&[(&old, TARBALL), (&format!("{old}.sha256"), body.as_bytes())]);
        assert!(
            download_verified(&fetcher, BASE, TARGET, "0.1.10", &dir.path().join("p")).is_err(),
            "a different version must not be served from the same path"
        );
    }

    #[test]
    fn release_base_points_to_the_real_github_repo() {
        assert_eq!(
            RELEASE_BASE,
            "https://github.com/YichenGong/yi-agent/releases/download"
        );
    }

    #[test]
    fn resolve_release_base_trims_trailing_slash() {
        assert_eq!(
            resolve_release_base_from(Some("https://mirror.test/rel/")),
            "https://mirror.test/rel"
        );
        assert_eq!(
            resolve_release_base_from(Some("https://mirror.test/rel///")),
            "https://mirror.test/rel"
        );
        assert_eq!(resolve_release_base_from(Some("")), RELEASE_BASE);
        assert_eq!(resolve_release_base_from(Some("   ")), RELEASE_BASE);
        assert_eq!(resolve_release_base_from(None), RELEASE_BASE);
    }

    #[test]
    fn resolve_release_base_follows_the_env_override_when_present() {
        let expected =
            resolve_release_base_from(std::env::var("YI_AGENT_RELEASE_BASE").ok().as_deref());
        assert_eq!(resolve_release_base(), expected);
    }

    /// 分块写 `.part` 并回调进度的假源，用来验证进度字节递增。
    struct ChunkedFetcher {
        tar_url: String,
        sha_url: String,
        body: Vec<u8>,
        checksum: String,
        chunk: usize,
    }

    impl ChunkedFetcher {
        fn new(body: &[u8], chunk: usize) -> Self {
            let (tar_url, sha_url) = urls();
            Self {
                tar_url,
                sha_url,
                body: body.to_vec(),
                checksum: format!("  {}\n", sha256_hex(body)),
                chunk,
            }
        }
    }

    impl Fetcher for ChunkedFetcher {
        fn get(&self, url: &str) -> Result<Vec<u8>, String> {
            if url == self.sha_url {
                Ok(self.checksum.clone().into_bytes())
            } else {
                Err(format!("404 {url}"))
            }
        }

        fn download_to_file(
            &self,
            url: &str,
            part: &Path,
            on_progress: Option<&dyn Fn(DownloadProgress)>,
        ) -> Result<(), String> {
            if url != self.tar_url {
                return Err(format!("404 {url}"));
            }
            let mut file = std::fs::File::create(part).map_err(|e| e.to_string())?;
            let total = Some(self.body.len() as u64);
            let mut transferred = 0u64;
            if let Some(callback) = on_progress {
                callback(DownloadProgress {
                    transferred_bytes: 0,
                    total_bytes: total,
                    resumed: false,
                });
            }
            for chunk in self.body.chunks(self.chunk) {
                file.write_all(chunk).map_err(|e| e.to_string())?;
                transferred += chunk.len() as u64;
                if let Some(callback) = on_progress {
                    callback(DownloadProgress {
                        transferred_bytes: transferred,
                        total_bytes: total,
                        resumed: false,
                    });
                }
            }
            Ok(())
        }
    }

    #[test]
    fn download_verified_with_progress_reports_bytes_and_writes_verified_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let fetcher = ChunkedFetcher::new(TARBALL, 4);
        let dest = dir.path().join("out.tar.gz");
        let seen = RefCell::new(Vec::new());
        let record = |progress: DownloadProgress| seen.borrow_mut().push(progress);

        let written =
            download_verified_with_progress(&fetcher, BASE, TARGET, "0.1.10", &dest, Some(&record))
                .unwrap();

        assert_eq!(written, dest);
        assert_eq!(std::fs::read(&dest).unwrap(), TARBALL);
        let events = seen.into_inner();
        assert!(events.len() >= 2, "{events:?}");
        let bytes: Vec<u64> = events.iter().map(|p| p.transferred_bytes).collect();
        assert!(
            bytes.windows(2).all(|pair| pair[1] > pair[0]),
            "progress must advance monotonically: {bytes:?}"
        );
        let last = events.last().unwrap();
        assert_eq!(last.transferred_bytes, TARBALL.len() as u64);
        assert_eq!(last.total_bytes, Some(TARBALL.len() as u64));
        assert!(!last.resumed);
        assert!(
            !dest.with_extension("part").exists(),
            "the .part file must be renamed away"
        );
    }

    /// 已有半截 `.part` 时只补后半段（resumed = true），校验通过后原子落盘。
    struct ResumingFetcher {
        tar_url: String,
        sha_url: String,
        body: Vec<u8>,
        checksum: String,
        observed_initial_len: RefCell<Option<u64>>,
    }

    impl ResumingFetcher {
        fn new(body: &[u8]) -> Self {
            let (tar_url, sha_url) = urls();
            Self {
                tar_url,
                sha_url,
                body: body.to_vec(),
                checksum: format!("  {}\n", sha256_hex(body)),
                observed_initial_len: RefCell::new(None),
            }
        }
    }

    impl Fetcher for ResumingFetcher {
        fn get(&self, url: &str) -> Result<Vec<u8>, String> {
            if url == self.sha_url {
                Ok(self.checksum.clone().into_bytes())
            } else {
                Err(format!(
                    "resume must not re-fetch the whole artifact: {url}"
                ))
            }
        }

        fn download_to_file(
            &self,
            url: &str,
            part: &Path,
            on_progress: Option<&dyn Fn(DownloadProgress)>,
        ) -> Result<(), String> {
            if url != self.tar_url {
                return Err(format!("404 {url}"));
            }
            let existing = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0) as usize;
            *self.observed_initial_len.borrow_mut() = Some(existing as u64);
            if existing == 0 {
                return Err("expected an existing non-empty .part file".to_string());
            }
            let head = std::fs::read(part).map_err(|e| e.to_string())?;
            if head != self.body[..existing] {
                return Err("existing .part does not match the artifact prefix".to_string());
            }
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(part)
                .map_err(|e| e.to_string())?;
            let total = Some(self.body.len() as u64);
            let mut transferred = existing as u64;
            if let Some(callback) = on_progress {
                callback(DownloadProgress {
                    transferred_bytes: transferred,
                    total_bytes: total,
                    resumed: true,
                });
            }
            for chunk in self.body[existing..].chunks(5) {
                file.write_all(chunk).map_err(|e| e.to_string())?;
                transferred += chunk.len() as u64;
                if let Some(callback) = on_progress {
                    callback(DownloadProgress {
                        transferred_bytes: transferred,
                        total_bytes: total,
                        resumed: true,
                    });
                }
            }
            Ok(())
        }
    }

    #[test]
    fn download_verified_resumes_from_existing_part_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let dest = dir.path().join("out.tar.gz");
        let part = dest.with_extension("part");
        let half = TARBALL.len() / 2;
        std::fs::write(&part, &TARBALL[..half]).unwrap();

        let fetcher = ResumingFetcher::new(TARBALL);
        let seen = RefCell::new(Vec::new());
        let record = |progress: DownloadProgress| seen.borrow_mut().push(progress);

        let written =
            download_verified_with_progress(&fetcher, BASE, TARGET, "0.1.10", &dest, Some(&record))
                .unwrap();

        assert_eq!(written, dest);
        assert_eq!(*fetcher.observed_initial_len.borrow(), Some(half as u64));
        assert_eq!(std::fs::read(&dest).unwrap(), TARBALL);
        assert!(!part.exists(), "the .part file must be renamed away");
        let events = seen.into_inner();
        assert!(events.len() >= 2, "{events:?}");
        assert!(events.iter().all(|p| p.resumed), "{events:?}");
        assert_eq!(events.first().unwrap().transferred_bytes, half as u64);
        assert_eq!(
            events.last().unwrap().transferred_bytes,
            TARBALL.len() as u64
        );
        assert_eq!(
            events.last().unwrap().total_bytes,
            Some(TARBALL.len() as u64)
        );
    }

    #[test]
    fn total_bytes_prefers_content_range_over_content_length() {
        use reqwest::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, CONTENT_RANGE};

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 100-199/500"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("100"));
        assert_eq!(parse_total_bytes(&headers, 100), Some(500));

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("500"));
        assert_eq!(parse_total_bytes(&headers, 0), Some(500));

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes */500"));
        assert_eq!(parse_total_bytes(&headers, 0), Some(500));

        assert_eq!(parse_total_bytes(&HeaderMap::new(), 0), None);
    }

    /// 极简本地 HTTP 假服务器：按顺序对每个连接返回一条预置响应，并记录请求头。
    /// 只监听 127.0.0.1，测试完全不碰外网。
    struct LocalServer {
        url: String,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LocalServer {
        fn new(responses: Vec<(u16, String, Vec<u8>)>) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = std::sync::Arc::clone(&requests);
            let handle = std::thread::spawn(move || {
                for (status, headers, body) in responses {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    loop {
                        let read = stream.read(&mut buf).unwrap();
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&buf[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    recorded
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&request).into_owned());
                    let reason = match status {
                        200 => "OK",
                        206 => "Partial Content",
                        416 => "Range Not Satisfiable",
                        _ => "Status",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
            });
            Self {
                url: format!("http://{addr}/yi-agent.tar.gz"),
                requests,
                handle: Some(handle),
            }
        }

        fn join(mut self) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
            if let Some(handle) = self.handle.take() {
                handle.join().unwrap();
            }
            self.requests
        }
    }

    fn recorded_requests(requests: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Vec<String> {
        requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.to_ascii_lowercase())
            .collect()
    }

    #[test]
    fn http_fetcher_resumes_with_range_and_appends_206() {
        let dir = tempfile::TempDir::new().unwrap();
        let part = dir.path().join("out.tar.part");
        let total = TARBALL.len();
        let half = total / 2;
        std::fs::write(&part, &TARBALL[..half]).unwrap();
        let server = LocalServer::new(vec![(
            206,
            format!(
                "Content-Range: bytes {half}-{}/{total}\r\nAccept-Ranges: bytes\r\n",
                total - 1
            ),
            TARBALL[half..].to_vec(),
        )]);
        let fetcher = HttpFetcher::new().unwrap();
        let seen = RefCell::new(Vec::new());
        let record = |progress: DownloadProgress| seen.borrow_mut().push(progress);

        fetcher
            .download_to_file(&server.url, &part, Some(&record))
            .unwrap();

        let requests = recorded_requests(&server.join());
        assert!(
            requests[0].contains(&format!("range: bytes={half}-")),
            "expected a Range resume request: {requests:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), TARBALL);
        let events = seen.into_inner();
        assert!(events.iter().all(|p| p.resumed), "{events:?}");
        assert_eq!(events.first().unwrap().transferred_bytes, half as u64);
        let last = events.last().unwrap();
        assert_eq!(last.transferred_bytes, total as u64);
        assert_eq!(last.total_bytes, Some(total as u64));
    }

    #[test]
    fn http_fetcher_rewrites_the_part_when_the_server_ignores_range() {
        let dir = tempfile::TempDir::new().unwrap();
        let part = dir.path().join("out.tar.part");
        std::fs::write(&part, b"stale bytes from an older artifact").unwrap();
        let server = LocalServer::new(vec![(200, String::new(), TARBALL.to_vec())]);
        let fetcher = HttpFetcher::new().unwrap();
        let seen = RefCell::new(Vec::new());
        let record = |progress: DownloadProgress| seen.borrow_mut().push(progress);

        fetcher
            .download_to_file(&server.url, &part, Some(&record))
            .unwrap();

        let requests = recorded_requests(&server.join());
        assert!(
            requests[0].contains("range: bytes="),
            "the existing part should still be offered for resume: {requests:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), TARBALL);
        let events = seen.into_inner();
        let last = events.last().unwrap();
        assert_eq!(last.transferred_bytes, TARBALL.len() as u64);
        assert_eq!(last.total_bytes, Some(TARBALL.len() as u64));
        assert!(!last.resumed, "a 200 response rewrites, it does not resume");
    }

    #[test]
    fn http_fetcher_clears_a_stale_part_on_416_then_restarts() {
        let dir = tempfile::TempDir::new().unwrap();
        let part = dir.path().join("out.tar.part");
        std::fs::write(&part, vec![b'x'; TARBALL.len() + 10]).unwrap();
        let server = LocalServer::new(vec![
            (
                416,
                format!("Content-Range: bytes */{}\r\n", TARBALL.len()),
                Vec::new(),
            ),
            (200, String::new(), TARBALL.to_vec()),
        ]);
        let fetcher = HttpFetcher::new().unwrap();

        fetcher.download_to_file(&server.url, &part, None).unwrap();

        let requests = recorded_requests(&server.join());
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[0].contains("range: bytes="), "{requests:?}");
        assert!(
            !requests[1].contains("range:"),
            "after clearing the stale part the retry must be a full request: {requests:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), TARBALL);
    }

    #[test]
    fn format_error_chain_includes_nested_sources() {
        #[derive(Debug)]
        struct Leaf;
        impl std::fmt::Display for Leaf {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "connection refused")
            }
        }
        impl std::error::Error for Leaf {}

        #[derive(Debug)]
        struct Wrapper(Leaf);
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "error sending request")
            }
        }
        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }

        let formatted = format_error_chain(&Wrapper(Leaf));
        assert!(formatted.contains("error sending request"), "{formatted}");
        assert!(formatted.contains("connection refused"), "{formatted}");
    }
}
