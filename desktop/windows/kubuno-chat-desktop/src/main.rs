//! Kubuno Chat - `Program.cs`: the splash screen, the single instance and the `kubuno://`
//! protocol, then `Application::run(ChatWindow)`. Everything else is in the library (`lib.rs`).
//!
//! `kubuno-chat.exe [--sample] [--dark] [--culture fr|en] [--no-splash] [kubuno://chat/<id>]`

// A GUI application: no console window, in Debug too (like a Windows Forms `WinExe`). Its logs,
// `println!`s and panics go to the debugger's Output window or to %LOCALAPPDATA%\Kubuno\logs.
#![windows_subsystem = "windows"]

use kubuno_desktop::View;
use kubuno_chat_desktop_ui::platform::protocol;
use kubuno_chat_desktop_ui::{ChatWindow, Options};

fn main() -> kubuno_desktop::Result {
    kubuno_desktop::ui::diagnostics::set_display_name("Kubuno Chat");
    // The data layer (desktop/common) writes the "You: " prefix and the date labels from this app's resources.
    kubuno_chat_desktop_ui::platform::register_labels();
    let args: Vec<String> = std::env::args().collect();
    // `--sample`, or a Debug build under a debugger without `--live`: no broker, no network, no registration.
    let sample = kubuno_desktop_header_data::sample_requested(&args);
    // `kubuno://` points at this program, except for the offline sample and a sandboxed profile
    // (`KUBUNO_SANDBOX_DIR`): neither registers anything with the system.
    let integrate = !sample && kubuno_desktop_account::paths::system_integration_allowed();
    if let Some(culture) = args.iter().position(|a| a == "--culture").and_then(|i| args.get(i + 1)) {
        kubuno_desktop::resources::set_culture(culture);
    }

    // Single instance: a launch carrying a meeting link (from the web) hands it to the running window and exits,
    // so a hand-off raises the existing chat instead of opening a second one - exactly what Zoom does with
    // `zoommtg://`. Checked before anything else, so a hand-off shows no splash screen. The sample runs next to a
    // real chat.
    let mut instance = None;
    if !sample {
        match kubuno_desktop::handoff::start("kubuno-chat", protocol::SCHEME) {
            kubuno_desktop::handoff::Start::Forwarded => {
                if integrate {
                    protocol::register();
                }
                return Ok(());
            }
            kubuno_desktop::handoff::Start::Primary(i) => instance = Some(i),
        }
    }

    // The splash screen: it paints on its own thread while the rest starts, and fades out once
    // the chat window is on screen (`--no-splash` / KUBUNO_NO_SPLASH=1 turn it off).
    let splash = kubuno_desktop::SplashScreen::new()
        .artwork(kubuno_desktop::Artwork::Chat)
        .product("Kubuno Chat")
        .version(env!("CARGO_PKG_VERSION"))
        .license(env!("CARGO_PKG_LICENSE"))
        .show();

    // Point `kubuno://` at this binary (idempotent, never fatal).
    if integrate {
        splash.step("Enregistrement des liens kubuno://…", 0.2);
        protocol::register();
    }
    // The access tokens are borrowed from the Kubuno shell's token broker (verified to be the installed
    // shell, started in the background when it is not running): the chat holds no refresh token. The
    // sample needs none.
    if !sample {
        match kubuno_desktop_sync::tokens::BrokerProvider::for_app("kubuno-chat") {
            Ok(p) => kubuno_desktop_sync::tokens::install(std::sync::Arc::new(p)),
            Err(e) => kubuno_desktop::tracing::error!("[chat] no token broker: {e}"),
        }
    }

    if args.iter().any(|a| a == "--dark") {
        kubuno_desktop::Application::set_theme(kubuno_desktop::ui::Theme::dark());
    }
    splash.step("Préparation de l'affichage…", 0.45);
    let mut window = ChatWindow::new(Options::from_args());
    if let Some(instance) = instance {
        window.keep_instance(instance);
    }
    splash.step("Chargement des discussions…", 0.85);
    splash.close_when(window.form());
    kubuno_desktop::Application::run(window)
}
