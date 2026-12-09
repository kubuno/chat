# Kubuno Chat for Windows

`kubuno-chat.exe`: two-pane messaging for the chat module, a native Win32 application (Direct2D / DirectWrite) written
with the Kubuno desktop programming model - Windows Forms-like views (`.kbview` forms, `.kbcontrol` user controls)
that the Visual Studio designer of vskubuno opens and edits.

## Layout

| Path | Holds |
|---|---|
| `kubuno-chat-desktop/src/main.rs` | the `Program.cs`: splash screen, single instance, `kubuno://` protocol, `Application::run(ChatWindow)` |
| `kubuno-chat-desktop/src/lib.rs` | everything the designer links to render the views |
| `kubuno-chat-desktop/src/views/` | the main form, `ChatWindow` (`chat_window.kbview` + code-behind) |
| `kubuno-chat-desktop/src/pages/` | the user controls: conversation list, conversation row, conversation pane |
| `kubuno-chat-desktop/src/controls/` | the `MessageThread` custom control |
| `kubuno-chat-desktop/src/model/`, `src/services/`, `src/platform/` | the view model (the state and the `/api/v1/chat/*` client are re-exported from `desktop/common`), the `kubuno://` handler and the label registration |
| `kubuno-chat-desktop/src/resources/` | the `.kbres` string and icon resources (English, French) |

## Build

From `desktop/` (Windows, Rust stable with the MSVC toolchain):

```powershell
cargo build --release -p kubuno-chat-desktop        # → target\release\kubuno-chat.exe
cargo test -p kubuno-chat-desktop-common -p kubuno-chat-desktop
cargo clippy --all-targets -p kubuno-chat-desktop-common -p kubuno-chat-desktop -- -D warnings
```

The framework crates come from `https://github.com/kubuno/core` (its `desktop/` folder) at the tag named in `Cargo.toml`
(`[workspace.dependencies]` of `desktop/Cargo.toml`, one tag for all of them); `Cargo.lock` pins the exact commit. To move to a newer
framework, change the tag of every `kubuno-desktop*` dependency together and run `cargo update`. Everything is
linked statically: the exe needs no DLL beside it. Windows are painted by the framework's portable raster renderer by
default; set `KUBUNO_RENDERER=d2d` to use Direct2D instead.

## Run

```powershell
target\release\kubuno-chat.exe --sample          # offline sample data, no broker, no network
target\release\kubuno-chat.exe [--dark] [--culture fr|en] [--no-splash] [kubuno://chat/<id>]
```

Without `--sample`, the app borrows its access tokens from the token broker of **Kubuno Desktop**, which must be
installed beside it (`kubuno-desktop.exe` in the same folder); the app starts it in the background when it is not
running. Set `KUBUNO_SANDBOX_DIR` to a folder to run the app and the shell with a throw-away profile (no registry,
no `kubuno://` registration, a broker of its own).

## Visual Studio

`kubuno-chat-desktop/Kubuno.Chat.Desktop.rsproj` is in the repository's solution, `Kubuno.Chat.slnx`, under the **Desktop** folder. The
`.kbview` / `.kbcontrol` files open in the Kubuno views designer.

## License

[AGPL-3.0-or-later](../../LICENSE) © Kubuno contributors.
