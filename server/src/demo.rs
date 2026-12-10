//! Demo mode (`KUBUNO_DEMO_MODE=1`, set by the core on a public demo instance).
//!
//! Chat content is end-to-end encrypted, so no sample conversation can be
//! seeded server side. What the demo does guarantee is that the server never
//! calls a third party on a tester's behalf:
//!
//! * link previews are off (the client renders plain links), see
//!   [`crate::config::instance::InstanceConfig::apply_demo`] and the handler;
//! * GIF search and fetch (GIPHY) are refused with 403 `DEMO_DISABLED`;
//! * no STUN/TURN server is handed to call participants.

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::state::AppState;

/// Message shown by every refusal.
pub const DEMO_DISABLED_MESSAGE: &str = "Disabled in the demo";

/// `true` when the demo forbids `method path` (path as the module routes it).
pub fn is_blocked(_method: &Method, path: &str) -> bool {
    let p = path.strip_prefix("/api/v1/chat").or_else(|| path.strip_prefix("/chat")).unwrap_or(path);
    let under = |prefix: &str| p == prefix || p.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'));
    // `/gifs/status` stays open: it reports the feature as disabled.
    under("/unfurl") || p == "/gifs/search" || p == "/gifs/fetch"
}

/// Layer refusing the requests of [`is_blocked`] when the demo is on.
pub async fn demo_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if state.settings.demo_mode && is_blocked(req.method(), req.uri().path()) {
        tracing::info!(method = %req.method(), path = %req.uri().path(), "Demo mode: request refused");
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "DEMO_DISABLED", "message": DEMO_DISABLED_MESSAGE, "demo": true })),
        )
            .into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_fetches_are_refused() {
        for p in ["/unfurl", "/gifs/search", "/gifs/fetch", "/api/v1/chat/unfurl", "/chat/gifs/search"] {
            assert!(is_blocked(&Method::GET, p), "{p}");
        }
    }

    #[test]
    fn everyday_chat_stays_open() {
        for p in ["/conversations", "/gifs/status", "/config", "/messages", "/ws", "/unfurling"] {
            assert!(!is_blocked(&Method::GET, p), "{p}");
        }
    }
}
