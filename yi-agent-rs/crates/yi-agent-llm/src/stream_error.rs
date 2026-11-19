//! Shared classification for provider errors reported *inside* an SSE stream.
//!
//! Streams carry errors as structured JSON (`{"error": {...}}`), and the shape
//! differs per protocol only in where the object sits. The mapping from an
//! error's `code`/`type`/`status` to a [`ProviderError`] must be identical
//! across protocols: a transient server fault has to stay retryable whether it
//! arrives as an Anthropic `overloaded_error` or an OpenAI `server_error`, and a
//! credential problem must never look retryable.
//!
//! Only the structured `code`/`type`/`status` fields are consulted. Error *text*
//! is never used to decide retryability — it is carried along for diagnostics,
//! and a gateway is free to word the same condition differently.
//!
//! Unrecognised values map to [`ProviderError::Stream`], which the agent loop
//! treats as terminal: an unknown error may be deterministic, so resending it
//! blindly is not justified. Known labels are matched by explicit equality (not
//! by substring), so an unknown code that merely *contains* a known word — say
//! `custom_internal_validation_error` — stays conservative instead of being
//! promoted to a retryable server fault.

use serde_json::Value;

use yi_agent_core::ProviderError;

/// The one classification that applies to a single structured label.
///
/// Kept separate from [`ProviderError`] so precedence can be expressed as data
/// (see [`classify_stream_error`]) instead of as an ordered block of `if`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Capacity/availability: worth resending identically.
    Server,
    /// Rate limiting: worth resending after a backoff.
    RateLimited,
    /// An exhausted billing quota. Shares OpenAI's rate-limit family but never
    /// clears by waiting, so it must stay terminal.
    QuotaExhausted,
    /// The credential is missing/wrong/insufficient: terminal.
    Auth,
    /// The request itself is wrong: terminal.
    InvalidRequest,
    /// A label whose only meaning is "an error happened"; it carries no
    /// classification and must not be allowed to shadow a precise sibling.
    Generic,
    /// Not recognised.
    Unknown,
}

/// Classify one protocol error object (`{"type": ..., "code": ..., "message":
/// ...}`) into a [`ProviderError`].
///
/// Every field is normalised (lower-cased, surrounding whitespace trimmed) and
/// mapped through [`classify_label`]; the result is the **most specific**
/// classification available, using this precedence:
///
/// 1. `!!quota!!` — an exhausted quota in *any* structured field wins outright.
///    OpenAI sends `type: "insufficient_quota"` with `code:
///    "rate_limit_exceeded"`, so a check that only read `code` would turn a
///    billing problem into a retryable rate limit.
/// 2. `Auth` / `InvalidRequest` — deterministic conditions never become
///    retryable, even when a broad `rate_limit`/`server` label sits beside them.
/// 3. `Server` / `RateLimited` — capacity conditions.
/// 4. A generic placeholder (`error`, `unknown_error`) is only taken when
///    nothing else is known; a precise `code` is preferred, but a generic
///    `code` must never shadow a precise `type`. (`invalid_request_error` is
///    **not** a placeholder in this list: as a label it names a deterministic
///    parameter error, so step 2 claims it before this step is reached. OpenAI
///    does attach it as the `code` of an otherwise generic 400 frame, which is
///    exactly why it must be classified at step 2 rather than lumped in here.)
/// 5. Nothing recognised -> [`ProviderError::Stream`] (terminal).
///
/// The upstream `message` is folded into the diagnostics string of every
/// returned error; for [`ProviderError::RateLimited`] (a payload-less variant)
/// the structured details are additionally recorded through `tracing::warn!`,
/// because that variant cannot carry them.
pub(crate) fn classify_stream_error(error: &Value) -> ProviderError {
    let code = field(error, "code");
    let kind = field(error, "type");
    let status = field(error, "status");
    let message = field(error, "message").unwrap_or("unknown error");

    // Diagnostics keep every structured discriminator, not just the decisive
    // one: when a gateway sends contradictory labels, the operator needs to see
    // all of them to understand why a failure was classified the way it was.
    let diagnostics = build_diagnostics(code, kind, status, message);

    match combine(code, kind, status) {
        Class::QuotaExhausted | Class::InvalidRequest => ProviderError::InvalidRequest(diagnostics),
        Class::Auth => ProviderError::Auth(diagnostics),
        Class::Server => ProviderError::Server(diagnostics),
        Class::RateLimited => {
            // `RateLimited` has no payload: the structured details would be
            // lost. Record them so a rate-limit still leaves a diagnostic
            // trail without widening the public error API in this task.
            tracing::warn!(
                code = code.unwrap_or_default(),
                kind = kind.unwrap_or_default(),
                status = status.unwrap_or_default(),
                message,
                "provider stream reported a rate limit; classification carries no payload"
            );
            ProviderError::RateLimited
        }
        Class::Generic | Class::Unknown => ProviderError::Stream(diagnostics),
    }
}

