//! ChatGPT 凭证文件（`<instance_home>/chatgpt-oauth.json`）的 0600 原子读写与 JWT claims 解码。
//!
//! 与 `~/.codex/auth.json` **完全隔离**：本模块只认 `home.join("chatgpt-oauth.json")`。
//!
//! 写入路径：同目录临时文件（`0600`、排他创建）→ 写 JSON → `flush` → `0600` →
//! `sync_all` → 原子 `rename`。`rename` 是唯一提交点，读者要么看到旧的整份文件，
//! 要么看到新的整份文件。

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use yi_agent_llm::chatgpt::{ChatgptAccessToken, OAuthTokenResponse};

/// 凭证文件名（位于实例目录下）。
pub const CREDENTIALS_FILE_NAME: &str = "chatgpt-oauth.json";
/// 跨进程刷新锁的文件名（`flock` 目标；永不被替换，保证 inode 稳定）。
pub const LOCK_FILE_NAME: &str = "chatgpt-oauth.lock";
/// 当前凭证文件版本号。
pub const CREDENTIALS_VERSION: u32 = 1;

/// `<instance_home>/chatgpt-oauth.json`。
pub fn credentials_path(home: &Path) -> PathBuf {
    home.join(CREDENTIALS_FILE_NAME)
}

/// `<instance_home>/chatgpt-oauth.lock`。
pub fn lock_file_path(home: &Path) -> PathBuf {
    home.join(LOCK_FILE_NAME)
}

/// `chatgpt-oauth.json` 的内容（spec §4.2.3）。
///
/// 含三个令牌字段：`Debug` 手写实现把它们全部脱敏，因此任何
/// `tracing::debug!("{creds:?}")` 都不会把明文写进日志。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatgptCredentials {
    #[serde(default = "default_version")]
    pub version: u32,
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub expires_at: u64,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
    #[serde(default)]
    pub reauth_required: bool,
    #[serde(default)]
    pub reauth_reason: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

fn default_version() -> u32 {
    CREDENTIALS_VERSION
}

impl fmt::Debug for ChatgptCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatgptCredentials")
            .field("version", &self.version)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .field("plan_type", &self.plan_type)
            .field("reauth_required", &self.reauth_required)
            .field("reauth_reason", &self.reauth_reason)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl ChatgptCredentials {
    /// 从一次换码 / 刷新响应合并出新的凭据。
    ///
    /// - 上游没给新 `refresh_token` / `id_token` 时保留旧值（刷新可能只轮换访问令牌；
    ///   而 `refresh_token` 一旦被丢弃，授权链就断了）；
    /// - JWT claims 优先取新令牌里的，取不到才沿用旧值；
    /// - `reauth_required` / `reauth_reason` 清零：一次成功换取证明授权链是活的。
    pub fn from_tokens(previous: Option<&Self>, tokens: &OAuthTokenResponse, now: u64) -> Self {
        let claims = claims_from_tokens(&tokens.access_token, tokens.id_token.as_deref());
        Self {
            version: CREDENTIALS_VERSION,
            access_token: tokens.access_token.clone(),
            refresh_token: tokens
                .refresh_token
                .clone()
                .or_else(|| previous.map(|p| p.refresh_token.clone()))
                .unwrap_or_default(),
            id_token: tokens
                .id_token
                .clone()
                .or_else(|| previous.and_then(|p| p.id_token.clone())),
            expires_at: now.saturating_add(tokens.expires_in),
            account_id: claims
                .account_id
                .or_else(|| previous.and_then(|p| p.account_id.clone())),
            email: claims
                .email
                .or_else(|| previous.and_then(|p| p.email.clone())),
            plan_type: claims
                .plan_type
                .or_else(|| previous.and_then(|p| p.plan_type.clone())),
            reauth_required: false,
            reauth_reason: None,
            updated_at: now,
        }
    }

    /// 转成推理侧需要的访问令牌（`account_id` 随令牌一起带给后端）。
    pub fn to_access_token(&self) -> ChatgptAccessToken {
        ChatgptAccessToken {
            access_token: self.access_token.clone(),
            account_id: self.account_id.clone(),
        }
    }
}

