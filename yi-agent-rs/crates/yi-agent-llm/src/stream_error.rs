//! Shared classification for provider errors reported *inside* an SSE stream.
//!
//! Streams carry errors as structured JSON (`{"error": {...}}`), and the shape
//! differs per protocol only in where the object sits. The mapping from an
//! error's `type`/`code` to a [`ProviderError`] must be identical across
//! protocols: a transient server fault has to stay retryable whether it arrives
//! as an Anthropic `overloaded_error` or an OpenAI `server_error`, and a
//! credential problem must never look retryable.
//!
//! Only the structured `type`/`code` fields are consulted. Error *text* is never
//! used to decide retryability — it is carried along for diagnostics, and a
//! gateway is free to word the same condition differently.
//!
//! Unrecognised values map to [`ProviderError::Stream`], which the agent loop
//! treats as terminal: an unknown error may be deterministic, so resending it
//! blindly is not justified.

use serde_json::Value;

use yi_agent_core::ProviderError;

/// Classify one protocol error object (`{"type": ..., "code": ..., "message":
/// ...}`) into a [`ProviderError`].
///
/// `code` is preferred over `type` because gateways commonly send a broad
/// `type` (`error`, `invalid_request_error`) plus a precise `code`
/// (`rate_limit_exceeded`, `insufficient_quota`). Both are kept in the message
/// so a terminal failure still says what happened.
pub(crate) fn classify_stream_error(error: &Value) -> ProviderError {
    let code = error.get("code").and_then(Value::as_str);
    let kind = error.get("type").and_then(Value::as_str);
    // Some gateways nest the classification one level down.
    let status = error.get("status").and_then(Value::as_str);

    // `code` is preferred over `type`, but only when it says something: a
    // gateway may send a broad `code` (`error`, `invalid_request_error`)
    // alongside a precise `type` (`overloaded_error`). Picking the first
    // non-empty field blindly would classify by the broadest label and lose
    // the capacity signal, so generic placeholders are skipped.
    let decisive = [code, kind, status]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty() && !is_generic_label(value))
        .or_else(|| {
            [code, kind, status]
                .into_iter()
                .flatten()
                .find(|value| !value.is_empty())
        })
        .unwrap_or("unknown_error");

    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    let diagnostics = format!("{decisive}: {message}");

    // `insufficient_quota` shares OpenAI's rate-limit family but never clears by
    // waiting — retrying it only burns the budget before the same rejection.
    let quota_exhausted = matches!(code, Some("insufficient_quota"));
    if quota_exhausted {
        return ProviderError::InvalidRequest(diagnostics);
    }

    let lower = decisive.to_ascii_lowercase();
    if lower.contains("rate_limit") || lower.contains("rate-limit") {
        return ProviderError::RateLimited;
    }
    if lower.contains("insufficient_quota") {
        return ProviderError::InvalidRequest(diagnostics);
    }
    if lower.contains("authentication")
        || lower.contains("permission")
        || lower.contains("invalid_api_key")
        || lower.contains("auth")
    {
        return ProviderError::Auth(diagnostics);
    }
    if lower.contains("invalid_request")
        || lower.contains("invalid")
        || lower.contains("not_found")
        || lower.contains("context_length")
    {
        return ProviderError::InvalidRequest(diagnostics);
    }
    if lower.contains("server")
        || lower.contains("overloaded")
        || lower.contains("api_error")
        || lower.contains("internal")
        || lower.contains("unavailable")
        || lower.contains("upstream")
    {
        return ProviderError::Server(diagnostics);
    }
    ProviderError::Stream(diagnostics)
}

/// Labels that carry no classification of their own. OpenAI routinely sends
/// `code: "invalid_request_error"` or `code: "error"` next to a precise
/// `type`, so treating them as decisive would hide the real condition.
fn is_generic_label(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "error" | "invalid_request_error" | "unknown_error"
    )
}

#[cfg(test)]
mod tests {
    use super::classify_stream_error;
    use serde_json::json;
    use yi_agent_core::ProviderError;

    #[test]
    fn server_faults_are_retryable_classifications() {
        for kind in ["server_error", "api_error", "overloaded_error"] {
            let error = classify_stream_error(&json!({ "type": kind, "message": "m" }));
            assert!(
                matches!(error, ProviderError::Server(_)),
                "{kind} must be a Server error, got {error:?}"
            );
        }
    }

    #[test]
    fn credentials_and_parameters_stay_deterministic() {
        for kind in [
            "authentication_error",
            "permission_error",
            "invalid_api_key",
            "invalid_request_error",
        ] {
            let error = classify_stream_error(&json!({ "type": kind, "message": "m" }));
            assert!(
                matches!(
                    error,
                    ProviderError::Auth(_) | ProviderError::InvalidRequest(_)
                ),
                "{kind} must stay deterministic, got {error:?}"
            );
        }
    }

    #[test]
    fn the_specific_code_beats_the_broad_type() {
        // Gateways often send `type: "error"` and put the precise condition in
        // `code`; classifying by `type` alone would lose the capacity signal.
        let error = classify_stream_error(&json!({
            "type": "error",
            "code": "rate_limit_exceeded",
            "message": "slow down"
        }));
        assert_eq!(error, ProviderError::RateLimited);
    }

    #[test]
    fn an_exhausted_quota_is_not_a_retryable_rate_limit() {
        let error = classify_stream_error(&json!({
            "type": "rate_limit_exceeded",
            "code": "insufficient_quota",
            "message": "no credit"
        }));
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "got {error:?}"
        );
    }

    #[test]
    fn a_generic_code_does_not_mask_a_specific_type() {
        // OpenAI-style frames carry `code: "invalid_request_error"` next to the
        // real `type`. Taking `code` blindly would report a parameter error for
        // an overloaded server and make it terminal.
        let error = classify_stream_error(&json!({
            "code": "invalid_request_error",
            "type": "server_error",
            "message": "capacity"
        }));
        assert!(
            matches!(error, ProviderError::Server(_)),
            "a generic code must not shadow a specific type, got {error:?}"
        );

        // The type is the only real signal here, so it must still be used.
        let error = classify_stream_error(&json!({ "code": "error", "type": "overloaded_error" }));
        assert!(matches!(error, ProviderError::Server(_)), "{error:?}");
    }

    #[test]
    fn an_unknown_classification_stays_terminal_and_keeps_diagnostics() {
        let error = classify_stream_error(&json!({
            "type": "mystery_error",
            "message": "what"
        }));
        match error {
            ProviderError::Stream(message) => {
                assert!(message.contains("mystery_error"));
                assert!(message.contains("what"));
            }
            other => panic!("an unknown error must stay terminal, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_error_object_is_still_terminal() {
        let error = classify_stream_error(&json!({}));
        assert!(matches!(error, ProviderError::Stream(_)), "got {error:?}");
    }
}
