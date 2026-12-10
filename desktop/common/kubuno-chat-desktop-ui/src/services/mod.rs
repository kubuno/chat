//! The work behind the views: `api`, the HTTP/WebSocket client, on background threads. The client is portable and
//! lives in `desktop/common`; the window uses it as `crate::services::api`.

pub use kubuno_chat_desktop_common::api;