/// Read one structured string field, trimming it. Empty strings are treated as
/// absent: a gateway that serialises `"code": ""` means "no code", not "a code
/// whose value is the empty string". Normalisation to lower case is *not* done
/// here — [`classify_label`] lower-cases the normalised label, so `field` stays
/// a pure accessor.
fn field<'a>(error: &'a Value, name: &str) -> Option<&'a str> {
    error
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn build_diagnostics(
    code: Option<&str>,
    kind: Option<&str>,
    status: Option<&str>,
    message: &str,
) -> String {
    let mut labels = Vec::new();
    if let Some(code) = code {
        labels.push(format!("code={code}"));
    }
    if let Some(kind) = kind {
        labels.push(format!("type={kind}"));
    }
    if let Some(status) = status {
        labels.push(format!("status={status}"));
    }
    if labels.is_empty() {
        return message.to_string();
    }
    format!("{}: {message}", labels.join(", "))
}

/// Resolve the three structured labels into one [`Class`] using the precedence
/// documented on [`classify_stream_error`].
fn combine(code: Option<&str>, kind: Option<&str>, status: Option<&str>) -> Class {
    let labels = [code, kind, status].map(|value| value.map(classify_label));

    // 1. An exhausted quota is terminal no matter which field states it, and no
    //    matter what retryable label sits next to it.
    if labels.contains(&Some(Class::QuotaExhausted)) {
        return Class::QuotaExhausted;
    }
    // 2. Deterministic conditions win over capacity labels.
    for terminal in [Class::Auth, Class::InvalidRequest] {
        if labels.contains(&Some(terminal)) {
            return terminal;
        }
    }
    // 3. Capacity conditions, most specific first.
    for capacity in [Class::Server, Class::RateLimited] {
        if labels.contains(&Some(capacity)) {
            return capacity;
        }
    }
    // 4. A generic placeholder is better than nothing, but only as a last
    //    resort before "unknown".
    if labels.contains(&Some(Class::Generic)) {
        return Class::Generic;
    }
    Class::Unknown
}

