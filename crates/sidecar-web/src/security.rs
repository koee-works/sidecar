//! Request checks that apply to every route.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;

/// Defence in depth: Caddy only forwards requests Authelia approved, and those always carry
/// `Remote-User`. Refuse anything without it, in case something reaches the port directly.
pub async fn require_user(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if state.require_remote_user && remote_user(req.headers()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            "sign in through Sidecar's front door",
        )
            .into_response();
    }
    next.run(req).await
}

/// Cross-site request forgery guard for anything that changes state. The Authelia cookie
/// would ride along on a forged request from another site, so a state-changing request must
/// prove it came from Sidecar's own pages:
/// - `Sec-Fetch-Site: same-origin` (all current browsers send it), or
/// - failing that, an `Origin` whose host matches the `Host` header.
///
/// Requests with neither are refused.
pub async fn same_origin_writes(req: Request, next: Next) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        return next.run(req).await;
    }
    if !is_same_origin(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "error": "cross-site request refused" })),
        )
            .into_response();
    }
    next.run(req).await
}

pub fn is_same_origin(h: &HeaderMap) -> bool {
    if let Some(site) = h.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        return site == "same-origin";
    }
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin = h.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    match (origin, host) {
        (Some(origin), Some(host)) => origin
            .split_once("://")
            .map(|(_, rest)| rest.trim_end_matches('/'))
            .is_some_and(|o| o.eq_ignore_ascii_case(host)),
        _ => false,
    }
}

/// The Content-Security-Policy. No inline scripts or styles, no third-party anything. Images
/// only from Sidecar itself, so a note can't make the browser call out to a tracking pixel.
/// `domain`: add-on pages (`<id>.apps.<domain>`) may be shown in a frame, and asked whether
/// they answer.
pub fn dashboard_policy(domain: Option<&str>) -> HeaderValue {
    let addons = domain.map_or(String::new(), |d| format!(" https://*.apps.{d}"));
    let frames = if addons.is_empty() {
        String::new()
    } else {
        format!("frame-src{addons}; ")
    };
    HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; \
         media-src 'self' blob:; connect-src 'self'{addons}; {frames}manifest-src 'self'; \
         worker-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    ))
    .expect("the domain is checked at start")
}

pub async fn security_headers(
    State(policy): State<HeaderValue>,
    req: Request,
    next: Next,
) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::CONTENT_SECURITY_POLICY, policy);
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

pub fn remote_user(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("remote-user")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn same_origin_rules() {
        assert!(is_same_origin(&headers(&[(
            "sec-fetch-site",
            "same-origin"
        )])));
        assert!(!is_same_origin(&headers(&[(
            "sec-fetch-site",
            "cross-site"
        )])));
        assert!(!is_same_origin(&headers(&[(
            "sec-fetch-site",
            "same-site"
        )])));
        // A cross-site fetch-site header wins over a matching Origin.
        assert!(!is_same_origin(&headers(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "https://sidecar.example"),
            ("host", "sidecar.example"),
        ])));
        assert!(is_same_origin(&headers(&[
            ("origin", "https://sidecar.example"),
            ("host", "sidecar.example"),
        ])));
        assert!(!is_same_origin(&headers(&[
            ("origin", "https://evil.example"),
            ("host", "sidecar.example"),
        ])));
        assert!(!is_same_origin(&headers(&[("host", "sidecar.example")])));
        assert!(!is_same_origin(&headers(&[])));
    }
}
