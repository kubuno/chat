# Kubuno Chat for Linux

`kubuno-chat-desktop-linux` (binary `kubuno-chat-desktop`): the app of
[`../common`](../common/kubuno-chat-desktop-common) with the portable platform, and its text interface
(`app::TextUi`: the conversation list and the latest messages of one conversation) until the Kubuno desktop framework
renders on Linux. Linux overrides nothing yet: its native window and services will join this folder as implementations
of the extension points of `kubuno_chat_desktop_common::platform`.

```sh
cargo run -p kubuno-chat-desktop-linux -- --sample                    # from desktop/: the offline sample
cargo run -p kubuno-chat-desktop-linux -- --sample --open 2 --limit 5 # also print the thread of conversation 2
cargo run -p kubuno-chat-desktop-linux -- --filter karim --open karim # your account's conversations
```

Without `--sample` the app reads your account's conversations (and, with `--open`, one thread) through the token broker
of the Kubuno desktop shell, which must be running and signed in; it never holds a password or a refresh token, and it
is read-only. `--open` takes the number of a conversation in the list, its id, or a part of its name.
