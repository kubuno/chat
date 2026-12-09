//! Kubuno Chat for macOS: the app of desktop/common with the portable platform and its text user interface (the
//! conversation list and, with `--open`, the latest messages of one). macOS overrides nothing yet; a native window
//! and the macOS services join here as implementations of the extension points of
//! `kubuno_chat_desktop_common::platform`.
//!
//! `kubuno-chat-desktop [--sample] [--culture fr|en] [--filter <text>] [--open <n|id|name>] [--limit N]`

use kubuno_chat_desktop_common::{app, platform::Platform};

fn main() {
    let platform = Platform { name: "macos", ..Platform::portable() };
    std::process::exit(app::run(platform, &app::TextUi));
}
