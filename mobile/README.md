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
├── android/build-apk.sh                          builds the APK with the Java glue (picker, camera, notification taps)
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
new direct and group conversations, live updates (WebSocket with catch-up after a reconnection), reactions (drawn as
colour emoji), replies, editing and deleting one's messages, photos in threads (JPEG and PNG, with a full-screen
viewer), presence (status of the other person, one's own status), an offline cache (list and recent messages, in the
app's private cache directory), **attachments** (a paperclip in the composer: photos / videos, files, or a camera shot;
sealed, uploaded and sent), **long press** on a message for its actions (a tap still works), and **local notifications**
for new messages (a tap opens the conversation).

These use the shared platform services of `core/mobile` (`kubuno-mobile-platform`: picker, camera, notifications,
storage). Where the device has no implementation the feature hides itself: the paperclip shows only when a picker is
installed.

## Android: the Java glue

The picker, the camera and the notification taps need the shell's small Java class (`KubunoActivity`, in the
`kubuno-mobile-shell-android` crate). This crate's `Cargo.toml` already declares it (`has_code`, the activity name,
`singleTop`, `POST_NOTIFICATIONS`), and `android/build-apk.sh` builds the APK with the glue
(`bash android/build-apk.sh --target aarch64-linux-android`; it finds the shell crate through `cargo metadata`, no core
checkout needed). **Both only take effect once this app pins a core tag that contains the glue** (`mobile-v0.1.3-alpha`
or later; the app is on `mobile-v0.1.2-alpha` today): until then an APK built here reports the picker and the camera as
unavailable, the paperclip is hidden, and `build-apk.sh` stops with a message saying so. iOS needs no glue (add
`NSCameraUsageDescription` to the `Info.plist`).

Gaps, and why:

- **Calls.** Voice and video calls need WebRTC (media capture, codecs, ICE); there is no portable Rust WebRTC path in
  the mobile shells, so calls are left out. The call signalling events are ignored.
- **Push notifications.** The notifications are local: they are posted when the live socket receives a message, so they
  only arrive while the app's process runs. Remote push (FCM / APNs) needs a push provider and a server-side sender, which
  the shells and the module do not have. The shells also give no foreground / background signal, so a message for another
  conversation notifies even while the app is open on the list.
- **Opening or playing attachments.** Videos, voice messages and documents show as a labelled line; there is no "open
  with" or player yet, and no voice-message recording. The camera takes photos (no video clip, no cropping).
- **Attachment size.** An attachment is read and sealed in memory: files over 25 MB are refused, and there is no
  upload progress.

## Build

The shared mobile crates come from `kubuno/core` by git tag (`mobile-v*`), so this repository builds on its own.

```bash
# Portable app: tests, and the screens rendered to PNG files (any OS).
cargo test -p kubuno-chat-mobile-common
cargo run  -p kubuno-chat-mobile-common --example render_views -- <font.ttf> <out-dir>

# Android APK (needs the Android SDK + NDK and cargo-apk; with the Java glue: bash android/build-apk.sh --target ..., see above).
cd android/kubuno-chat-mobile-android && cargo apk build --target x86_64-linux-android

# iOS (on a Mac with the iOS SDK).
cargo build -p kubuno-chat-mobile-ios --target aarch64-apple-ios-sim
```
