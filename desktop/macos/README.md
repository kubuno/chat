# Kubuno Chat for macOS

`kubuno-chat-desktop-macos` (binary `kubuno-chat-desktop`): the app of
[`../common`](../common/kubuno-chat-desktop-common) with the real chat window,
[`kubuno-chat-desktop-ui`](../common/kubuno-chat-desktop-ui) - the same views, controls and resources as the Windows app -
run by the Kubuno desktop framework's portable host (the AppKit backend: the native traffic lights and the native menu bar named "Kubuno Chat", the CPU renderer). `--text` keeps the text interface
(`app::TextUi`: the conversation list and the latest messages of one conversation), which is also what the app shows when
no display server is reachable.

```sh
cargo run -p kubuno-chat-desktop-macos -- --sample                            # from desktop/: the chat window on the offline sample
cargo run -p kubuno-chat-desktop-macos -- --sample --dark --culture en        # dark theme, English
cargo run -p kubuno-chat-desktop-macos -- --sample --text --open 2 --limit 5  # text UI: the thread of conversation 2
cargo run -p kubuno-chat-desktop-macos -- --text --filter karim --open karim  # text UI on your account's conversations
```

Without `--sample` the app reads your account's conversations through the token broker of the Kubuno desktop shell, which
must be running and signed in; it never holds a password or a refresh token. `--open` (text UI) takes the number of a
conversation in the list, its id, or a part of its name.

Not available here yet (they arrive with the platform services of the framework): the `kubuno://` URL handler and the
single instance, notifications and the system file dialogs.