/// 读凭证失败的两类归因：读不到（可重试）与文件内容不合法（只能重新登录）。
#[derive(Debug)]
pub enum CredentialsError {
    /// 文件存在但读不了（权限、IO 错误）。
    Io(std::io::Error),
    /// 文件存在但不是合法的凭证 JSON。
    ///
    /// 故意不携带 serde 的细节：坏文件里可能有令牌原文，而 serde 的错误描述
    /// 会回显「意外的取值」。
    Corrupt,
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "读取 ChatGPT 凭证失败: {error}"),
            Self::Corrupt => write!(f, "{CREDENTIALS_FILE_NAME} 不是合法的 ChatGPT 凭证 JSON"),
        }
    }
}

impl std::error::Error for CredentialsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Corrupt => None,
        }
    }
}

impl From<std::io::Error> for CredentialsError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// 读凭证：文件不存在返回 `Ok(None)`。
///
/// Unix 上顺手把过于宽松的权限收紧回 `0600`（老版本或手工拷贝可能留下 `0644`）。
pub fn load_credentials(home: &Path) -> Result<Option<ChatgptCredentials>, CredentialsError> {
    let path = credentials_path(home);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(CredentialsError::Io(error)),
    };

    #[cfg(unix)]
    tighten_permissions(&path);

    let creds = serde_json::from_slice(&bytes).map_err(|_| CredentialsError::Corrupt)?;
    Ok(Some(creds))
}

/// 权限比 `0600` 宽就收紧（只告警，不影响读取结果）。
#[cfg(unix)]
fn tighten_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        return;
    }
    if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!(%error, "ChatGPT 凭证文件权限过宽且收紧失败");
    } else {
        tracing::warn!(
            mode = format!("{mode:o}"),
            "ChatGPT 凭证文件权限过宽，已收紧为 0600"
        );
    }
}

/// 原子写凭证：同目录临时文件（`0600`）→ 写 JSON → `flush` → `sync_all` → `rename`。
///
/// 任何前置失败都只删本次临时文件，磁盘上的旧凭证逐字节不变。
pub fn save_credentials_atomic(home: &Path, creds: &ChatgptCredentials) -> anyhow::Result<()> {
    std::fs::create_dir_all(home)
        .with_context(|| format!("创建实例目录失败: {}", home.display()))?;
    let bytes = serde_json::to_vec_pretty(creds).context("序列化 ChatGPT 凭证失败")?;

    let (temp_path, file) = create_exclusive_temp(home)?;
    let destination = credentials_path(home);
    if let Err(error) = write_and_commit(file, &temp_path, &destination, &bytes) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(())
}

/// 删凭证：返回文件是否真的存在过。
pub fn delete_credentials(home: &Path) -> anyhow::Result<bool> {
    match std::fs::remove_file(credentials_path(home)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(anyhow::Error::new(error).context("删除 ChatGPT 凭证失败")),
    }
}

/// 同目录排他创建临时文件，权限 `0600`。
fn create_exclusive_temp(home: &Path) -> anyhow::Result<(PathBuf, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    for _ in 0..16 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = home.join(format!(
            ".{CREDENTIALS_FILE_NAME}.{}.{seq}.tmp",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(anyhow::Error::new(error).context("创建 ChatGPT 凭证临时文件失败"));
            }
        }
    }
    anyhow::bail!("无法在实例目录里创建唯一的 ChatGPT 凭证临时文件");
}

/// 写内容 → 固定权限 → 落盘 → `rename`（唯一提交点）→ 刷目录。
fn write_and_commit(
    mut file: std::fs::File,
    temp_path: &Path,
    destination: &Path,
    bytes: &[u8],
) -> anyhow::Result<()> {
    file.write_all(bytes)
        .context("写入 ChatGPT 凭证临时文件失败")?;
    file.flush().context("刷新 ChatGPT 凭证临时文件失败")?;
    // `OpenOptions::mode` 会被 umask 影响，这里再显式钉死一次。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .context("设置 ChatGPT 凭证权限失败")?;
    }
    file.sync_all().context("落盘 ChatGPT 凭证临时文件失败")?;
    drop(file);

    yi_agent_paths::fs_atomic::replace_file_atomic(temp_path, destination)
        .context("替换 ChatGPT 凭证文件失败")?;
    sync_parent_directory(destination.parent());
    Ok(())
}

