//! `ChatgptTokenManager`：登录生命周期、凭证刷新与并发防踩踏（spec §4.2.4）。
//!
//! OpenAI 的 `refresh_token` 是一次性轮换的：任意两个并发刷新请求携带同一个旧
//! `refresh_token` 都会触发 `refresh_token_reused` 并吊销整条授权链。因此刷新走
//! 「两级锁 + 双重检查」：
//!
//! 1. 进程内：`tokio::sync::Mutex`（同一实例内所有会话、子 Agent、RPC 串行）；
//! 2. 跨进程：`flock(LOCK_EX)` 打 `<instance_home>/chatgpt-oauth.lock`（在
//!    `spawn_blocking` 里取，别卡住异步运行时）；
//! 3. 拿到两级锁之后**先重读磁盘**：如果别的协程/进程刚刷完，直接用磁盘上的新
//!    令牌，不再打 `/oauth/token`。
//!
//! 取锁顺序处处一致：先进程内 `refresh_mutex`，再跨进程 `flock`，且任何锁都不跨
//! `await` 长期持有。写 `chatgpt-oauth.json` 的三条路径（刷新、登录完成、退出登
//! 录）都拿这两级锁，所以它们互不踩踏：退出登录不会被在飞的刷新写回凭证，新登录
//! 也不会被旧账号的刷新盖掉。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

use yi_agent_core::ProviderError;
use yi_agent_llm::chatgpt::{
    ChatgptAccessToken, ChatgptModelDescriptor, OAuthRefreshError, TokenProvider,
    exchange_authorization_code, fallback_chatgpt_models, fetch_chatgpt_models,
    refresh_oauth_token,
};

use super::callback_server::{
    CALLBACK_TIMEOUT, CallbackOutcome, DEFAULT_CALLBACK_PORT, bind_callback_listener,
};
use super::pkce::{
    CLIENT_ID, DEFAULT_API_BASE_URL, DEFAULT_CLIENT_VERSION, REDIRECT_URI, TOKEN_URL,
    build_authorize_url_with_redirect, code_challenge, generate_code_verifier, generate_state,
    parse_callback_input,
};
use super::store::{
    ChatgptCredentials, CredentialsError, delete_credentials, load_credentials,
    save_credentials_atomic,
};

/// 主动刷新窗口：距离过期不足 5 分钟就当「快过期」提前换新。
pub const REFRESH_WINDOW_SECS: u64 = 300;

/// 永久失效时给用户的唯一提示（spec §4.2.4）。
pub const REAUTH_REQUIRED_MESSAGE: &str = "ChatGPT 登录已失效，请在设置中重新登录";

/// 完全没有凭证时给用户的提示。
pub const NOT_LOGGED_IN_MESSAGE: &str = "ChatGPT 未登录，请在设置中登录 ChatGPT 账号";

/// 等 `chatgpt-oauth.lock` 的上限。别的进程一次刷新最多几秒，30s 足够宽。
const LOCK_WAIT_LIMIT: Duration = Duration::from_secs(30);

/// 取锁轮询间隔（用 `LOCK_NB` 轮询而不是阻塞 `LOCK_EX`，这样等待有上限）。
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(5);

/// 取消登录时等监听任务退出的上限：它只是在 `select!` 里被唤醒，正常立刻返回。
const LISTENER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// 凭证状态（脱敏，供设置页展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatgptTokenState {
    /// `expires_at` 还在主动刷新窗口之外。
    Valid,
    /// 还没过期，但已在 5 分钟刷新窗口内。
    Expiring,
    /// 已过期，下次调用会触发刷新。
    Expired,
    /// 刷新被上游永久拒绝：只能重新登录。
    ReauthRequired,
    /// 没有任何凭证文件。
    LoggedOut,
}

impl ChatgptTokenState {
    /// 线上/TS 绑定用的稳定字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Expiring => "expiring",
            Self::Expired => "expired",
            Self::ReauthRequired => "reauth_required",
            Self::LoggedOut => "logged_out",
        }
    }
}

/// 设置页展示的状态视图。
///
/// 按构造就不含任何令牌：`account_id` 只以脱敏形态出现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatgptAuthStatus {
    /// 有凭证且没被标记 `reauth_required`。
    pub logged_in: bool,
    pub email: Option<String>,
    /// 脱敏后的账号 id（`…` + 末 4 位；过短一律 `***`）。
    pub account_id_masked: Option<String>,
    pub plan_type: Option<String>,
    pub token_state: ChatgptTokenState,
    pub reauth_reason: Option<String>,
    /// 有未完成的登录会话（前端据此展示「等待浏览器回调」）。
    pub login_pending: bool,
}

/// 一次 `start_login` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginStartOutcome {
    /// 后续 `submit_callback` / `cancel_login` 要带的会话 id。
    pub session_id: String,
    /// 让浏览器打开的 authorize URL。
    pub auth_url: String,
    /// 本地回调监听是否绑定成功；`false` 时用户只能手动粘贴回调链接。
    pub callback_listening: bool,
}

/// 模型目录查询结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatgptModelsOutcome {
    pub models: Vec<ChatgptModelDescriptor>,
    /// `true` 表示用的是内置回退清单（未登录 / 上游失败 / 空目录）。
    pub is_fallback: bool,
}

/// 管理器的可克隆上下文：取消/回调的监听任务只需要这些，不必持有整个管理器。
#[derive(Clone)]
struct LoginContext {
    home: PathBuf,
    token_url: String,
    api_base_url: String,
    client_id: String,
}

/// 一次进行中的登录。
///
/// 刻意不实现 `Debug`：`verifier` 是凭据，任何顺手打印都不该把它带出去。
struct PendingLogin {
    session_id: String,
    verifier: String,
    state: String,
    /// 写进 authorize URL 的回调地址：换码时必须原样回传。
    ///
    /// authorize URL 本身不再留一份：它只经 [`LoginStartOutcome::auth_url`] 交给
    /// 前端，留着副本只会变成过期数据。
    redirect_uri: String,
    /// 取消信号：`send` 或 drop 都会让监听任务退出并释放端口。
    cancel_tx: Option<oneshot::Sender<()>>,
}

impl PendingLogin {
    /// 只丢弃：`cancel_tx` 随 drop 一起消失，监听任务据此退出。
    fn cancel(self) {
        drop(self.cancel_tx);
    }
}

/// ChatGPT 订阅的令牌管理器：登录、刷新、状态与模型目录。
///
/// 实现 [`TokenProvider`]，因此可以直接以 `Arc<dyn TokenProvider>` 交给推理侧。
pub struct ChatgptTokenManager {
    ctx: LoginContext,
    /// 进程内串行：同一实例内所有刷新、登录落盘、退出登录都走这一把。
    ///
    /// 用 `Arc` 是为了让 `start_login` 拉起的监听任务也能共享同一把锁。
    refresh_mutex: Arc<AsyncMutex<()>>,
    /// 待完成登录（同一时刻至多一个）。
    pending_login: Arc<AsyncMutex<Option<PendingLogin>>>,
    /// 监听任务结束的信号：拿到它才知道端口什么时候真的还回系统。
    listener_done: AsyncMutex<Option<oneshot::Receiver<()>>>,
    /// 回调监听端口（产品 1455；测试注入临时端口，绝不抢产品端口）。
    callback_port: u16,
}

impl ChatgptTokenManager {
    /// 生产默认端点（`https://auth.openai.com/oauth/token` + ChatGPT 订阅后端）。
    pub fn new(home: PathBuf) -> Arc<Self> {
        Arc::new(Self::with_endpoints(
            home,
            TOKEN_URL.to_string(),
            DEFAULT_API_BASE_URL.to_string(),
        ))
    }

    /// 注入端点：换码/刷新走 `token_url`，模型目录走 `api_base_url`。
    pub fn with_endpoints(home: PathBuf, token_url: String, api_base_url: String) -> Self {
        Self {
            ctx: LoginContext {
                home,
                token_url,
                api_base_url,
                client_id: CLIENT_ID.to_string(),
            },
            refresh_mutex: Arc::new(AsyncMutex::new(())),
            pending_login: Arc::new(AsyncMutex::new(None)),
            listener_done: AsyncMutex::new(None),
            callback_port: DEFAULT_CALLBACK_PORT,
        }
    }

