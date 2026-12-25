//! Structured JSON `tracing` and W3C `traceparent` OpenTelemetry propagation middleware.

use axum::extract::{MatchedPath, Request};
use axum::http::header::HeaderName;
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;
use rand::rngs::OsRng;
use rand::RngCore;
use tracing::Instrument;
use tracing_subscriber::EnvFilter;

pub const TRACEPARENT_HEADER: &str = "traceparent";

/// Returns the router's matched route template (for example
/// `/api/v1/guest-reviews/{token}`) or `"/unmatched"` when no route matched.
///
/// Raw request paths must never be recorded in spans as they can contain
/// secret path parameters such as guest share tokens.
pub fn route_template_for_request<B>(req: &axum::http::Request<B>) -> String {
    req.extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_string())
        .unwrap_or_else(|| "/unmatched".to_string())
}

/// Initializes structured JSON logging compatible with OpenTelemetry log collectors.
pub fn init_json_tracing() {
    let _ = tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(true)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,sync_server=debug")),
        )
        .try_init();
}

fn is_valid_nonzero_hex_id(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && value.bytes().any(|b| b != b'0')
}

/// Parses a W3C `traceparent` header (`00-<32-hex-trace-id>-<16-hex-parent-id>-<2-hex-flags>`)
/// or synthesizes a fresh 128-bit `trace_id` and 64-bit `span_id`.
///
/// Per W3C Trace Context, the version must be `00`, trace-id (32 hex chars) and
/// parent-id (16 hex chars) must be valid non-all-zero lowercase/uppercase hex,
/// and flags must be exactly 2 ASCII hex characters (`SA2-19`).
pub fn extract_or_generate_trace_context(raw: Option<&str>) -> (String, String, String) {
    if let Some(val) = raw {
        let parts: Vec<&str> = val.trim().split('-').collect();
        if parts.len() == 4
            && parts[0] == "00"
            && is_valid_nonzero_hex_id(parts[1], 32)
            && is_valid_nonzero_hex_id(parts[2], 16)
            && parts[3].len() == 2
            && parts[3].bytes().all(|b| b.is_ascii_hexdigit())
        {
            let mut span_bytes = [0u8; 8];
            OsRng.fill_bytes(&mut span_bytes);
            let span_id = hex::encode(span_bytes);
            let trace_id = parts[1].to_ascii_lowercase();
            let traceparent = format!("00-{trace_id}-{span_id}-{}", parts[3]);
            return (trace_id, span_id, traceparent);
        }
    }

    let mut trace_bytes = [0u8; 16];
    let mut span_bytes = [0u8; 8];
    loop {
        OsRng.fill_bytes(&mut trace_bytes);
        if trace_bytes.iter().any(|&b| b != 0) {
            break;
        }
    }
    loop {
        OsRng.fill_bytes(&mut span_bytes);
        if span_bytes.iter().any(|&b| b != 0) {
            break;
        }
    }
    let trace_id = hex::encode(trace_bytes);
    let span_id = hex::encode(span_bytes);
    let traceparent = format!("00-{trace_id}-{span_id}-01");
    (trace_id, span_id, traceparent)
}

/// Axum middleware propagating W3C `traceparent` into structured JSON tracing spans
/// and response headers.
pub async fn traceparent_middleware(req: Request, next: Next) -> Response {
    let incoming = req
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok());
    let (trace_id, span_id, traceparent) = extract_or_generate_trace_context(incoming);

    let method = req.method().clone();
    let route = route_template_for_request(&req);

    let span = tracing::info_span!(
        "http_request",
        trace_id = %trace_id,
        span_id = %span_id,
        traceparent = %traceparent,
        http.method = %method,
        http.route = %route
    );

    let mut response = next.run(req).instrument(span).await;
    if let Ok(hv) = HeaderValue::from_str(&traceparent) {
        response
            .headers_mut()
            .insert(HeaderName::from_static(TRACEPARENT_HEADER), hv);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_traceparent_is_preserved() {
        let incoming = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let (trace_id, span_id, out) = extract_or_generate_trace_context(Some(incoming));
        assert_eq!(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(span_id.len(), 16);
        assert!(out.starts_with("00-4bf92f3577b34da6a3ce929d0e0e4736-"));
        assert!(out.ends_with("-01"));
    }

    #[test]
    fn invalid_flags_force_fresh_trace_context() {
        for bad in [
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-1",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-001",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-zz",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-",
        ] {
            let (trace_id, _span_id, out) = extract_or_generate_trace_context(Some(bad));
            assert_ne!(
                trace_id, "4bf92f3577b34da6a3ce929d0e0e4736",
                "invalid traceparent {bad} must be rejected"
            );
            assert!(out.ends_with("-01"));
        }
    }

    #[test]
    fn all_zero_trace_or_parent_ids_are_rejected() {
        let zero_trace = "00-00000000000000000000000000000000-00f067aa0ba902b7-01";
        let (trace_id, _, _) = extract_or_generate_trace_context(Some(zero_trace));
        assert_ne!(trace_id, "00000000000000000000000000000000");

        let zero_parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01";
        let (trace_id, _, _) = extract_or_generate_trace_context(Some(zero_parent));
        assert_ne!(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    }
}
