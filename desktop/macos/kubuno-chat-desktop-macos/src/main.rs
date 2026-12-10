//! Kubuno Chat for macOS: the app of desktop/common with the real chat window (`kubuno-chat-desktop-ui`, run by the
//! framework's portable host: its own title bar, the CPU renderer, the AppKit backend with the native traffic lights and menu bar). `--text` keeps the text user
//! interface (the conversation list and, with `--open`, the latest messages of one), which is also what the app shows
//! when no display server is reachable.
//!
//! `kubuno-chat-desktop [--sample] [--dark] [--culture fr|en] [--text] [--filter <text>] [--open <n|id|name>] [--limit N]`
//!
//! The single instance and the `kubuno://` hand-off run on the portable hand-off; registering the scheme with the
//! system (`.desktop` MimeType, `Info.plist` CFBundleURLTypes) is packaging work.

use kubuno_chat_desktop_common::{app, platform::Platform};
use kubuno_chat_desktop_ui::WindowUi;

fn main() {
    let platform = Platform { name: "macos", ..Platform::portable() };
    std::process::exit(app::run(platform, &app::WindowOrText(WindowUi)));
}
