# Kubuno Chat - desktop apps

The native desktop clients of the chat module: ONE Cargo workspace (`Cargo.toml` here) for every operating system,
independent of the server's (`server/`).

| Folder | App | Status |
|---|---|---|
| [`common/`](common/kubuno-chat-desktop-common) | the portable app: conversation and message model, chat state, offline sample, the `/api/v1/chat` client and its realtime WebSocket, localised labels, platform extension points, a text interface | alpha |
| [`common/kubuno-chat-desktop-ui`](common/kubuno-chat-desktop-ui) | the portable chat window: the `.kbview` forms and user controls, the message thread, the resources; run by every entry point | alpha |
| [`windows/`](windows/README.md) | Kubuno Chat for Windows (`kubuno-chat.exe`, crate `kubuno-chat-desktop`) | alpha |
| [`linux/`](linux/README.md) | Kubuno Chat for Linux (`kubuno-chat-desktop`): the common app with the chat window (or its text interface with `--text`) | alpha |
| [`macos/`](macos/README.md) | Kubuno Chat for macOS (`kubuno-chat-desktop`): the common app with the chat window (or its text interface with `--text`) | alpha |

`kubuno-chat-desktop-common` builds for every target: no `windows` crate, no UI framework. The window itself is the portable `kubuno-chat-desktop-ui`. The Windows folder holds only what Windows does
differently (the splash screen, the single instance, the manifest and icon); Linux and macOS are thin entry points
that run the common app with the same window.

The apps are built on the Kubuno desktop framework, the `desktop/` folder of [`kubuno/core`](https://github.com/kubuno/core),
taken by git tag (`desktop-v<version>-alpha`) and linked statically: an app builds from this repository alone. At run
time it needs **Kubuno Desktop** (the shell, also from `kubuno/core`) installed beside it, as a service: the shell's token
broker lends the access tokens to the user's Kubuno accounts over a named pipe; the app holds no refresh token.

The desktop app moved here from the former `kubuno/desktop` repository (`windows/src/chat`) with its history in October 2026, when every
module repository started to hold all its clients (server, web frontend, desktop, and later mobile).
