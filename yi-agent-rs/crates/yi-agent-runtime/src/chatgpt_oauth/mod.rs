//! ChatGPT 订阅 OAuth：PKCE、0600 凭证存储、本地回调监听与并发安全令牌刷新。
//!
//! 对外只需要 [`ChatgptTokenManager`]（[`shared_token_manager`] 取进程内共享实例）
//! 与几个纯数据类型；[`pkce`] / [`store`] / [`callback_server`] 是可单独测试的构件。

pub mod callback_server;
pub mod manager;
pub mod pkce;
pub mod store;

pub use callback_server::{
    BoundCallbackListener, CALLBACK_PATH, CALLBACK_TIMEOUT, CallbackOutcome, DEFAULT_CALLBACK_PORT,
    bind_callback_listener,
};
pub use manager::{
    ChatgptAuthStatus, ChatgptModelsOutcome, ChatgptTokenManager, ChatgptTokenState,
    LoginStartOutcome, NOT_LOGGED_IN_MESSAGE, REAUTH_REQUIRED_MESSAGE, REFRESH_WINDOW_SECS,
    resolve_instance_home, shared_token_manager,
};
pub use pkce::{
    AUTHORIZE_URL, CLIENT_ID, CallbackInput, DEFAULT_API_BASE_URL, DEFAULT_CLIENT_VERSION,
    REDIRECT_URI, SCOPE, TOKEN_URL, build_authorize_url, build_authorize_url_with_redirect,
    code_challenge, generate_code_verifier, generate_state, parse_callback_input,
};
pub use store::{
    CREDENTIALS_FILE_NAME, CREDENTIALS_VERSION, ChatgptCredentials, CredentialsError, JwtClaims,
    LOCK_FILE_NAME, claims_from_tokens, credentials_path, delete_credentials, extract_jwt_claims,
    load_credentials, lock_file_path, save_credentials_atomic,
};
