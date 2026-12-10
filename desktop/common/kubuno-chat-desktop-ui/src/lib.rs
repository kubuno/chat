//! Kubuno Chat's window - the portable user interface of the Chat module's desktop app, written like a Windows Forms
//! application, over the portable app of `kubuno-chat-desktop-common` (the model, the chat state, the API client).
//!
//! It holds almost no operating-system code (only the `kubuno://` hand-off on Windows): the Windows, Linux and macOS
//! entry points all open [`ChatWindow`], and the framework puts the window on screen (Win32 + Direct2D on Windows,
//! the platform layer and the CPU renderer elsewhere). The library holds everything the Visual Studio designer
//! links to render the views (the design build compiles this crate): the main form [`ChatWindow`]
//! (`views/chat_window.kbview` + `views/chat_window.rs`), its user controls ([`ConversationListPane`],
//! [`ConversationRow`], [`ConversationPane`]) and the [`MessageThread`] custom control.

pub mod controls;
pub mod model;
pub mod pages;
pub mod platform;
pub mod services;
pub mod views;
mod window_ui;

pub use controls::message_thread::MessageThread;
pub use pages::conversation_list_pane::ConversationListPane;
pub use pages::conversation_pane::ConversationPane;
pub use pages::conversation_row::ConversationRow;
pub use views::chat_window::{ChatWindow, Options};
pub use window_ui::WindowUi;

// `Resources::app_title()`, `Resources::status_online()`… - the strings of `resources/resources.kbres`
// (neutral English) and `resources/resources.fr.kbres`, in the current UI culture; `{Res key}` in the views.
kubuno_desktop::resources!(pub Resources, "resources/resources.kbres");