    /// 换一个回调监听端口（`0` = 让内核分配临时端口）。
    ///
    /// 只给测试与「1455 被占用」的场景用：产品默认端口见 [`DEFAULT_CALLBACK_PORT`]。
    pub fn with_callback_port(mut self, port: u16) -> Self {
        self.callback_port = port;
        self
    }

    /// 实例目录（凭证文件的所在目录）。
    pub fn home(&self) -> &Path {
        &self.ctx.home
    }

    /// 令牌端点。
    pub fn token_url(&self) -> &str {
        &self.ctx.token_url
    }

    /// 订阅后端 Base URL。
    pub fn api_base_url(&self) -> &str {
        &self.ctx.api_base_url
    }

    // ---- 状态 --------------------------------------------------------------

    /// 脱敏状态视图；任何 IO/解析问题都按「未登录」处理并记一条告警。
    pub async fn status(&self) -> ChatgptAuthStatus {
        let login_pending = self.pending_login.lock().await.is_some();
        let creds = match load_credentials(&self.ctx.home) {
            Ok(creds) => creds,
            Err(error) => {
                tracing::warn!(%error, "读取 ChatGPT 凭证失败，按未登录处理");
                None
            }
        };

        let Some(creds) = creds else {
            return ChatgptAuthStatus {
                logged_in: false,
                email: None,
                account_id_masked: None,
                plan_type: None,
                token_state: ChatgptTokenState::LoggedOut,
                reauth_reason: None,
                login_pending,
            };
        };

        let now = now_unix();
        let token_state = if creds.reauth_required {
            ChatgptTokenState::ReauthRequired
        } else if creds.expires_at > now.saturating_add(REFRESH_WINDOW_SECS) {
            ChatgptTokenState::Valid
        } else if creds.expires_at > now {
            ChatgptTokenState::Expiring
        } else {
            ChatgptTokenState::Expired
        };

        ChatgptAuthStatus {
            logged_in: !creds.reauth_required,
            email: creds.email.clone(),
            account_id_masked: creds
                .account_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
                .map(mask_account_id),
            plan_type: creds.plan_type.clone(),
            token_state,
            // 只有真的需要重新登录时才把原因露出去，避免历史上的旧标记误导。
            reauth_reason: creds
                .reauth_required
                .then(|| {
                    creds
                        .reauth_reason
                        .clone()
                        .filter(|reason| !reason.is_empty())
                })
                .flatten(),
            login_pending,
        }
    }

    // ---- 登录生命周期 -------------------------------------------------------

    /// 发起一次登录：取消旧的待完成会话 → 尽量绑定回调监听 → 生成 PKCE。
    ///
    /// 绑定失败（例如 1455 被 Codex CLI 占着）**不算失败**：`callback_listening`
    /// 为 `false`，用户改为手动粘贴回调链接。
    pub async fn start_login(&self) -> anyhow::Result<LoginStartOutcome> {
        self.cancel_login(None).await;

        let verifier = generate_code_verifier();
        let state = generate_state();
        let session_id = uuid::Uuid::new_v4().to_string();

        let bound = match bind_callback_listener(self.callback_port).await {
            Ok(bound) => Some(bound),
            Err(error) => {
                tracing::warn!(
                    port = self.callback_port,
                    %error,
                    "ChatGPT 回调监听绑定失败，改用手动粘贴回调链接"
                );
                None
            }
        };

        let redirect_uri = bound
            .as_ref()
            .map(|bound| bound.redirect_uri())
            .unwrap_or_else(|| REDIRECT_URI.to_string());
        let auth_url =
            build_authorize_url_with_redirect(&code_challenge(&verifier), &state, &redirect_uri);

        let (cancel_tx, cancel_rx) = oneshot::channel();
        *self.pending_login.lock().await = Some(PendingLogin {
            session_id: session_id.clone(),
            verifier,
            state: state.clone(),
            redirect_uri,
            cancel_tx: Some(cancel_tx),
        });

        let callback_listening = match bound {
            Some(bound) => {
                let (done_tx, done_rx) = oneshot::channel();
                *self.listener_done.lock().await = Some(done_rx);

                let ctx = self.ctx.clone();
                let refresh_mutex = self.refresh_mutex.clone();
                let pending_login = self.pending_login.clone();
                let session_id = session_id.clone();
                tokio::spawn(async move {
                    let outcome = bound.serve_one(&state, cancel_rx, CALLBACK_TIMEOUT).await;
                    // 保证任务退出时才 drop：`listener_done` 因此成为「端口已还」的信号。
                    let _done = done_tx;
                    match outcome {
                        CallbackOutcome::Code { code } => {
                            match complete_login(
                                &ctx,
                                &refresh_mutex,
                                &pending_login,
                                &session_id,
                                &code,
                                Some(&state),
                            )
                            .await
                            {
                                Ok(creds) => warm_up_model_catalog(&ctx, &creds).await,
                                Err(error) => {
                                    tracing::warn!(%error, "ChatGPT 回调登录未能完成");
                                }
                            }
                        }
                        CallbackOutcome::TimedOut => {
                            tracing::info!("ChatGPT 回调监听超时，已释放端口");
                            clear_pending_login(&pending_login, &session_id).await;
                        }
                        CallbackOutcome::Cancelled => {}
                        CallbackOutcome::Failed(message) => {
                            tracing::warn!(%message, "ChatGPT 回调监听异常退出");
                            clear_pending_login(&pending_login, &session_id).await;
                        }
                    }
                });
                true
            }
            None => false,
        };

        Ok(LoginStartOutcome {
            session_id,
            auth_url,
            callback_listening,
        })
    }

    /// 用用户粘贴的回调输入完成登录（回调监听没绑上时的兜底路径）。
    ///
    /// 校验失败的三种情况：输入里没有授权码、`state` 与待完成登录不一致、会话
    /// id 对不上（或根本没有进行中的登录）。校验失败不会换码，也不会动磁盘。
    pub async fn submit_callback(
        &self,
        session_id: &str,
        callback_input: &str,
    ) -> anyhow::Result<ChatgptAuthStatus> {
        let parsed = parse_callback_input(callback_input).map_err(anyhow::Error::msg)?;
        complete_login(
            &self.ctx,
            &self.refresh_mutex,
            &self.pending_login,
            session_id,
            &parsed.code,
            parsed.state.as_deref(),
        )
        .await?;
        // 换码成功会丢弃取消通道；等监听任务退完，端口才算真的还回去。
        self.await_listener_shutdown().await;
        Ok(self.status().await)
    }

    /// 取消进行中的登录并释放回调端口；返回是否真的取消了一个会话。
    pub async fn cancel_login(&self, session_id: Option<&str>) -> bool {
        let taken = {
            let mut guard = self.pending_login.lock().await;
            match guard.as_ref() {
                Some(pending) if session_id.is_none_or(|want| want == pending.session_id) => {
                    guard.take()
                }
                _ => None,
            }
        };
        match taken {
            Some(pending) => {
                pending.cancel();
                self.await_listener_shutdown().await;
                true
            }
            None => false,
        }
    }

    /// 退出登录：取消待完成登录 + 删凭证文件；返回是否删掉了文件。
    ///
    /// 删除走与刷新同样的两级锁（进程内锁 → `flock`）：否则一个正在飞的刷新会
    /// 在删掉文件之后把凭证写回来，已经退出的会话就复活了。
    pub async fn logout(&self) -> bool {
        // 先取消登录再取锁：监听任务可能正卡在等刷新锁上，不能握着锁等它退出。
        self.cancel_login(None).await;

        let _in_process = self.refresh_mutex.lock().await;
        // 跨进程锁拿不到时只记告警：用户要退出的意图优先，本实例的刷新仍被上面
        // 那把进程内锁挡着。
        let lock = match acquire_file_lock(self.ctx.home.clone()).await {
            Ok(lock) => Some(lock),
            Err(error) => {
                tracing::warn!(%error, "获取 ChatGPT 凭证锁失败，仍尝试删除凭证");
                None
            }
        };
        let deleted = match delete_credentials(&self.ctx.home) {
            Ok(existed) => existed,
            Err(error) => {
                tracing::warn!(%error, "删除 ChatGPT 凭证失败");
                false
            }
        };
        drop(lock);
        deleted
    }

