//! # Kubuno Chat - the portable app (`desktop/common`)
//!
//! The complete Kubuno Chat desktop app that does not depend on an operating system: the conversation and
//! message [`model`] with the chat state and the offline sample, the [`api`] client of `/api/v1/chat/*` (and its
//! realtime WebSocket), the localised [`labels`], the launch options ([`app::Options`]) and the platform
//! extension points ([`platform`]). The native window lives in `desktop/windows`; it uses the model, the state
//! and the API client of this crate. The Linux and macOS entry points run [`app::run`] with the text interface
//! [`app::TextUi`].
//!
//! Framework- and OS-free on purpose, so it builds for every target and its logic is unit-tested without a
//! window.

pub mod api;
pub mod app;
pub mod labels;
pub mod model;
pub mod platform;

pub use app::{run, Options, TextUi, PROGRAM};
pub use platform::{Platform, UiHost};
