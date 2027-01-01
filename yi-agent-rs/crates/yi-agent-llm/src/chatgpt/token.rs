//! ChatGPT 订阅的访问令牌抽象。
//!
//! 上层（provider、RPC、模型测试）只依赖 [`TokenProvider`] 这一个接口，因此
//! 「令牌从哪来」（磁盘凭证 + 轮换管理器，还是测试替身）不进入推理协议实现。

use async_trait::async_trait;
use yi_agent_core::ProviderError;

/// 一次调用可用的 ChatGPT 访问令牌。
///
/// `access_token` 是凭据：`Debug` 手写实现把它脱敏，避免任何
/// `tracing::debug!("{token:?}")` 误把明文写进日志。
#[derive(Clone, PartialEq, Eq)]
pub struct ChatgptAccessToken {
    pub access_token: String,
    pub account_id: Option<String>,
}

impl std::fmt::Debug for ChatgptAccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatgptAccessToken")
            .field("access_token", &"<redacted>")
            .field("account_id", &self.account_id)
            .finish()
    }
}

/// 访问令牌来源。
///
/// 实现必须是 `Send + Sync` 且对象安全：调用方以 `Arc<dyn TokenProvider>` 跨会话
/// 共享同一份令牌来源。
#[async_trait]
pub trait TokenProvider: Send + Sync {
    /// 取一个可用的访问令牌。
    ///
    /// `failed_access_token` 是刚被上游以 401 拒绝的那个令牌。实现若发现当前令牌
    /// 仍是它，必须强制刷新后再返回；`None` 表示「没有失败上下文，给个能用的就行」。
    /// 调用方对同一次请求至多重试一次，因此实现不做重试编排。
    async fn get_token(
        &self,
        failed_access_token: Option<&str>,
    ) -> Result<ChatgptAccessToken, ProviderError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct FixedProvider;

    #[async_trait]
    impl TokenProvider for FixedProvider {
        async fn get_token(
            &self,
            _failed_access_token: Option<&str>,
        ) -> Result<ChatgptAccessToken, ProviderError> {
            Ok(ChatgptAccessToken {
                access_token: "tok_fixed".to_string(),
                account_id: Some("acct_1".to_string()),
            })
        }
    }

    /// 锁死「trait 对象安全」这个契约：上层用 `Arc<dyn TokenProvider>` 跨会话
    /// 共享令牌来源，一旦有人往 trait 里加泛型方法或 `Self: Sized` 约束就会红。
    #[tokio::test]
    async fn token_provider_is_object_safe_behind_arc() {
        let provider: Arc<dyn TokenProvider> = Arc::new(FixedProvider);

        let fresh = provider.get_token(None).await.unwrap();
        assert_eq!(fresh.access_token, "tok_fixed");
        assert_eq!(fresh.account_id.as_deref(), Some("acct_1"));

        // 带上「刚被 401 拒绝的令牌」同样可调用；强制刷新由实现负责。
        let refreshed = provider.get_token(Some("tok_stale")).await.unwrap();
        assert_eq!(refreshed.access_token, "tok_fixed");
    }
}