    // ---- 模型目录 ----------------------------------------------------------

    /// 拉取可用模型目录；未登录、上游失败或空目录都回退到内置清单。
    pub async fn list_models(&self) -> ChatgptModelsOutcome {
        let fetched = match self.get_token(None).await {
            Ok(token) => {
                fetch_chatgpt_models(
                    &self.ctx.api_base_url,
                    &token.access_token,
                    token.account_id.as_deref(),
                    DEFAULT_CLIENT_VERSION,
                )
                .await
            }
            Err(error) => Err(error.to_string()),
        };

        match fetched {
            // 空目录对用户和对失败一样没用，同样回退到内置清单。
            Ok(models) if !models.is_empty() => ChatgptModelsOutcome {
                models,
                is_fallback: false,
            },
            Ok(_) => fallback_models_outcome(),
            Err(error) => {
                tracing::warn!(%error, "拉取 ChatGPT 模型目录失败，使用内置清单");
                fallback_models_outcome()
            }
        }
    }

    // ---- 令牌获取 ----------------------------------------------------------

    /// 取一个可用访问令牌。
    ///
    /// 无锁快路径：磁盘上的令牌还新鲜、且不是刚被 401 拒绝的那个，直接返回。
    /// 否则进慢路径：两级锁 → 双重检查 → 只有确实需要才刷新。
    async fn token_for(
        &self,
        failed_access_token: Option<&str>,
    ) -> Result<ChatgptAccessToken, ProviderError> {
        let now = now_unix();
        match self.load_credentials_for_token()? {
            Some(creds) if creds.reauth_required => return Err(reauth_required_error()),
            Some(creds) if is_usable(&creds, now, failed_access_token) => {
                return Ok(creds.to_access_token());
            }
            Some(_) => {}
            None => return Err(not_logged_in_error()),
        }

        let _in_process = self.refresh_mutex.lock().await;
        let lock = acquire_file_lock(self.ctx.home.clone())
            .await
            .map_err(|error| ProviderError::Server(format!("ChatGPT 凭证锁不可用: {error}")))?;

        let result = self.refresh_locked(now_unix(), failed_access_token).await;
        // 显式释放跨进程锁；`flock` 也在 fd 关闭时释放，这里不依赖顺序。
        drop(lock);
        result
    }

    /// 已持有两级锁时执行刷新（含锁内重读磁盘的双重检查）。
    async fn refresh_locked(
        &self,
        now: u64,
        failed_access_token: Option<&str>,
    ) -> Result<ChatgptAccessToken, ProviderError> {
        let creds = match self.load_credentials_for_token()? {
            Some(creds) => creds,
            None => return Err(not_logged_in_error()),
        };
        if creds.reauth_required {
            return Err(reauth_required_error());
        }
        // 双重检查：别的会话或进程可能刚刷完，直接用它的成果，不再打 /oauth/token。
        if is_usable(&creds, now, failed_access_token) {
            return Ok(creds.to_access_token());
        }

        match refresh_oauth_token(
            &self.ctx.token_url,
            &self.ctx.client_id,
            &creds.refresh_token,
        )
        .await
        {
            Ok(tokens) => {
                if tokens.refresh_token.is_none() {
                    tracing::warn!(
                        "ChatGPT 刷新没有返回新的 refresh_token，沿用旧值（授权链未被轮换）"
                    );
                }
                let updated = ChatgptCredentials::from_tokens(Some(&creds), &tokens, now);
                save_credentials_atomic(&self.ctx.home, &updated).map_err(|error| {
                    ProviderError::Server(format!("保存 ChatGPT 凭证失败: {error}"))
                })?;
                Ok(updated.to_access_token())
            }
            Err(OAuthRefreshError::Permanent { code, .. }) => {
                // 授权链已死：把标记落盘，后续调用不再重试，用户必须重新登录。
                let mut stale = creds;
                stale.reauth_required = true;
                stale.reauth_reason = Some(code.clone());
                stale.updated_at = now;
                if let Err(error) = save_credentials_atomic(&self.ctx.home, &stale) {
                    tracing::warn!(%error, "写入 ChatGPT 重新登录标记失败");
                }
                tracing::warn!(reason = %code, "ChatGPT 刷新被永久拒绝，需要重新登录");
                Err(reauth_required_error())
            }
            Err(OAuthRefreshError::Transient(message)) => {
                // 不写盘：凭证保持可用状态，下次请求还能再试。
                Err(transient_refresh_error(&message))
            }
        }
    }

    fn load_credentials_for_token(&self) -> Result<Option<ChatgptCredentials>, ProviderError> {
        load_credentials(&self.ctx.home).map_err(|error| match error {
            CredentialsError::Io(error) => {
                ProviderError::Server(format!("读取 ChatGPT 凭证失败: {error}"))
            }
            // 坏文件只能靠重新登录修好：报成 Auth，别让它当成可重试的抖动。
            CredentialsError::Corrupt => ProviderError::Auth(NOT_LOGGED_IN_MESSAGE.to_string()),
        })
    }

    async fn await_listener_shutdown(&self) {
        let done = self.listener_done.lock().await.take();
        if let Some(done) = done {
            let _ = tokio::time::timeout(LISTENER_SHUTDOWN_TIMEOUT, done).await;
        }
    }
}

/// 手写 `#[async_trait]` 对 `TokenProvider::get_token` 的展开。
///
/// 本 crate 的 `async-trait` 只是 dev-dependency，而生产依赖里不允许新增它，
/// 所以这里直接给出等价的 `Pin<Box<dyn Future + Send>>` 签名。
impl TokenProvider for ChatgptTokenManager {
    fn get_token<'life0, 'life1, 'async_trait>(
        &'life0 self,
        failed_access_token: Option<&'life1 str>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<ChatgptAccessToken, ProviderError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.token_for(failed_access_token).await })
    }
}

/// 进程内按实例目录共享的管理器（同一 home ⇒ 同一个 `Arc`，因此共用同一把
/// 进程内刷新锁）。缓存持弱引用：没人用了自然回收。
pub fn shared_token_manager(home: &Path) -> Arc<ChatgptTokenManager> {
    static REGISTRY: OnceLock<StdMutex<HashMap<PathBuf, Weak<ChatgptTokenManager>>>> =
        OnceLock::new();

    let registry = REGISTRY.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = home.to_path_buf();
    if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    // 顺手清掉已经没人持有的条目，免得注册表跟着历史 home 一直涨。
    guard.retain(|_, entry| entry.strong_count() > 0);
    let manager = ChatgptTokenManager::new(key.clone());
    guard.insert(key, Arc::downgrade(&manager));
    manager
}

/// 解析实例目录（`$YI_AGENT_HOME`，否则 `$HOME/.yi-agent`）。
///
/// 两个环境变量都缺失时返回清晰错误，而不是猜一个位置写凭证。
pub fn resolve_instance_home() -> anyhow::Result<PathBuf> {
    resolve_home_from(yi_agent_paths::instance_home())
}

fn resolve_home_from(home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    home.ok_or_else(|| {
        anyhow::anyhow!(
            "无法定位 yi-agent 实例目录：请设置 YI_AGENT_HOME 或 HOME 环境变量（ChatGPT 凭证存放在 <实例目录>/chatgpt-oauth.json）"
        )
    })
}

// ---- 登录完成 -------------------------------------------------------------