/// Map one normalised structured label to its [`Class`].
///
/// Matching is exact. Substring matching let an unrecognised, possibly
/// deterministic code such as `custom_internal_validation_error` inherit
/// `Server` from the word `internal`; unknown labels must stay conservative.
fn classify_label(label: &str) -> Class {
    let label = label.trim().to_ascii_lowercase();
    match label.as_str() {
        // Quota exhaustion appears under several spellings across gateways.
        "insufficient_quota"
        | "quota_exhausted"
        | "billing_hard_limit_reached"
        | "quota_exceeded" => Class::QuotaExhausted,

        "authentication_error"
        | "invalid_api_key"
        | "invalid_authentication"
        | "unauthorized"
        | "permission_error"
        | "permission_denied"
        | "forbidden"
        | "account_deactivated" => Class::Auth,

        "invalid_request_error"
        | "invalid_request"
        | "not_found_error"
        | "not_found"
        | "context_length_exceeded"
        | "string_above_max_length"
        | "invalid_value" => Class::InvalidRequest,

        "server_error"
        | "api_error"
        | "overloaded_error"
        | "internal_server_error"
        | "service_unavailable"
        | "upstream_error" => Class::Server,

        // `rate_limit_error` is Anthropic's spelling; OpenAI uses
        // `rate_limit_exceeded`. Both mean "the same request, later, may work".
        "rate_limit_error" | "rate_limit_exceeded" | "rate_limited" | "too_many_requests" => {
            Class::RateLimited
        }

        // Labels that only say "something failed". They carry no
        // classification, so a precise sibling must take precedence.
        "error" | "unknown_error" => Class::Generic,

        // `invalid_request_error` is generic *as a `code`* (OpenAI puts it on
        // every 400), but as a standalone label it does identify a parameter
        // error, which is already handled above. Everything else is unknown.
        _ => Class::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::classify_stream_error;
    use serde_json::json;
    use yi_agent_core::ProviderError;

    /// Table-driven assertion: each `(label, expected)`. Written so a wrong
    /// variant cannot hide behind a disjunction — the point of the review was
    /// that `matches!(Auth(_) | InvalidRequest(_))` proved nothing.
    #[test]
    fn known_labels_map_to_their_exact_variant() {
        let server = [
            "server_error",
            "api_error",
            "overloaded_error",
            "internal_server_error",
            "service_unavailable",
            "upstream_error",
        ];
        for label in server {
            assert!(
                matches!(
                    classify_stream_error(&json!({ "type": label, "message": "m" })),
                    ProviderError::Server(_)
                ),
                "{label} must be Server"
            );
        }

        for label in [
            "authentication_error",
            "permission_error",
            "invalid_api_key",
            "unauthorized",
            "forbidden",
        ] {
            assert!(
                matches!(
                    classify_stream_error(&json!({ "type": label, "message": "m" })),
                    ProviderError::Auth(_)
                ),
                "{label} must be Auth"
            );
        }

        for label in [
            "invalid_request_error",
            "invalid_request",
            "not_found",
            "context_length_exceeded",
        ] {
            assert!(
                matches!(
                    classify_stream_error(&json!({ "type": label, "message": "m" })),
                    ProviderError::InvalidRequest(_)
                ),
                "{label} must be InvalidRequest"
            );
        }

        for label in [
            "rate_limit_error",
            "rate_limit_exceeded",
            "too_many_requests",
        ] {
            assert_eq!(
                classify_stream_error(&json!({ "type": label, "message": "m" })),
                ProviderError::RateLimited,
                "{label} must be RateLimited"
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
    fn a_generic_code_does_not_mask_a_specific_type() {
        // OpenAI-style frames carry `code: "invalid_request_error"` next to the
        // real `type`. Taking `code` blindly would report a parameter error for
        // an overloaded server and make it terminal.
        let error = classify_stream_error(&json!({
            "code": "error",
            "type": "server_error",
            "message": "capacity"
        }));
        assert!(
            matches!(error, ProviderError::Server(_)),
            "a generic code must not shadow a specific type, got {error:?}"
        );
    }

    #[test]
    fn a_generic_code_falls_back_to_a_deterministic_type() {
        // Review I5: `{code:"error", type:"invalid_request_error"}` used to fall
        // back to the generic `code`, producing `Stream` — which the subagent
        // retries — even though the `type` identifies a deterministic failure.
        let error = classify_stream_error(&json!({
            "code": "error",
            "type": "invalid_request_error",
            "message": "bad param"
        }));
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "a deterministic type must win over a generic code, got {error:?}"
        );
    }

    #[test]
    fn an_exhausted_quota_is_not_a_retryable_rate_limit() {
        // code says quota, type says rate limit.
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
    fn an_exhausted_quota_beats_a_rate_limit_in_every_field() {
        // Review C1: the inverse combination. Checking only `code` missed it,
        // because `code` was the retryable label and the quota lived in `type`.
        let error = classify_stream_error(&json!({
            "type": "insufficient_quota",
            "code": "rate_limit_exceeded",
            "message": "no credit"
        }));
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "quota exhaustion in `type` must beat a rate-limit `code`, got {error:?}"
        );

        // And when the quota is only in `status`.
        let error = classify_stream_error(&json!({
            "status": "insufficient_quota",
            "code": "rate_limit_exceeded",
            "message": "no credit"
        }));
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "quota exhaustion in `status` must beat a rate-limit `code`, got {error:?}"
        );
    }

    #[test]
    fn contradictory_labels_resolve_to_the_terminal_class() {
        // A rate limit sitting next to a credential failure must not make the
        // credential failure retryable.
        let error = classify_stream_error(&json!({
            "type": "rate_limit_error",
            "code": "invalid_api_key",
            "message": "m"
        }));
        assert!(matches!(error, ProviderError::Auth(_)), "got {error:?}");

        // A server fault next to a parameter error: the parameter error is
        // deterministic, so it wins.
        let error = classify_stream_error(&json!({
            "type": "server_error",
            "code": "invalid_request_error",
            "message": "m"
        }));
        assert!(
            matches!(error, ProviderError::InvalidRequest(_)),
            "got {error:?}"
        );
    }

    #[test]
    fn an_unknown_code_containing_a_known_word_stays_terminal() {
        // Review F1: substring matching promoted any label containing
        // "internal"/"server"/"upstream" to a retryable Server fault. A
        // custom, possibly deterministic code must stay `Stream`.
        for label in [
            "custom_internal_validation_error",
            "server_side_validation_failed",
            "not_a_rate_limit_problem",
            "upstream_contract_violation",
        ] {
            let error = classify_stream_error(&json!({ "code": label, "message": "m" }));
            assert!(
                matches!(error, ProviderError::Stream(_)),
                "{label} must stay terminal, got {error:?}"
            );
        }
    }

    #[test]
    fn a_known_code_beats_a_broad_type() {
        // Precise `code`, broad `type`: the code is the real signal.
        let error = classify_stream_error(&json!({
            "code": "overloaded_error",
            "type": "error",
            "message": "m"
        }));
        assert!(matches!(error, ProviderError::Server(_)), "got {error:?}");
    }

    #[test]
    fn whitespace_and_case_do_not_change_the_classification() {
        let error = classify_stream_error(&json!({
            "type": "  Overloaded_Error ",
            "message": "m"
        }));
        assert!(matches!(error, ProviderError::Server(_)), "got {error:?}");
    }

    #[test]
    fn diagnostics_keep_every_structured_discriminator() {
        let error = classify_stream_error(&json!({
            "code": "server_error",
            "type": "upstream_error",
            "status": "500",
            "message": "capacity"
        }));
        match error {
            ProviderError::Server(diagnostics) => {
                assert!(diagnostics.contains("code=server_error"), "{diagnostics}");
                assert!(diagnostics.contains("type=upstream_error"), "{diagnostics}");
                assert!(diagnostics.contains("status=500"), "{diagnostics}");
                assert!(diagnostics.contains("capacity"), "{diagnostics}");
            }
            other => panic!("expected Server, got {other:?}"),
        }
    }

    #[test]
    fn the_message_is_never_used_as_a_classification_signal() {
        // The text screams "rate limit" and "internal server error"; with no
        // structured label the result must still be terminal.
        let error = classify_stream_error(&json!({
            "message": "rate limit exceeded, internal server error, overloaded"
        }));
        assert!(
            matches!(error, ProviderError::Stream(_)),
            "message text must not drive classification, got {error:?}"
        );
    }

    #[test]
    fn an_unknown_classification_stays_terminal_and_keeps_diagnostics() {
        let error = classify_stream_error(&json!({
            "type": "mystery_error",
            "message": "what"
        }));
        match error {
            ProviderError::Stream(message) => {
                assert!(message.contains("mystery_error"), "{message}");
                assert!(message.contains("what"), "{message}");
            }
            other => panic!("an unknown error must stay terminal, got {other:?}"),
        }
    }

    #[test]
    fn every_carrying_variant_keeps_every_structured_discriminator() {
        // Task 1 minor M: only `Server` had a diagnostics-payload assertion.
        // The payload matters for the other label-carrying variants too: an
        // operator needs the original code/type/status whether the failure is
        // deterministic (`Auth`, `InvalidRequest`) or terminal-unknown.
        let cases = [
            (
                json!({"code": "invalid_api_key", "type": "authentication_error", "status": "401", "message": "bad key"}),
                "auth",
            ),
            (
                json!({"code": "context_length_exceeded", "type": "invalid_request_error", "status": "400", "message": "too long"}),
                "invalid request",
            ),
        ];
        for (frame, label) in cases {
            match classify_stream_error(&frame) {
                ProviderError::Auth(diagnostics) | ProviderError::InvalidRequest(diagnostics) => {
                    let code = frame["code"].as_str().unwrap();
                    let kind = frame["type"].as_str().unwrap();
                    let status = frame["status"].as_str().unwrap();
                    let message = frame["message"].as_str().unwrap();
                    for expected in [
                        format!("code={code}"),
                        format!("type={kind}"),
                        format!("status={status}"),
                        message.to_string(),
                    ] {
                        assert!(
                            diagnostics.contains(&expected),
                            "{label}: diagnostics lost {expected:?}: {diagnostics}"
                        );
                    }
                }
                other => panic!("{label}: expected a payload-carrying variant, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_empty_error_object_is_still_terminal() {
        let error = classify_stream_error(&json!({}));
        assert!(matches!(error, ProviderError::Stream(_)), "got {error:?}");
    }
}
