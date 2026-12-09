# Kubuno Chat - desktop apps

The native desktop clients of the chat module, one folder per operating system:

| Folder | App | Status |
|---|---|---|
| [`windows/`](windows/README.md) | Kubuno Chat for Windows (`kubuno-chat.exe`, crate `kubuno-chat-desktop`) | alpha |
| [`linux/`](linux/README.md) | Kubuno Chat for Linux | not written yet |
| [`macos/`](macos/README.md) | Kubuno Chat for macOS | not written yet |

Each folder is a Cargo workspace of its own, independent of the server's (`server/`). The apps are built
on the Kubuno desktop framework, the `desktop/` folder of [`kubuno/core`](https://github.com/kubuno/core), taken by git tag
(`desktop-v<version>-alpha`) and linked statically: an app builds from this repository alone. At run time it needs
**Kubuno Desktop** (the shell, also from `kubuno/core`) installed beside it, as a service: the shell's token broker
lends the access tokens to the user's Kubuno accounts over a named pipe; the app holds no refresh token.

The desktop app moved here from the former `kubuno/desktop` repository (`windows/src/chat`) with its history in October 2026, when every
module repository started to hold all its clients (server, web frontend, desktop, and later mobile).
