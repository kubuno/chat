# Kubuno Chat - mobile app

The Android and iOS app of Kubuno Chat, written in Rust with Kubuno views (`.kbview`), and laid out like the
desktop app (`../desktop`): one Cargo workspace (`Cargo.toml`), one folder per role.

```
mobile/
├── Cargo.toml                                    the mobile Cargo workspace
├── common/kubuno-chat-mobile-common/      the complete app, portable
│   ├── src/views/*.kbview                        the screens, edited in Visual Studio
│   └── examples/render_views.rs                  render the screens to PNG, no device needed
├── android/kubuno-chat-mobile-android/    the APK's entry point (package com.kubuno.chat, launcher icon)
└── ios/kubuno-chat-mobile-ios/            the iOS app's entry point
```

The screens are rendered by the **shared Kubuno mobile renderer** and run by the **shared Android / iOS shells** -
both in the core repository (`core/mobile`), common to every module's mobile app. This repository holds the
Kubuno Chat app only.

In Visual Studio the projects are in the module's solution, under `Mobile/Common`, `Mobile/Android` and
`Mobile/iOS`.

## Migration status

This app is the Visual Studio (Kubuno views) migration of the module's Kotlin/Jetpack Compose app, which lived in
`mobile/` before this layout and stays in the git history as the functional reference. The screens are converted
and most of the behaviour is migrated.

Done: sign-in, the conversation list, reading a thread, sending text messages (with a retry), marking read,
new direct and group conversations, live updates (WebSocket with catch-up after a reconnection), reactions, replies,
editing and deleting one's messages, photos in threads (JPEG and PNG, with a full-screen viewer), presence (status of
the other person, one's own status) and an offline cache (list and recent messages, in the OS secure store).

Gaps, and why:

- **Calls.** Voice and video calls need WebRTC (media capture, codecs, ICE); there is no portable Rust WebRTC path in
  the mobile shells, so calls are left out. The call signalling events are ignored.
- **Notifications.** The Kotlin app relied on Firebase push and the Android notification APIs; the shells have no push or
  notification bridge yet. This needs a shell-side capability in `core/mobile`, not module code.
- **Picking and sending an attachment.** Sealing, uploading and sending is implemented (`send_attachment`) but the shells
  have no file or photo picker, so no screen offers it. Videos, voice messages and documents show as a labelled line:
  there is no "open with" / player bridge either.
- **Colour emoji.** The renderer skips colour emoji glyphs, so reactions are shown as words (Pouce, Cœur, Rire...).
- **Long press.** The renderer has no long-press event: message actions open by tapping a message.

## Build

The shared mobile crates come from `kubuno/core` by git tag (`mobile-v*`), so this repository builds on its own.

```bash
# Portable app: tests, and the screens rendered to PNG files (any OS).
cargo test -p kubuno-chat-mobile-common
cargo run  -p kubuno-chat-mobile-common --example render_views -- <font.ttf> <out-dir>

# Android APK (needs the Android SDK + NDK and cargo-apk).
cd android/kubuno-chat-mobile-android && cargo apk build --target x86_64-linux-android

# iOS (on a Mac with the iOS SDK).
cargo build -p kubuno-chat-mobile-ios --target aarch64-apple-ios-sim
```