/// `rename` 之后刷一次父目录，让目录项本身也落盘（失败无所谓）。
fn sync_parent_directory(dir: Option<&Path>) {
    #[cfg(unix)]
    {
        if let Some(dir) = dir
            && let Ok(handle) = std::fs::File::open(dir)
        {
            let _ = handle.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

// ---- JWT claims -----------------------------------------------------------

/// 从令牌里解出的非敏感账号信息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JwtClaims {
    pub account_id: Option<String>,
    pub plan_type: Option<String>,
    pub email: Option<String>,
}

impl JwtClaims {
    fn is_complete(&self) -> bool {
        self.account_id.is_some() && self.plan_type.is_some() && self.email.is_some()
    }

    /// 用 `other` 补齐自己缺的字段（已有值不覆盖）。
    fn fill_missing_from(&mut self, other: &Self) {
        if self.account_id.is_none() {
            self.account_id.clone_from(&other.account_id);
        }
        if self.plan_type.is_none() {
            self.plan_type.clone_from(&other.plan_type);
        }
        if self.email.is_none() {
            self.email.clone_from(&other.email);
        }
    }
}

/// 无签名校验地解析 JWT payload（spec §4.2.3）。
///
/// 只用于取展示/路由用的非敏感 claims；令牌本身的真实性由上游 401 判定。
/// 任何畸形输入都退化成空 claims，绝不 panic。
pub fn extract_jwt_claims(token: &str) -> JwtClaims {
    decode_jwt_payload(token)
        .map(|payload| claims_from_payload(&payload))
        .unwrap_or_default()
}

/// 先看 `access_token`，缺的字段再从 `id_token` 补。
pub fn claims_from_tokens(access_token: &str, id_token: Option<&str>) -> JwtClaims {
    let mut claims = extract_jwt_claims(access_token);
    if !claims.is_complete()
        && let Some(id_token) = id_token.map(str::trim).filter(|t| !t.is_empty())
    {
        claims.fill_missing_from(&extract_jwt_claims(id_token));
    }
    claims
}

fn claims_from_payload(payload: &serde_json::Value) -> JwtClaims {
    let auth = payload.get("https://api.openai.com/auth");
    let profile = payload.get("https://api.openai.com/profile");
    JwtClaims {
        account_id: auth
            .and_then(|auth| auth.get("chatgpt_account_id"))
            .and_then(non_empty_str),
        plan_type: auth
            .and_then(|auth| auth.get("chatgpt_plan_type"))
            .and_then(non_empty_str),
        email: profile
            .and_then(|profile| profile.get("email"))
            .and_then(non_empty_str)
            .or_else(|| payload.get("email").and_then(non_empty_str)),
    }
}

/// 取 JWT 的第二段（payload）并解析成 JSON。
fn decode_jwt_payload(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1).filter(|part| !part.is_empty())?;
    let bytes = decode_base64url_lenient(payload)?;
    serde_json::from_slice(&bytes).ok()
}

/// 宽容的 base64url 解码：容忍 `=` 填充，也容忍标准字母表（`+` / `/`）。
fn decode_base64url_lenient(segment: &str) -> Option<Vec<u8>> {
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(segment) {
        return Some(bytes);
    }
    let unpadded = segment.trim_end_matches('=');
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(unpadded) {
        return Some(bytes);
    }
    let normalized = unpadded.replace('+', "-").replace('/', "_");
    URL_SAFE_NO_PAD.decode(normalized).ok()
}

fn non_empty_str(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 造一个 payload 可控的假 JWT（签名段是占位符，本模块从不校验签名）。
#[cfg(test)]
pub(crate) fn fake_jwt(payload: serde_json::Value) -> String {
    use base64::Engine as _;
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let body =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    format!("{header}.{body}.sig")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> ChatgptCredentials {
        ChatgptCredentials {
            version: 1,
            access_token: "at_secret".into(),
            refresh_token: "rt_secret".into(),
            id_token: Some("id_secret".into()),
            expires_at: 1_900_000_000,
            account_id: Some("acct_1".into()),
            email: Some("user@example.com".into()),
            plan_type: Some("plus".into()),
            reauth_required: false,
            reauth_reason: None,
            updated_at: 1_899_996_400,
        }
    }

    // ---- 路径与读写 ---------------------------------------------------------

    #[test]
    fn credentials_and_lock_paths_live_in_instance_home() {
        assert_eq!(
            credentials_path(Path::new("/h")),
            Path::new("/h/chatgpt-oauth.json")
        );
        assert_eq!(
            lock_file_path(Path::new("/h")),
            Path::new("/h/chatgpt-oauth.lock")
        );
    }

    #[test]
    fn missing_file_loads_as_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_credentials(tmp.path()).unwrap().is_none());
    }

    #[test]
    fn credentials_roundtrip_and_json_shape_match_the_spec() {
        let tmp = tempfile::tempdir().unwrap();
        save_credentials_atomic(tmp.path(), &sample()).unwrap();
        assert_eq!(load_credentials(tmp.path()).unwrap().unwrap(), sample());

        let raw = std::fs::read_to_string(credentials_path(tmp.path())).unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "access_token",
                "account_id",
                "email",
                "expires_at",
                "id_token",
                "plan_type",
                "reauth_reason",
                "reauth_required",
                "refresh_token",
                "updated_at",
                "version",
            ]
        );
        assert_eq!(json["version"], 1);
        assert_eq!(json["reauth_required"], false);
        assert!(json["reauth_reason"].is_null());
    }

    #[test]
    fn optional_fields_may_be_absent_when_reading() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            credentials_path(tmp.path()),
            r#"{"access_token":"at_1","refresh_token":"rt_1","expires_at":123}"#,
        )
        .unwrap();
        let creds = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(creds.access_token, "at_1");
        assert_eq!(creds.refresh_token, "rt_1");
        assert_eq!(creds.expires_at, 123);
        assert_eq!(creds.version, 1);
        assert!(!creds.reauth_required);
        assert_eq!(creds.id_token, None);
    }

    #[cfg(unix)]
    #[test]
    fn saved_credentials_are_0600_and_leave_no_temp_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        save_credentials_atomic(tmp.path(), &sample()).unwrap();

        let mode = std::fs::metadata(credentials_path(tmp.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "credential file must be owner-only");

        let entries: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec!["chatgpt-oauth.json".to_string()],
            "atomic write must not leave temp files behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_tightens_an_overly_permissive_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        save_credentials_atomic(tmp.path(), &sample()).unwrap();
        let path = credentials_path(tmp.path());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        load_credentials(tmp.path()).unwrap().unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a permissive legacy file must be tightened");
    }

    #[test]
    fn save_overwrites_previous_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        save_credentials_atomic(tmp.path(), &sample()).unwrap();
        let mut next = sample();
        next.access_token = "at_second".into();
        next.expires_at = 1_900_003_600;
        save_credentials_atomic(tmp.path(), &next).unwrap();
        assert_eq!(load_credentials(tmp.path()).unwrap().unwrap(), next);
    }

    #[test]
    fn save_creates_the_instance_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("nested").join("home");
        save_credentials_atomic(&nested, &sample()).unwrap();
        assert!(credentials_path(&nested).exists());
    }

    #[test]
    fn delete_credentials_reports_whether_a_file_existed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!delete_credentials(tmp.path()).unwrap());
        save_credentials_atomic(tmp.path(), &sample()).unwrap();
        assert!(delete_credentials(tmp.path()).unwrap());
        assert!(!delete_credentials(tmp.path()).unwrap());
        assert!(!credentials_path(tmp.path()).exists());
    }

    #[test]
    fn corrupt_file_is_reported_without_echoing_its_content() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            credentials_path(tmp.path()),
            r#"{"access_token":"at_secret_value","refresh_token":7}"#,
        )
        .unwrap();
        let error = load_credentials(tmp.path()).unwrap_err();
        assert!(
            matches!(error, CredentialsError::Corrupt),
            "expected Corrupt, got {error:?}"
        );
        let rendered = format!("{error} {error:?}");
        assert!(
            !rendered.contains("at_secret_value"),
            "corrupt-file diagnostics leaked a token: {rendered}"
        );
    }

    #[test]
    fn debug_output_redacts_token_material() {
        let rendered = format!("{:?}", sample());
        assert!(!rendered.contains("at_secret"), "leaked: {rendered}");
        assert!(!rendered.contains("rt_secret"), "leaked: {rendered}");
        assert!(!rendered.contains("id_secret"), "leaked: {rendered}");
        assert!(
            rendered.contains("user@example.com"),
            "non-secret fields stay readable: {rendered}"
        );
    }

    // ---- JWT claims --------------------------------------------------------

    #[test]
    fn extract_jwt_claims_reads_the_openai_namespaces() {
        let token = fake_jwt(json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_1",
                "chatgpt_plan_type": "plus"
            },
            "https://api.openai.com/profile": { "email": "user@example.com" }
        }));
        assert_eq!(
            extract_jwt_claims(&token),
            JwtClaims {
                account_id: Some("acct_1".into()),
                plan_type: Some("plus".into()),
                email: Some("user@example.com".into()),
            }
        );
    }

    #[test]
    fn extract_jwt_claims_accepts_a_top_level_email() {
        let token = fake_jwt(json!({ "email": "top@example.com" }));
        assert_eq!(
            extract_jwt_claims(&token).email.as_deref(),
            Some("top@example.com")
        );
    }

    #[test]
    fn extract_jwt_claims_degrades_on_malformed_tokens() {
        for token in [
            "",
            "no-dots",
            "only.two",
            "a.!!!.c",
            // 合法 base64url 但 payload 不是 JSON
            "a.aGVsbG8.c",
            "h.____.s",
        ] {
            assert_eq!(
                extract_jwt_claims(token),
                JwtClaims::default(),
                "token {token:?}"
            );
        }
    }

    #[test]
    fn claims_fall_back_to_the_id_token_only_for_missing_fields() {
        let access = fake_jwt(json!({
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct_access" }
        }));
        let id = fake_jwt(json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_id",
                "chatgpt_plan_type": "pro"
            },
            "email": "id@example.com"
        }));

        let claims = claims_from_tokens(&access, Some(&id));
        assert_eq!(claims.account_id.as_deref(), Some("acct_access"));
        assert_eq!(claims.plan_type.as_deref(), Some("pro"));
        assert_eq!(claims.email.as_deref(), Some("id@example.com"));

        let claims = claims_from_tokens(&access, None);
        assert_eq!(claims.account_id.as_deref(), Some("acct_access"));
        assert_eq!(claims.plan_type, None);
        assert_eq!(claims.email, None);
    }

    // ---- 凭据合并 -----------------------------------------------------------

    #[test]
    fn from_tokens_merges_previous_credentials_and_resets_reauth() {
        let previous = ChatgptCredentials {
            refresh_token: "rt_old".into(),
            id_token: Some("id_old".into()),
            account_id: Some("acct_prev".into()),
            email: Some("prev@example.com".into()),
            plan_type: Some("plus".into()),
            reauth_required: true,
            reauth_reason: Some("refresh_token_reused".into()),
            ..sample()
        };
        let tokens = OAuthTokenResponse {
            access_token: fake_jwt(json!({
                "https://api.openai.com/auth": { "chatgpt_account_id": "acct_new" }
            })),
            refresh_token: None,
            id_token: None,
            expires_in: 3600,
        };

        let creds = ChatgptCredentials::from_tokens(Some(&previous), &tokens, 1_000);
        assert_eq!(
            creds.refresh_token, "rt_old",
            "an omitted refresh_token must keep the existing one"
        );
        assert_eq!(creds.id_token.as_deref(), Some("id_old"));
        assert_eq!(creds.account_id.as_deref(), Some("acct_new"));
        assert_eq!(creds.email.as_deref(), Some("prev@example.com"));
        assert_eq!(creds.plan_type.as_deref(), Some("plus"));
        assert_eq!(creds.expires_at, 4_600);
        assert_eq!(creds.updated_at, 1_000);
        assert_eq!(creds.version, 1);
        assert!(!creds.reauth_required);
        assert_eq!(creds.reauth_reason, None);
    }

    #[test]
    fn from_tokens_prefers_upstream_rotation() {
        let previous = sample();
        let tokens = OAuthTokenResponse {
            access_token: "at_new".into(),
            refresh_token: Some("rt_new".into()),
            id_token: Some("id_new".into()),
            expires_in: 60,
        };

        let creds = ChatgptCredentials::from_tokens(Some(&previous), &tokens, 1_000);
        assert_eq!(creds.access_token, "at_new");
        assert_eq!(creds.refresh_token, "rt_new");
        assert_eq!(creds.id_token.as_deref(), Some("id_new"));
        assert_eq!(creds.expires_at, 1_060);
        assert_eq!(creds.email.as_deref(), Some("user@example.com"));
        assert_eq!(creds.account_id.as_deref(), Some("acct_1"));
    }

    #[test]
    fn from_tokens_works_without_previous_credentials() {
        let tokens = OAuthTokenResponse {
            access_token: "at_new".into(),
            refresh_token: Some("rt_new".into()),
            id_token: None,
            expires_in: 10,
        };
        let creds = ChatgptCredentials::from_tokens(None, &tokens, 500);
        assert_eq!(creds.refresh_token, "rt_new");
        assert_eq!(creds.expires_at, 510);
        assert_eq!(creds.account_id, None);
        assert!(format!("{creds:?}").contains("<redacted>"));
    }
}
