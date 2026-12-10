//! The chat's data and what the views show from it.
//!
//! The data itself (conversations, messages, the chat state, the offline sample) is portable and lives in
//! `desktop/common` (`kubuno_chat_desktop_common::model`); it is re-exported here so the rest of the window
//! reads `crate::model::ChatState` as before. The folder keeps `view_model`: what the views show, computed from
//! that state (pure, and tied to the framework's rows and the `.kbres` strings).

pub use kubuno_chat_desktop_common::model::*;

pub mod view_model;
