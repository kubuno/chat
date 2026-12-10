//! The windowed user interface of desktop/common's app ([`UiHost`]): the Linux and macOS entry points run it (the
//! Windows entry point has its own start-up with the splash screen and the single instance, and opens the same
//! [`ChatWindow`]).

use kubuno_chat_desktop_common::app::Options as AppOptions;
use kubuno_chat_desktop_common::platform::UiHost;

use crate::platform::protocol;
use crate::{ChatWindow, Options};

/// The chat window, on every operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowUi;

impl UiHost for WindowUi {
    fn run(&self, options: &AppOptions) -> i32 {
        match run_window(options) {
            Ok(()) => 0,
            Err(e) => {
                kubuno_desktop::tracing::error!("[chat] {e:?}");
                1
            }
        }
    }
}

fn run_window(options: &AppOptions) -> kubuno_desktop::Result {
    kubuno_desktop::ui::diagnostics::set_display_name("Kubuno Chat");
    // The first accessor call registers the .kbres set, so the view's `{Res app_title}` (the window title) resolves.
    let _ = crate::Resources::app_title();
    // The data layer (desktop/common) writes the "You: " prefix and the date labels from this app's resources.
    crate::platform::register_labels();
    if let Some(culture) = &options.culture {
        kubuno_desktop::resources::set_culture(culture);
    }
    if options.dark {
        kubuno_desktop::Application::set_theme(kubuno_desktop::ui::Theme::dark());
    }
    // The access tokens are borrowed from the Kubuno shell's token broker: the chat holds no refresh token. The
    // offline sample needs none.
    if !options.sample {
        match kubuno_desktop_sync::tokens::BrokerProvider::for_app(kubuno_chat_desktop_common::PROGRAM) {
            Ok(p) => kubuno_desktop_sync::tokens::install(std::sync::Arc::new(p)),
            Err(e) => kubuno_desktop::tracing::error!("[chat] no token broker: {e}"),
        }
    }
    let window = ChatWindow::new(Options { sample: options.sample, link: protocol::from_args() });
    kubuno_desktop::Application::run(window)
}
