//! Kubuno Chat for Linux: the app of desktop/common with the portable platform and its text user interface (the
//! conversation list and, with `--open`, the latest messages of one). Linux overrides nothing yet; a native window
//! and the Linux services join here as implementations of the extension points of
//! `kubuno_chat_desktop_common::platform`.
//!
//! `kubuno-chat-desktop [--sample] [--culture fr|en] [--filter <text>] [--open <n|id|name>] [--limit N]`

use kubuno_chat_desktop_common::{app, platform::Platform};

fn main() {
    let platform = Platform { name: "linux", ..Platform::portable() };
    std::process::exit(app::run(platform, &app::TextUi));
}