/// 用待完成登录的 `code_verifier` 换码 → 解析 claims → 原子落盘 → 清空待完成登录。
///
/// 会话校验（`session_id` 与 `state`）先做完才会发请求；换码失败时待完成登录
/// **保留**，用户可以改粘贴内容再试（例如网络抖动后重贴同一条链接）。
async fn complete_login(
    ctx: &LoginContext,
    refresh_mutex: &Arc<AsyncMutex<()>>,
    pending_login: &Arc<AsyncMutex<Option<PendingLogin>>>,
    session_id: &str,
    code: &str,
    state: Option<&str>,
) -> anyhow::Result<ChatgptCredentials> {
    let (verifier, redirect_uri) = {
        let guard = pending_login.lock().await;
        let pending = guard
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("没有进行中的 ChatGPT 登录，请重新发起登录"))?;
        if pending.session_id != session_id {
            anyhow::bail!("ChatGPT 登录会话已过期或不匹配，请重新发起登录");
        }
        if let Some(state) = state
            && state != pending.state
        {
            anyhow::bail!("ChatGPT 回调 state 不匹配，已拒绝本次登录");
        }
        (pending.verifier.clone(), pending.redirect_uri.clone())
    };

    let tokens = exchange_authorization_code(
        &ctx.token_url,
        &ctx.client_id,
        code,
        &verifier,
        &redirect_uri,
    )
    .await
    .map_err(|message| anyhow::anyhow!("ChatGPT 授权码兑换失败: {message}"))?;

    let now = now_unix();
    // 新登录**不继承**磁盘上的旧凭证：换账号登录时旧账号的 email / account_id /
    // plan_type / id_token / refresh_token 一个都不许混进来（只有刷新才谈「沿用」）。
    let creds = ChatgptCredentials::from_tokens(None, &tokens, now);

    // 落盘走与刷新同样的两级锁（进程内锁 → `flock`）：否则一个在飞的刷新会在新
    // 凭证落盘之后用旧账号的令牌把它盖掉。锁在 `clear_pending_login` 之前释放，
    // 这样取消监听任务时不会握着刷新锁。
    {
        let _in_process = refresh_mutex.lock().await;
        let _lock = acquire_file_lock(ctx.home.clone())
            .await
            .context("获取 ChatGPT 凭证锁失败")?;
        save_credentials_atomic(&ctx.home, &creds).context("保存 ChatGPT 凭证失败")?;
    }

    // 落盘成功才清空待完成登录（同时丢弃取消通道，监听任务随之退出）。
    clear_pending_login(pending_login, session_id).await;
    Ok(creds)
}

/// 清掉指定会话的待完成登录（会话不匹配则不动手）。
async fn clear_pending_login(
    pending_login: &Arc<AsyncMutex<Option<PendingLogin>>>,
    session_id: &str,
) {
    let mut guard = pending_login.lock().await;
    if guard
        .as_ref()
        .is_some_and(|pending| pending.session_id == session_id)
    {
        guard.take();
    }
}

/// 登录完成后的探活：拉一次模型目录，把连接池预热起来，失败无所谓。
async fn warm_up_model_catalog(ctx: &LoginContext, creds: &ChatgptCredentials) {
    if let Err(error) = fetch_chatgpt_models(
        &ctx.api_base_url,
        &creds.access_token,
        creds.account_id.as_deref(),
        DEFAULT_CLIENT_VERSION,
    )
    .await
    {
        tracing::debug!(%error, "ChatGPT 登录后的模型目录探活失败（不影响登录结果）");
    }
}

// ---- 跨进程文件锁 ---------------------------------------------------------

/// `chatgpt-oauth.lock` 上的排他锁守卫；drop 即释放（`flock` 随 fd 关闭解锁）。
pub(crate) struct CredentialLock {
    _file: std::fs::File,
}

/// 取 `<instance_home>/chatgpt-oauth.lock` 的 `LOCK_EX`；等待有上限。
///
/// 阻塞调用，必须在 `spawn_blocking` 里跑。
pub(crate) fn acquire_credential_lock(home: &Path) -> anyhow::Result<CredentialLock> {
    std::fs::create_dir_all(home)
        .with_context(|| format!("创建实例目录失败: {}", home.display()))?;
    let path = super::store::lock_file_path(home);

    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .with_context(|| format!("打开 ChatGPT 凭证锁失败: {}", path.display()))?;

    let deadline = Instant::now() + LOCK_WAIT_LIMIT;
    loop {
        if try_lock_exclusive(&file)? {
            return Ok(CredentialLock { _file: file });
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "等待 ChatGPT 凭证锁超时（{}s）：另一个本应用进程正在刷新令牌",
                LOCK_WAIT_LIMIT.as_secs()
            );
        }
        std::thread::sleep(LOCK_RETRY_INTERVAL);
    }
}

/// 取 `<instance_home>/chatgpt-oauth.lock` 的 `flock`：阻塞部分放在
/// `spawn_blocking` 里，别卡住异步运行时。
async fn acquire_file_lock(home: PathBuf) -> anyhow::Result<CredentialLock> {
    tokio::task::spawn_blocking(move || acquire_credential_lock(&home))
        .await
        .map_err(|error| anyhow::anyhow!("等待 ChatGPT 凭证锁的任务异常: {error}"))?
}

/// 非阻塞试锁：`Ok(false)` 表示锁被别人拿着。
fn try_lock_exclusive(file: &std::fs::File) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd as _;

        // SAFETY: `file` 持有有效且未关闭的 fd，调用期间不会失效；`flock` 没有
        // 内存安全前置条件。
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            // 被信号打断或被别人持有：都算「这次没拿到」。
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted => Ok(false),
            _ => Err(error),
        }
    }
    #[cfg(not(unix))]
    {
        match file.try_lock() {
            Ok(()) => Ok(true),
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

// ---- 小工具 ---------------------------------------------------------------

/// 令牌还新鲜、且不是刚被 401 拒绝的那个。
fn is_usable(creds: &ChatgptCredentials, now: u64, failed_access_token: Option<&str>) -> bool {
    creds.expires_at > now.saturating_add(REFRESH_WINDOW_SECS)
        && failed_access_token != Some(creds.access_token.as_str())
}

fn reauth_required_error() -> ProviderError {
    ProviderError::Auth(REAUTH_REQUIRED_MESSAGE.to_string())
}

fn not_logged_in_error() -> ProviderError {
    ProviderError::Auth(NOT_LOGGED_IN_MESSAGE.to_string())
}

/// 临时刷新失败：上游 HTTP 层面的归 `Server`，连接层面的归 `Network`，都可重试。
fn transient_refresh_error(message: &str) -> ProviderError {
    let detail = format!("ChatGPT 令牌刷新失败: {message}");
    if message.contains("with HTTP") {
        ProviderError::Server(detail)
    } else {
        ProviderError::Network(detail)
    }
}

fn fallback_models_outcome() -> ChatgptModelsOutcome {
    ChatgptModelsOutcome {
        models: fallback_chatgpt_models(),
        is_fallback: true,
    }
}

/// 账号 id 脱敏：`…` + 末 4 位；4 个字符以内一律 `***`。
fn mask_account_id(account_id: &str) -> String {
    let chars: Vec<char> = account_id.trim().chars().collect();
    if chars.len() > 4 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("…{tail}")
    } else {
        "***".to_string()
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt_oauth::pkce::{CLIENT_ID, code_challenge};
    use crate::chatgpt_oauth::store::{
        credentials_path, fake_jwt, load_credentials, lock_file_path, save_credentials_atomic,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use yi_agent_core::ProviderError;
    use yi_agent_llm::chatgpt::TokenProvider;

    // ---- 测试脚手架 ---------------------------------------------------------

    fn access_token_with_claims() -> String {
        fake_jwt(json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_1234567890",
                "chatgpt_plan_type": "plus"
            },
            "https://api.openai.com/profile": { "email": "user@example.com" }
        }))
    }

    fn expired_credentials() -> ChatgptCredentials {
        ChatgptCredentials {
            version: 1,
            access_token: "tok_expired".into(),
            refresh_token: "rt_old_1".into(),
            id_token: None,
            expires_at: 100,
            account_id: Some("acct_1".into()),
            email: Some("a@b.com".into()),
            plan_type: Some("plus".into()),
            reauth_required: false,
            reauth_reason: None,
            updated_at: 100,
        }
    }

    fn fresh_credentials() -> ChatgptCredentials {
        ChatgptCredentials {
            access_token: "tok_fresh".into(),
            expires_at: now_unix() + 3600,
            updated_at: now_unix(),
            ..expired_credentials()
        }
    }

    /// 管理器永远绑临时端口：跑单测的机器上 1455 可能被真正的 Codex CLI 占着。
    fn manager(home: &std::path::Path, server: &MockServer) -> Arc<ChatgptTokenManager> {
        Arc::new(
            ChatgptTokenManager::with_endpoints(
                home.to_path_buf(),
                format!("{}/oauth/token", server.uri()),
                server.uri(),
            )
            .with_callback_port(0),
        )
    }

    async fn mount_token_endpoint(server: &MockServer, response: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(server)
            .await;
    }

    fn auth_url_params(auth_url: &str) -> HashMap<String, String> {
        url::Url::parse(auth_url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn callback_port(auth_url: &str) -> u16 {
        let redirect = auth_url_params(auth_url)["redirect_uri"].clone();
        url::Url::parse(&redirect).unwrap().port().unwrap()
    }

    async fn send_raw(port: u16, target: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request =
            format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[derive(Clone, Copy)]
    enum CallbackStyle {
        CodeHashState,
        BareCode,
    }

    async fn wait_for_logged_in(mgr: &ChatgptTokenManager) -> ChatgptAuthStatus {
        for _ in 0..250 {
            let status = mgr.status().await;
            if status.logged_in && !status.login_pending {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("login did not complete in time");
    }

    // ---- 令牌获取与并发刷新 --------------------------------------------------

    #[tokio::test]
    async fn concurrent_refresh_calls_upstream_only_once() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                // 给在飞的那次刷新一点时间：其余 9 个调用必须真的堵在锁上，
                // 走锁内双重检查，而不是顺着快路径各刷一次。
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(30))
                    .set_body_json(json!({
                        "access_token": "eyJhbGciOiJub25lIn0.e30.sig",
                        "refresh_token": "rt_new_2",
                        "expires_in": 3600
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let expired = ChatgptCredentials {
            version: 1,
            access_token: "tok_expired".into(),
            refresh_token: "rt_old_1".into(),
            id_token: None,
            expires_at: 100, // already expired
            account_id: Some("acct_1".into()),
            email: Some("a@b.com".into()),
            plan_type: Some("plus".into()),
            reauth_required: false,
            reauth_reason: None,
            updated_at: 100,
        };
        save_credentials_atomic(tmp.path(), &expired).unwrap();

        let mgr = Arc::new(ChatgptTokenManager::with_endpoints(
            tmp.path().to_path_buf(),
            format!("{}/oauth/token", server.uri()),
            server.uri(),
        ));
        let mut handles = Vec::new();
        for _ in 0..10 {
            let m = mgr.clone();
            handles.push(tokio::spawn(
                async move { m.get_token(None).await.unwrap() },
            ));
        }
        for h in handles {
            let tok = h.await.unwrap();
            assert_eq!(tok.access_token, "eyJhbGciOiJub25lIn0.e30.sig");
        }

        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests.len(),
            1,
            "rotating refresh tokens must be sent exactly once"
        );
    }

    /// 两个管理器实例各有自己的进程内锁：能只换一次令牌，靠的只能是
    /// `chatgpt-oauth.lock` 的 `flock` 加锁内重读（等价于两个进程同时刷新）。
    #[tokio::test]
    async fn two_manager_instances_on_the_same_home_serialize_through_the_file_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                // 同上：让第二个实例真的堵在 `flock` 上，才能验到锁内重读。
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(30))
                    .set_body_json(json!({
                        "access_token": "tok_refreshed",
                        "refresh_token": "rt_new_2",
                        "expires_in": 3600
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let first = manager(tmp.path(), &server);
        let second = manager(tmp.path(), &server);
        let (left, right) = tokio::join!(async { first.get_token(None).await.unwrap() }, async {
            second.get_token(None).await.unwrap()
        },);

        assert_eq!(left.access_token, "tok_refreshed");
        assert_eq!(right.access_token, "tok_refreshed");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "the flock + double-check must collapse the second refresh"
        );
        assert!(
            lock_file_path(tmp.path()).exists(),
            "refreshing must leave the flock file behind (stable inode)"
        );
    }

    #[tokio::test]
    async fn fresh_credentials_are_returned_without_any_network_call() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let token = manager(tmp.path(), &server).get_token(None).await.unwrap();
        assert_eq!(token.access_token, "tok_fresh");
        assert_eq!(token.account_id.as_deref(), Some("acct_1"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_access_token_forces_a_refresh_even_when_fresh() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({ "access_token": "tok_refreshed", "refresh_token": "rt_new", "expires_in": 3600 }),
        )
        .await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        let token = mgr.get_token(Some("tok_fresh")).await.unwrap();
        assert_eq!(token.access_token, "tok_refreshed");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.refresh_token, "rt_new");
        assert!(saved.expires_at > now_unix() + 300);
    }

    #[tokio::test]
    async fn a_failed_access_token_for_a_different_token_keeps_the_fresh_one() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let token = manager(tmp.path(), &server)
            .get_token(Some("tok_some_other"))
            .await
            .unwrap();
        assert_eq!(token.access_token, "tok_fresh");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_rotates_and_persists_the_new_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({
                "access_token": access_token_with_claims(),
                "refresh_token": "rt_new",
                "expires_in": 3600
            }),
        )
        .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let token = manager(tmp.path(), &server).get_token(None).await.unwrap();
        assert_eq!(token.access_token, access_token_with_claims());

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.refresh_token, "rt_new");
        assert_eq!(saved.account_id.as_deref(), Some("acct_1234567890"));
        assert_eq!(saved.email.as_deref(), Some("user@example.com"));
        assert_eq!(saved.plan_type.as_deref(), Some("plus"));
        assert!(!saved.reauth_required);
        assert!(saved.expires_at > now_unix() + 3000);
        assert!(saved.updated_at >= now_unix() - 5);

        // 刷新请求体必须是 spec §4.2.4 的 JSON 形状。
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["grant_type"], "refresh_token");
        assert_eq!(body["refresh_token"], "rt_old_1");
        assert_eq!(body["client_id"], CLIENT_ID);
    }

    #[tokio::test]
    async fn refresh_keeps_the_old_refresh_token_when_upstream_omits_it() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({ "access_token": "tok_new", "expires_in": 3600 }),
        )
        .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        manager(tmp.path(), &server).get_token(None).await.unwrap();
        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.access_token, "tok_new");
        assert_eq!(saved.refresh_token, "rt_old_1");
    }

    #[tokio::test]
    async fn permanent_refresh_failure_persists_reauth_required() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "refresh_token_reused",
                "error_description": "refresh token has already been rotated"
            })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let err = manager(tmp.path(), &server)
            .get_token(None)
            .await
            .unwrap_err();
        match &err {
            ProviderError::Auth(message) => assert_eq!(
                message, "ChatGPT 登录已失效，请在设置中重新登录",
                "the user-facing message is part of the contract"
            ),
            other => panic!("expected Auth, got {other:?}"),
        }
        let rendered = err.to_string();
        assert!(!rendered.contains("rt_old_1"), "token leaked: {rendered}");

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert!(saved.reauth_required);
        assert_eq!(saved.reauth_reason.as_deref(), Some("refresh_token_reused"));
        assert_eq!(
            saved.refresh_token, "rt_old_1",
            "the dead chain must stay on disk for diagnosis"
        );
    }

    #[tokio::test]
    async fn reauth_required_short_circuits_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mut creds = expired_credentials();
        creds.reauth_required = true;
        creds.reauth_reason = Some("refresh_token_reused".into());
        save_credentials_atomic(tmp.path(), &creds).unwrap();

        let err = manager(tmp.path(), &server)
            .get_token(None)
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::Auth(_)), "{err:?}");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "a dead chain must not be retried"
        );
    }

    #[tokio::test]
    async fn transient_refresh_failure_stays_retryable_and_never_marks_reauth() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(503).set_body_json(json!({
                "error": "server_error"
            })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        for _ in 0..2 {
            let err = mgr.get_token(None).await.unwrap_err();
            assert!(
                matches!(err, ProviderError::Server(_) | ProviderError::Network(_)),
                "transient failures must stay retryable, got {err:?}"
            );
        }
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "a transient failure must leave the credentials refreshable"
        );
        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert!(!saved.reauth_required);
        assert_eq!(saved.reauth_reason, None);
        assert_eq!(saved.refresh_token, "rt_old_1");
    }

    #[tokio::test]
    async fn get_token_reports_auth_when_logged_out_or_the_file_is_corrupt() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);

        let err = mgr.get_token(None).await.unwrap_err();
        assert!(matches!(err, ProviderError::Auth(_)), "{err:?}");

        std::fs::write(
            credentials_path(tmp.path()),
            r#"{"access_token":"at_secret_value","refresh_token":7}"#,
        )
        .unwrap();
        let err = mgr.get_token(None).await.unwrap_err();
        match &err {
            ProviderError::Auth(message) => {
                assert!(!message.contains("at_secret_value"), "{message}");
            }
            other => panic!("expected Auth for an unreadable file, got {other:?}"),
        }
    }

    // ---- status ------------------------------------------------------------

    #[tokio::test]
    async fn status_reports_logged_out_without_a_credential_file() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let status = manager(tmp.path(), &server).status().await;
        assert_eq!(
            status,
            ChatgptAuthStatus {
                logged_in: false,
                email: None,
                account_id_masked: None,
                plan_type: None,
                token_state: ChatgptTokenState::LoggedOut,
                reauth_reason: None,
                login_pending: false,
            }
        );
        assert_eq!(status.token_state.as_str(), "logged_out");
    }

    #[tokio::test]
    async fn status_masks_the_account_id_and_classifies_the_token_state() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);
        let now = now_unix();

        // 别拿 `now` 的紧边界做「未过期」用例：`status()` 读的是真实墙钟，这个
        // 循环每轮都要落盘再读回，一旦跨过整秒，`now + 1` 就会被判成 Expired
        // （实测偶发 1s 竞态）。取窗口内部值（`now + 60`）覆盖 Expiring 即可。
        let cases = [
            (now + 3600, ChatgptTokenState::Valid),
            (now + 300, ChatgptTokenState::Expiring),
            (now + 60, ChatgptTokenState::Expiring),
            (now, ChatgptTokenState::Expired),
            (now - 10, ChatgptTokenState::Expired),
        ];
        for (expires_at, expected) in cases {
            let creds = ChatgptCredentials {
                expires_at,
                account_id: Some("acct_1234567890".into()),
                ..expired_credentials()
            };
            save_credentials_atomic(tmp.path(), &creds).unwrap();

            let status = mgr.status().await;
            assert_eq!(status.token_state, expected, "expires_at={expires_at}");
            assert_eq!(status.token_state.as_str(), expected.as_str());
            assert!(status.logged_in);
            assert_eq!(status.account_id_masked.as_deref(), Some("…7890"));
            assert_eq!(status.email.as_deref(), Some("a@b.com"));
            assert_eq!(status.plan_type.as_deref(), Some("plus"));
            let rendered = format!("{status:?}");
            assert!(!rendered.contains("tok_expired"), "leaked: {rendered}");
            assert!(!rendered.contains("rt_old_1"), "leaked: {rendered}");
            assert!(!rendered.contains("acct_1234567890"), "leaked: {rendered}");
        }
    }

    #[tokio::test]
    async fn status_reports_reauth_required_and_short_account_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let creds = ChatgptCredentials {
            account_id: Some("abc".into()),
            reauth_required: true,
            reauth_reason: Some("refresh_token_reused".into()),
            ..fresh_credentials()
        };
        save_credentials_atomic(tmp.path(), &creds).unwrap();

        let status = manager(tmp.path(), &server).status().await;
        assert!(!status.logged_in);
        assert_eq!(status.token_state, ChatgptTokenState::ReauthRequired);
        assert_eq!(status.token_state.as_str(), "reauth_required");
        assert_eq!(status.account_id_masked.as_deref(), Some("***"));
        assert_eq!(
            status.reauth_reason.as_deref(),
            Some("refresh_token_reused")
        );
    }

    // ---- 登录生命周期 -------------------------------------------------------

    #[tokio::test]
    async fn new_uses_the_production_endpoints() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = ChatgptTokenManager::new(tmp.path().to_path_buf());
        assert_eq!(mgr.home(), tmp.path());
        assert_eq!(mgr.token_url(), "https://auth.openai.com/oauth/token");
        assert_eq!(mgr.api_base_url(), "https://chatgpt.com/backend-api/codex");
        assert!(!mgr.status().await.logged_in);
    }

    #[tokio::test]
    async fn start_login_binds_an_ephemeral_port_and_builds_a_full_authorize_url() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);

        let outcome = mgr.start_login().await.unwrap();
        assert!(outcome.callback_listening);
        assert!(!outcome.session_id.is_empty());
        assert!(
            outcome
                .auth_url
                .starts_with("https://auth.openai.com/oauth/authorize?")
        );

        let params = auth_url_params(&outcome.auth_url);
        let port = callback_port(&outcome.auth_url);
        let expected_redirect = format!("http://localhost:{port}/auth/callback");
        assert_ne!(port, 0);
        assert_ne!(port, 1455, "unit tests must never bind the product port");
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some(expected_redirect.as_str())
        );
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(params.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            params.get("originator").map(String::as_str),
            Some("codex_cli_rs")
        );
        assert_eq!(
            params.get("state").map(String::len),
            Some(43),
            "state must be 32 random bytes base64url"
        );

        let status = mgr.status().await;
        assert!(status.login_pending);
        assert!(!status.logged_in);
        assert!(mgr.cancel_login(Some(&outcome.session_id)).await);
    }

    #[tokio::test]
    async fn submit_callback_exchanges_the_code_with_the_pending_verifier() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({
                "access_token": access_token_with_claims(),
                "refresh_token": "rt_login",
                "id_token": fake_jwt(json!({ "sub": "u1" })),
                "expires_in": 3600
            }),
        )
        .await;
        let mgr = manager(tmp.path(), &server);

        let outcome = mgr.start_login().await.unwrap();
        let params = auth_url_params(&outcome.auth_url);
        let state = params["state"].clone();
        let port = callback_port(&outcome.auth_url);

        let callback = format!("http://localhost:{port}/auth/callback?code=the_code&state={state}");
        let status = mgr
            .submit_callback(&outcome.session_id, &callback)
            .await
            .unwrap();

        assert!(status.logged_in);
        assert!(!status.login_pending);
        assert_eq!(status.email.as_deref(), Some("user@example.com"));
        assert_eq!(status.plan_type.as_deref(), Some("plus"));
        assert_eq!(status.account_id_masked.as_deref(), Some("…7890"));
        assert_eq!(status.token_state, ChatgptTokenState::Valid);

        // 换码表单必须带着与 authorize 请求匹配的 PKCE verifier。
        let requests = server.received_requests().await.unwrap();
        let body = String::from_utf8(requests[0].body.clone()).unwrap();
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(form.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert_eq!(form.get("code").map(String::as_str), Some("the_code"));
        let expected_redirect = format!("http://localhost:{port}/auth/callback");
        assert_eq!(
            form.get("redirect_uri").map(String::as_str),
            Some(expected_redirect.as_str())
        );
        assert_eq!(
            code_challenge(&form["code_verifier"]),
            params["code_challenge"],
            "the exchanged verifier must match the authorize challenge"
        );

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.refresh_token, "rt_login");
        assert_eq!(saved.access_token, access_token_with_claims());
        assert!(saved.expires_at > now_unix() + 3000);

        // 登录完成会关掉监听：端口必须还回系统。
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "the callback port must be released after submit_callback"
        );
    }

    #[tokio::test]
    async fn submit_callback_accepts_code_hash_state_and_a_bare_code() {
        for (label, style) in [
            ("code#state", CallbackStyle::CodeHashState),
            ("bare code", CallbackStyle::BareCode),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let server = MockServer::start().await;
            mount_token_endpoint(
                &server,
                json!({ "access_token": "tok_login", "refresh_token": "rt_login", "expires_in": 3600 }),
            )
            .await;
            let mgr = manager(tmp.path(), &server);
            let outcome = mgr.start_login().await.unwrap();
            let state = auth_url_params(&outcome.auth_url)["state"].clone();

            let input = match style {
                CallbackStyle::CodeHashState => format!("the_code#{state}"),
                CallbackStyle::BareCode => "the_code".to_string(),
            };
            let status = mgr
                .submit_callback(&outcome.session_id, &input)
                .await
                .unwrap_or_else(|error| panic!("{label} input rejected: {error}"));
            assert!(status.logged_in, "{label}");
        }
    }

    /// 端口被占（现实里就是 Codex CLI 占着 1455）时不能报错，而是降级为手动粘贴。
    #[tokio::test]
    async fn a_busy_callback_port_degrades_to_manual_paste_instead_of_failing() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        // 先占住一个临时端口，再让管理器去绑同一个端口。
        let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let busy_port = occupied.local_addr().unwrap().port();
        let mgr = Arc::new(
            ChatgptTokenManager::with_endpoints(
                tmp.path().to_path_buf(),
                format!("{}/oauth/token", server.uri()),
                server.uri(),
            )
            .with_callback_port(busy_port),
        );

        let outcome = mgr.start_login().await.unwrap();
        assert!(
            !outcome.callback_listening,
            "a busy port must degrade, not fail"
        );
        let params = auth_url_params(&outcome.auth_url);
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some(REDIRECT_URI),
            "without a listener the authorize URL must use the product redirect URI"
        );
        assert!(mgr.status().await.login_pending);
        drop(occupied);

        // 手动粘贴路径照样能把登录走完。
        mount_token_endpoint(
            &server,
            json!({ "access_token": "tok_login", "refresh_token": "rt_login", "expires_in": 3600 }),
        )
        .await;
        let status = mgr
            .submit_callback(
                &outcome.session_id,
                &format!("the_code#{}", params["state"]),
            )
            .await
            .unwrap();
        assert!(status.logged_in);
        assert!(!status.login_pending);
    }

    #[tokio::test]
    async fn submit_callback_rejects_a_state_mismatch_without_exchanging() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({ "access_token": "tok_login", "refresh_token": "rt_login", "expires_in": 3600 }),
        )
        .await;
        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();

        let err = mgr
            .submit_callback(&outcome.session_id, "the_code#wrong_state")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("state"), "{err}");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "a mismatched state must not be exchanged"
        );
        assert!(load_credentials(tmp.path()).unwrap().is_none());
        let status = mgr.status().await;
        assert!(status.login_pending, "the pending login stays retryable");
        assert!(!status.logged_in);
    }

    #[tokio::test]
    async fn submit_callback_rejects_unknown_sessions_and_garbage_input() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);

        // 没有发起过登录
        let err = mgr
            .submit_callback("session_1", "the_code")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("登录"), "{err}");

        let outcome = mgr.start_login().await.unwrap();
        let err = mgr
            .submit_callback("some_other_session", "the_code")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("登录"), "{err}");

        let err = mgr
            .submit_callback(&outcome.session_id, "   ")
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("the_code"), "{err}");

        assert!(server.received_requests().await.unwrap().is_empty());
        assert!(mgr.cancel_login(None).await);
    }

    #[tokio::test]
    async fn start_login_replaces_any_pending_login() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);

        let first = mgr.start_login().await.unwrap();
        let first_port = callback_port(&first.auth_url);
        let second = mgr.start_login().await.unwrap();

        assert_ne!(first.session_id, second.session_id);
        let err = mgr
            .submit_callback(&first.session_id, "the_code")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("登录"), "{err}");
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", first_port)).is_ok(),
            "the previous listener must have released its port"
        );
        assert!(mgr.cancel_login(Some(&second.session_id)).await);
    }

    #[tokio::test]
    async fn cancel_login_clears_the_pending_login_and_releases_the_port() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();
        let port = callback_port(&outcome.auth_url);

        assert!(mgr.cancel_login(Some(&outcome.session_id)).await);
        assert!(
            !mgr.status().await.login_pending,
            "a cancelled login is no longer pending"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "cancel must release the callback port"
        );
        assert!(!mgr.cancel_login(None).await, "nothing left to cancel");
    }

    #[tokio::test]
    async fn the_local_listener_completes_the_login_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({
                "access_token": access_token_with_claims(),
                "refresh_token": "rt_listener",
                "expires_in": 3600
            }),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{ "slug": "gpt-5.3-codex", "display_name": "GPT-5.3 Codex", "priority": 0 }]
            })))
            .mount(&server)
            .await;
        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();
        let state = auth_url_params(&outcome.auth_url)["state"].clone();
        let port = callback_port(&outcome.auth_url);

        let response = send_raw(port, &format!("/auth/callback?code=code_e2e&state={state}")).await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");

        let status = wait_for_logged_in(&mgr).await;
        assert_eq!(status.email.as_deref(), Some("user@example.com"));
        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.refresh_token, "rt_listener");
        assert!(saved.access_token == access_token_with_claims());

        // 监听器路径会顺带探活模型目录（失败无所谓）。
        for _ in 0..100 {
            let requests = server.received_requests().await.unwrap();
            if requests.iter().any(|r| r.url.path() == "/models") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let requests = server.received_requests().await.unwrap();
        assert!(
            requests.iter().any(|r| r.url.path() == "/models"),
            "the listener path warms the model catalog"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "the listener must release its port once the login is done"
        );
    }

    #[tokio::test]
    async fn the_listener_rejects_a_wrong_state_and_still_accepts_the_true_callback() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({ "access_token": "tok_login", "refresh_token": "rt_login", "expires_in": 3600 }),
        )
        .await;
        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();
        let state = auth_url_params(&outcome.auth_url)["state"].clone();
        let port = callback_port(&outcome.auth_url);

        let wrong = send_raw(port, "/auth/callback?code=code_evil&state=not_the_state").await;
        assert!(wrong.starts_with("HTTP/1.1 400"), "{wrong}");
        assert!(load_credentials(tmp.path()).unwrap().is_none());
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "a mismatched state must never reach /oauth/token"
        );

        let good = send_raw(port, &format!("/auth/callback?code=code_ok&state={state}")).await;
        assert!(good.starts_with("HTTP/1.1 200"), "{good}");
        let status = wait_for_logged_in(&mgr).await;
        assert!(status.logged_in);
    }

    #[tokio::test]
    async fn logout_deletes_the_credentials_and_cancels_a_pending_login() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();
        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();
        let port = callback_port(&outcome.auth_url);

        assert!(mgr.logout().await);
        assert!(!credentials_path(tmp.path()).exists());
        let status = mgr.status().await;
        assert!(!status.logged_in);
        assert_eq!(status.token_state, ChatgptTokenState::LoggedOut);
        assert!(!status.login_pending);
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "logout must release the callback port"
        );
        assert!(!mgr.logout().await, "second logout has nothing to delete");
    }

    // ---- 登录与刷新的竞态（review 第一轮） -----------------------------------

    /// 等一次刷新真的进到慢路径：`token_for` 先拿进程内锁、再在 `spawn_blocking`
    /// 里开 `chatgpt-oauth.lock`，所以锁文件一出现就说明这次刷新已经握着进程内锁
    /// 且网络请求在飞。只在全新 tempdir（锁文件还没被创建过）上有意义。
    async fn wait_for_refresh_in_flight(home: &std::path::Path) {
        for _ in 0..250 {
            if lock_file_path(home).exists() {
                // 文件是 `open(create)` 时出现的：让出一小会儿，等 HTTP 请求发出去。
                tokio::time::sleep(Duration::from_millis(30)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the refresh never reached the slow path");
    }

    fn previous_account_credentials() -> ChatgptCredentials {
        ChatgptCredentials {
            version: 1,
            access_token: access_token_with_claims(),
            refresh_token: "rt_account_a".into(),
            id_token: Some(fake_jwt(json!({ "sub": "account_a_sub" }))),
            expires_at: now_unix() + 3600,
            account_id: Some("acct_1234567890".into()),
            email: Some("user@example.com".into()),
            plan_type: Some("plus".into()),
            reauth_required: false,
            reauth_reason: None,
            updated_at: now_unix(),
        }
    }

    /// 换账号重新登录：新账号的令牌响应里没有 email / account_id / plan_type /
    /// id_token，磁盘上旧账号的值一个都不许混进新登录。
    #[tokio::test]
    async fn relogin_does_not_inherit_claims_from_the_previous_account() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        mount_token_endpoint(
            &server,
            json!({
                "access_token": "opaque_token_for_account_b",
                "refresh_token": "rt_account_b",
                "expires_in": 3600
            }),
        )
        .await;
        save_credentials_atomic(tmp.path(), &previous_account_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        let outcome = mgr.start_login().await.unwrap();
        let state = auth_url_params(&outcome.auth_url)["state"].clone();
        let status = mgr
            .submit_callback(&outcome.session_id, &format!("the_code#{state}"))
            .await
            .unwrap();

        assert!(status.logged_in);
        assert_eq!(
            status.email, None,
            "the previous account's email must not leak into the new login"
        );
        assert_eq!(status.account_id_masked, None);
        assert_eq!(status.plan_type, None);

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(saved.access_token, "opaque_token_for_account_b");
        assert_eq!(saved.refresh_token, "rt_account_b");
        assert_eq!(
            saved.email, None,
            "account A's email must not be merged into a new login"
        );
        assert_eq!(saved.account_id, None);
        assert_eq!(saved.plan_type, None);
        assert_eq!(saved.id_token, None);
    }

    /// 后台刷新在飞的时候点退出登录：刷新完成后不许把删掉的凭证写回来。
    #[tokio::test]
    async fn logout_racing_an_in_flight_refresh_leaves_no_credentials_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_json(json!({
                        "access_token": "tok_refreshed",
                        "refresh_token": "rt_new_2",
                        "expires_in": 3600
                    })),
            )
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        let refresher = {
            let m = mgr.clone();
            tokio::spawn(async move { m.get_token(None).await })
        };
        wait_for_refresh_in_flight(tmp.path()).await;

        // 刷新的网络请求还在飞的时候退出登录。
        assert!(mgr.logout().await);

        let refreshed = refresher.await.unwrap();
        assert!(
            refreshed.is_ok(),
            "the in-flight refresh itself still finishes: {refreshed:?}"
        );
        assert!(
            !credentials_path(tmp.path()).exists(),
            "a completing refresh must not resurrect the session logout just wiped"
        );

        let err = mgr.get_token(None).await.unwrap_err();
        assert!(
            matches!(err, ProviderError::Auth(_)),
            "logout must stick: {err:?}"
        );
        assert!(!mgr.status().await.logged_in);
    }

    /// 旧授权链的刷新在飞的时候完成一次新登录（也就是换了账号）：在飞的刷新
    /// 不许用旧账号的令牌盖掉刚存下的新凭证。
    #[tokio::test]
    async fn relogin_racing_an_in_flight_refresh_keeps_the_new_login() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        // 刷新（旧授权链）：慢，回来的是旧账号的令牌。
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("refresh_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_json(json!({
                        "access_token": "tok_refreshed_from_old_account",
                        "refresh_token": "rt_stale",
                        "expires_in": 3600
                    })),
            )
            .mount(&server)
            .await;
        // 换码（新登录）：立刻回应。
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("authorization_code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": access_token_with_claims(),
                "refresh_token": "rt_new_login",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &expired_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        let refresher = {
            let m = mgr.clone();
            tokio::spawn(async move { m.get_token(None).await })
        };
        wait_for_refresh_in_flight(tmp.path()).await;

        let outcome = mgr.start_login().await.unwrap();
        let state = auth_url_params(&outcome.auth_url)["state"].clone();
        let status = mgr
            .submit_callback(&outcome.session_id, &format!("the_code#{state}"))
            .await
            .unwrap();
        assert!(status.logged_in);
        assert_eq!(status.email.as_deref(), Some("user@example.com"));

        let refreshed = refresher.await.unwrap();
        assert!(
            refreshed.is_ok(),
            "the stale refresh finishes without error: {refreshed:?}"
        );

        let saved = load_credentials(tmp.path()).unwrap().unwrap();
        assert_eq!(
            saved.access_token,
            access_token_with_claims(),
            "the in-flight refresh from the old account must not overwrite the new login"
        );
        assert_eq!(saved.refresh_token, "rt_new_login");
        assert_eq!(saved.email.as_deref(), Some("user@example.com"));
        assert_eq!(saved.account_id.as_deref(), Some("acct_1234567890"));
        assert!(!saved.reauth_required);
    }

    // ---- TokenProvider 对象安全 ---------------------------------------------

    /// 手写展开的 `#[async_trait]` 签名必须仍然能当 trait object 用。
    #[tokio::test]
    async fn the_manager_is_usable_as_a_dyn_token_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let mgr = manager(tmp.path(), &server);
        let provider: Arc<dyn TokenProvider> = mgr.clone();
        let token = provider.get_token(None).await.unwrap();
        assert_eq!(token.access_token, "tok_fresh");

        let borrowed: &dyn TokenProvider = mgr.as_ref();
        assert_eq!(
            borrowed.get_token(None).await.unwrap().access_token,
            "tok_fresh"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    // ---- 模型目录 ----------------------------------------------------------

    #[tokio::test]
    async fn list_models_returns_the_builtin_fallback_when_logged_out() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;

        let outcome = manager(tmp.path(), &server).list_models().await;
        assert!(outcome.is_fallback);
        assert_eq!(
            outcome.models,
            yi_agent_llm::chatgpt::fallback_chatgpt_models()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn list_models_returns_upstream_models_when_logged_in() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    { "slug": "gpt-5.3-codex", "display_name": "GPT-5.3 Codex", "priority": 0, "context_window": 400000 },
                    { "slug": "gpt-5.2", "display_name": "GPT-5.2", "priority": 5 }
                ]
            })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let outcome = manager(tmp.path(), &server).list_models().await;
        assert!(!outcome.is_fallback);
        let slugs: Vec<&str> = outcome.models.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(slugs, vec!["gpt-5.3-codex", "gpt-5.2"]);

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.query(), Some("client_version=0.153.4"));
        assert_eq!(
            requests[0]
                .headers
                .get("chatgpt-account-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "acct_1"
        );
    }

    #[tokio::test]
    async fn list_models_falls_back_when_the_catalog_request_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({ "error": "boom" })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let outcome = manager(tmp.path(), &server).list_models().await;
        assert!(outcome.is_fallback);
        assert_eq!(
            outcome.models,
            yi_agent_llm::chatgpt::fallback_chatgpt_models()
        );
    }

    #[tokio::test]
    async fn list_models_falls_back_for_an_empty_catalog() {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "models": [] })))
            .mount(&server)
            .await;
        save_credentials_atomic(tmp.path(), &fresh_credentials()).unwrap();

        let outcome = manager(tmp.path(), &server).list_models().await;
        assert!(
            outcome.is_fallback,
            "an empty catalog is as useless to the UI as a failed one"
        );
        assert!(!outcome.models.is_empty());
    }

    // ---- 共享实例与实例目录 --------------------------------------------------

    #[test]
    fn shared_token_manager_reuses_one_instance_per_home() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();

        let first = shared_token_manager(tmp.path());
        // 先确认它真的进了缓存：同一路径第二次拿到的必须是同一个 Arc。
        let second = shared_token_manager(tmp.path());
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &shared_token_manager(other.path())));
    }

    #[test]
    fn resolve_home_from_reports_a_clear_error_when_the_instance_home_is_unknown() {
        let resolved = resolve_home_from(Some(std::path::PathBuf::from("/tmp/yi-agent"))).unwrap();
        assert_eq!(resolved, std::path::PathBuf::from("/tmp/yi-agent"));

        let err = resolve_home_from(None).unwrap_err();
        assert!(
            err.to_string().contains("YI_AGENT_HOME"),
            "the error must tell the user how to fix it: {err}"
        );
    }
}
