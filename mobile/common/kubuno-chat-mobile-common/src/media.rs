//! Attachments: showing the photos of a thread and sending an attachment.
//!
//! An attachment is an AES-256-GCM blob the module stores; its key and IV travel in the message envelope (the web
//! client does the same, see the note in `net.rs`), so this app downloads the blob, opens it, and hands the bytes to the
//! renderer's image registry under the blob's id (`Image="{Bind image_key}"`). The renderer decodes JPEG and PNG: a photo
//! in another format, a video, a voice message or a document shows as a labelled line instead - this app has no way yet
//! to open or play them (the shells have no "open with" / player bridge, see the README's gaps).
//!
//! Sending is the same path backwards ([`send_attachment`]): seal the bytes, upload them, send the message. There is no
//! file or photo picker in the shells yet, so no screen offers it; a shell that gains a picker calls it.
//!
//! The renderer cannot bind a size, so a photo is drawn in one of three boxes chosen from its shape: square,
//! landscape or portrait (cropped to fill, as the renderer's `Image` does).

use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{AeadCore, Aes256Gcm, Nonce};
use kubuno_mobile_account::{spawn, ApiError};
use kubuno_mobile_render::{post_ui, register_dynamic_image, unregister_dynamic_image, Scope};

use crate::net::{self, Media, Message};
use crate::{api, begin_sign_in, flag, publish, session_expired, Screen, State, STATE};

/// The most photos downloaded at the same time.
const PARALLEL: usize = 4;
/// The most photos remembered (the renderer keeps their bytes in a byte-capped store of its own).
const KEPT: usize = 64;

/// Where the download of a photo stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fetch {
    Loading,
    Ready,
    Failed,
}

/// The box a photo is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Square,
    Landscape,
    Portrait,
}

/// A fresh key and IV, and `plain` sealed with them: `(ciphertext + tag, key, iv)`, key and IV in base64url.
pub(crate) fn seal(plain: &[u8]) -> Option<(Vec<u8>, String, String)> {
    let key = Aes256Gcm::generate_key(OsRng);
    let iv = Aes256Gcm::generate_nonce(&mut OsRng);
    let sealed = Aes256Gcm::new(&key).encrypt(&iv, plain).ok()?;
    Some((sealed, net::base64url_encode(&key), net::base64url_encode(&iv)))
}

/// Open a blob with the key and IV of its envelope (the 128-bit tag is the last 16 bytes, as WebCrypto writes it).
/// `None` for a wrong key or a blob that was altered.
pub(crate) fn open(key: &str, iv: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let key = net::base64_decode(key).filter(|k| k.len() == 32)?;
    let iv = net::base64_decode(iv).filter(|i| i.len() == 12)?;
    Aes256Gcm::new_from_slice(&key).ok()?.decrypt(Nonce::from_slice(&iv), sealed).ok()
}

/// Whether the renderer can show this attachment as a photo (it decodes JPEG and PNG only).
pub(crate) fn is_photo(media: &Media) -> bool {
    matches!(media.kind.as_str(), "image" | "sticker") && matches!(media.mime.as_str(), "image/jpeg" | "image/jpg" | "image/png")
}

/// The box for a photo of `width` x `height` (square when unknown).
pub(crate) fn shape_of(width: Option<u32>, height: Option<u32>) -> Shape {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let ratio = f64::from(w) / f64::from(h);
            if ratio > 1.15 {
                Shape::Landscape
            } else if ratio < 0.87 {
                Shape::Portrait
            } else {
                Shape::Square
            }
        }
        _ => Shape::Square,
    }
}

/// A size as a person reads it: `850 o`, `12 Ko`, `1,2 Mo`.
pub(crate) fn human_size(bytes: u64) -> String {
    const KO: u64 = 1024;
    const MO: u64 = KO * 1024;
    if bytes < KO {
        format!("{bytes} o")
    } else if bytes < MO {
        format!("{} Ko", bytes / KO)
    } else {
        let tenths = bytes * 10 / MO;
        format!("{},{} Mo", tenths / 10, tenths % 10)
    }
}

/// What a message row shows of its attachment.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Row {
    /// The bubble's text: the message itself, or the caption of an attachment.
    pub text: String,
    /// The labelled line standing for an attachment that is not (yet) a photo on screen.
    pub note: String,
    /// The photo to draw: its id (the image key) and its box.
    pub photo: Option<(String, Shape)>,
}

/// The attachment parts of the row of `m`.
pub(crate) fn row(s: &State, m: &Message) -> Row {
    let Some(media) = m.content.media.as_ref().filter(|_| !m.deleted) else {
        return Row { text: m.body(), ..Row::default() };
    };
    let caption = m.content.text.as_deref().map(str::trim).unwrap_or_default().to_string();
    let state = s.media.get(&media.media_id).copied();
    if is_photo(media) && state == Some(Fetch::Ready) {
        return Row { text: caption, note: String::new(), photo: Some((media.media_id.clone(), shape_of(media.width, media.height))) };
    }
    let mut note = media.label();
    if media.size > 0 && !media.voice && !matches!(media.kind.as_str(), "image" | "sticker" | "gif") {
        note = format!("{note} · {}", human_size(media.size));
    }
    if is_photo(media) {
        match state {
            Some(Fetch::Failed) => note.push_str(" · indisponible"),
            _ => note.push_str(" · chargement…"),
        }
    }
    Row { text: caption, note, photo: None }
}

/// The scope entries of a row.
pub(crate) fn add_row_scope(scope: Scope, r: &Row) -> Scope {
    let shape = r.photo.as_ref().map(|p| p.1);
    scope
        .set("text", r.text.clone())
        .set("has_text", flag(!r.text.is_empty()))
        .set("has_note", flag(!r.note.is_empty()))
        .set("media_note", r.note.clone())
        .set("has_image", flag(r.photo.is_some()))
        .set("image_key", r.photo.as_ref().map(|p| p.0.clone()).unwrap_or_default())
        .set("img_square", flag(shape == Some(Shape::Square)))
        .set("img_landscape", flag(shape == Some(Shape::Landscape)))
        .set("img_portrait", flag(shape == Some(Shape::Portrait)))
}

/// Start the downloads of the photos of the open thread that are not held yet (a few at a time; the rest follow as
/// these finish).
pub(crate) fn fetch_missing() {
    let Some(api) = api() else { return };
    let wanted: Vec<Media> = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let loading = s.media.values().filter(|f| **f == Fetch::Loading).count();
        let Some(t) = s.thread.as_ref() else { return Vec::new() };
        // Newest first: the photos at the bottom are the ones in view.
        let candidates: Vec<Media> = t
            .messages
            .iter()
            .rev()
            .filter(|m| !m.deleted)
            .filter_map(|m| m.content.media.clone())
            .filter(|media| is_photo(media) && !s.media.contains_key(&media.media_id))
            .take(PARALLEL.saturating_sub(loading))
            .collect();
        if s.media.len() + candidates.len() > KEPT {
            let drop: Vec<String> = s.media.iter().filter(|(_, f)| **f != Fetch::Loading).map(|(k, _)| k.clone()).collect();
            for key in drop {
                s.media.remove(&key);
                unregister_dynamic_image(&key);
            }
        }
        for media in &candidates {
            s.media.insert(media.media_id.clone(), Fetch::Loading);
        }
        candidates
    });
    for media in wanted {
        let api = api.clone();
        spawn(async move {
            let bytes = match net::download_blob(&api, &media.media_id).await {
                Ok(sealed) => Ok(open(&media.key, &media.iv, &sealed)),
                Err(e) => Err(e),
            };
            post_ui(move || finish_download(media.media_id, bytes));
        });
    }
}

/// A photo came back (`Ok(None)`: the bytes could not be opened): hand it to the renderer.
pub(crate) fn finish_download(media_id: String, result: Result<Option<Vec<u8>>, ApiError>) {
    match result {
        Ok(Some(bytes)) => {
            register_dynamic_image(&media_id, &bytes);
            STATE.with(|s| s.borrow_mut().media.insert(media_id, Fetch::Ready));
        }
        Ok(None) => {
            log::warn!("KUBUNO: an attachment could not be opened");
            STATE.with(|s| s.borrow_mut().media.insert(media_id, Fetch::Failed));
        }
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: attachment download failed: {e}");
            STATE.with(|s| s.borrow_mut().media.insert(media_id, Fetch::Failed));
        }
    }
    publish();
    // The next photos, if some were waiting for a free slot.
    fetch_missing();
}

/// A tap on a photo (`item` = its row of the message list): show it full screen.
pub(crate) fn open_viewer(item: Option<usize>) {
    let opened = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let t = s.thread.as_ref()?;
        let m = crate::thread_rows(&s, t).into_iter().nth(item?)?.0;
        let media = m.content.media.as_ref()?;
        if !is_photo(media) || s.media.get(&media.media_id) != Some(&Fetch::Ready) {
            return None;
        }
        let caption = m.content.text.clone().unwrap_or_default();
        let shape = shape_of(media.width, media.height);
        s.viewer = Some(Viewer { key: media.media_id.clone(), caption, shape });
        s.screen = Screen::Viewer;
        Some(())
    });
    if opened.is_some() {
        publish();
    }
}

/// Back from the viewer to the thread.
pub(crate) fn close_viewer() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.viewer = None;
        s.screen = Screen::Conversation;
    });
    publish();
}

/// The photo on the viewer screen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Viewer {
    pub key: String,
    pub caption: String,
    pub shape: Shape,
}

/// The scope entries of the viewer screen.
pub(crate) fn add_viewer_scope(scope: Scope, v: &Viewer) -> Scope {
    scope
        .set("viewer_key", v.key.clone())
        .set("viewer_square", flag(v.shape == Shape::Square))
        .set("viewer_landscape", flag(v.shape == Shape::Landscape))
        .set("viewer_portrait", flag(v.shape == Shape::Portrait))
        .set("viewer_has_caption", flag(!v.caption.trim().is_empty()))
        .set("viewer_caption", v.caption.clone())
}

/// What an attachment to send is: its bytes and what the module needs to name it.
pub struct Attachment {
    pub bytes: Vec<u8>,
    pub name: String,
    /// The MIME type (`image/jpeg`…): it also decides the kind of the message.
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// The kind of attachment a MIME type is.
fn kind_of(mime: &str) -> &'static str {
    match mime.split('/').next().unwrap_or_default() {
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        _ => "file",
    }
}

/// Send `attachment` to the conversation on screen, with an optional caption: seal it, upload it, send the message,
/// and show it in the thread once the module has it. Called by a shell that has a file or photo picker (none does yet).
pub fn send_attachment(attachment: Attachment, caption: &str) {
    let Some(api) = api() else { return };
    let Some(conv_id) = STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.id.clone())) else { return };
    let caption = caption.trim().to_string();
    spawn(async move {
        let result: Result<Message, ApiError> = async {
            let Some((sealed, key, iv)) = seal(&attachment.bytes) else {
                return Err(ApiError::Decode("the attachment could not be sealed".into()));
            };
            let media_id = net::upload_blob(&api, &sealed).await?;
            let media = Media {
                media_id,
                kind: kind_of(&attachment.mime).to_string(),
                name: attachment.name,
                voice: false,
                key,
                iv,
                mime: attachment.mime,
                size: attachment.bytes.len() as u64,
                width: attachment.width,
                height: attachment.height,
            };
            net::send_media(&api, &conv_id, &media, &caption, &net::new_nonce()).await
        }
        .await;
        post_ui(move || finish_attachment(conv_id, result));
    });
}

/// The module stored the attachment message (or refused it).
pub(crate) fn finish_attachment(conv_id: String, result: Result<Message, ApiError>) {
    match result {
        Ok(message) => {
            STATE.with(|s| crate::confirm_sent(&mut s.borrow_mut(), &conv_id, "", message));
            fetch_missing();
        }
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: sending the attachment failed: {e}");
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut().filter(|t| t.id == conv_id) {
                    t.notice = "La pièce jointe n'a pas pu être envoyée.".into();
                }
            });
        }
    }
    publish();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Content;
    use crate::testing::{self, reset, serve, test_session, wait_until};
    use crate::Thread;

    #[test]
    fn the_seal_matches_the_nist_gcm_vector_and_round_trips() {
        // NIST GCM test case 14: a zero key, a zero IV, one zero block.
        let key = net::base64url_encode(&[0u8; 32]);
        let iv = net::base64url_encode(&[0u8; 12]);
        let sealed = Aes256Gcm::new_from_slice(&[0u8; 32]).expect("key").encrypt(Nonce::from_slice(&[0u8; 12]), [0u8; 16].as_slice()).expect("seal");
        let hex: String = sealed.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919", "ciphertext then the 16-byte tag");
        assert_eq!(open(&key, &iv, &sealed).as_deref(), Some([0u8; 16].as_slice()));
        // Our own seal opens with the key and IV it returns, and not with others, nor once altered.
        let (blob, k, i) = seal(b"photo bytes").expect("seal");
        assert_eq!(blob.len(), b"photo bytes".len() + 16);
        assert_eq!(open(&k, &i, &blob).as_deref(), Some(b"photo bytes".as_slice()));
        assert_eq!(open(&key, &iv, &blob), None);
        let mut altered = blob;
        altered[0] ^= 1;
        assert_eq!(open(&k, &i, &altered), None);
        assert_eq!(open("short", &i, &altered), None);
    }

    fn photo(id: &str, mime: &str, w: Option<u32>, h: Option<u32>, key: &str, iv: &str) -> Message {
        Message {
            id: format!("m-{id}"),
            conversation_id: "c1".into(),
            sender_id: "u2".into(),
            created_ms: 1,
            content: Content {
                text: Some("Vue du lac".into()),
                media: Some(Media {
                    media_id: id.into(),
                    kind: "image".into(),
                    name: "lac.jpg".into(),
                    voice: false,
                    key: key.into(),
                    iv: iv.into(),
                    mime: mime.into(),
                    size: 4_000,
                    width: w,
                    height: h,
                }),
                ..Content::default()
            },
            ..Message::default()
        }
    }

    #[test]
    fn photos_pick_their_box_and_sizes_read_like_a_person_writes_them() {
        assert_eq!(shape_of(Some(4000), Some(3000)), Shape::Landscape);
        assert_eq!(shape_of(Some(3000), Some(4000)), Shape::Portrait);
        assert_eq!(shape_of(Some(1000), Some(1000)), Shape::Square);
        assert_eq!(shape_of(None, Some(5)), Shape::Square);
        assert_eq!(shape_of(Some(0), Some(0)), Shape::Square);
        assert_eq!((human_size(850).as_str(), human_size(12 * 1024).as_str(), human_size(1_300_000).as_str()), ("850 o", "12 Ko", "1,2 Mo"));
    }

    #[test]
    fn a_row_shows_the_photo_once_ready_and_a_labelled_line_before() {
        let _ui = testing::ui_lock();
        reset();
        let m = photo("img1", "image/jpeg", Some(400), Some(300), "k", "i");
        let s = |f: Option<Fetch>| {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.media.clear();
                if let Some(f) = f {
                    st.media.insert("img1".into(), f);
                }
            });
            STATE.with(|st| row(&st.borrow(), &m))
        };
        assert_eq!(s(None).note, "Photo · chargement…");
        assert_eq!(s(Some(Fetch::Failed)).note, "Photo · indisponible");
        let ready = s(Some(Fetch::Ready));
        assert_eq!((ready.text.as_str(), ready.note.as_str()), ("Vue du lac", ""));
        assert_eq!(ready.photo, Some(("img1".into(), Shape::Landscape)));
        let scope = add_row_scope(Scope::new(), &ready);
        assert_eq!((scope.text("has_image"), scope.text("img_landscape"), scope.text("img_square")), (Some("1"), Some("1"), Some("")));
        assert_eq!(scope.text("image_key"), Some("img1"));
        // A document: its name and size, no photo, whatever the state.
        let mut file = m.clone();
        file.content.media = Some(Media { kind: "file".into(), mime: "application/pdf".into(), name: "Budget.pdf".into(), size: 2_500_000, ..file.content.media.clone().expect("media") });
        let r = STATE.with(|st| row(&st.borrow(), &file));
        assert_eq!(r.note, "Document : Budget.pdf · 2,3 Mo");
        // A photo in a format the renderer cannot decode is a line too.
        let mut webp = m.clone();
        webp.content.media.as_mut().expect("media").mime = "image/webp".into();
        assert_eq!(STATE.with(|st| row(&st.borrow(), &webp)).note, "Photo");
        // Plain text is untouched; a deletion shows its notice.
        let text = Message { content: Content { text: Some("Salut".into()), ..Content::default() }, ..Message::default() };
        assert_eq!(STATE.with(|st| row(&st.borrow(), &text)).text, "Salut");
        let gone = Message { deleted: true, ..m };
        assert_eq!(STATE.with(|st| row(&st.borrow(), &gone)).text, net::DELETED_TEXT);
    }

    /// A tiny valid 1x1 PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
        0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00,
        0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn a_photo_is_downloaded_opened_and_registered() {
        let _ui = testing::ui_lock();
        let (sealed, key, iv) = seal(PNG).expect("seal");
        let served = sealed.clone();
        let mock = serve_blob(served);
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.screen = Screen::Conversation;
            let mut t = Thread::new("c1".into(), "Alice".into(), false, 2);
            t.status.clear();
            t.messages = vec![photo("img7", "image/png", Some(1), Some(1), &key, &iv)];
            s.thread = Some(t);
            s.session = Some(test_session(&mock.base));
        });
        fetch_missing();
        assert_eq!(STATE.with(|s| s.borrow().media.get("img7").copied()), Some(Fetch::Loading));
        fetch_missing(); // not asked twice
        wait_until(|| STATE.with(|s| s.borrow().media.get("img7").copied()) == Some(Fetch::Ready));
        assert_eq!(mock.seen().len(), 1);
        assert_eq!(mock.seen()[0].target, "/api/v1/chat/media/img7");
        // Tapping the photo opens the viewer, and back returns to the thread.
        open_viewer(Some(0));
        assert_eq!(crate::screen(), Screen::Viewer);
        let scope = STATE.with(|s| crate::build_scope(&s.borrow(), 0, testing::utc));
        assert_eq!((scope.text("viewer_key"), scope.text("viewer_square"), scope.text("viewer_caption")), (Some("img7"), Some("1"), Some("Vue du lac")));
        close_viewer();
        assert_eq!(crate::screen(), Screen::Conversation);
    }

    #[test]
    fn an_unopenable_or_missing_blob_is_marked_failed() {
        let _ui = testing::ui_lock();
        reset();
        finish_download("a".into(), Ok(None));
        finish_download("b".into(), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        STATE.with(|s| assert_eq!((s.borrow().media.get("a").copied(), s.borrow().media.get("b").copied()), (Some(Fetch::Failed), Some(Fetch::Failed))));
        // Only a photo that is ready opens.
        open_viewer(Some(0));
        assert_ne!(crate::screen(), Screen::Viewer);
    }

    /// A mock that serves `blob` for every GET (the module's download answers raw bytes).
    fn serve_blob(blob: Vec<u8>) -> testing::Mock {
        testing::serve_bytes(move |_| (200, blob.clone()))
    }

    #[test]
    fn an_attachment_is_sealed_uploaded_and_sent() {
        let _ui = testing::ui_lock();
        let mock = serve(|req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/v1/chat/media/upload") => (200, r#"{ "media_id": "up1", "content_type": "application/octet-stream" }"#.into()),
            ("POST", "/api/v1/chat/conversations/c1/messages") => (
                200,
                r#"{ "message": { "id": "m5", "conversation_id": "c1", "sender_id": "me", "message_type": "image", "encrypted_data": "", "created_at": "2026-10-19T10:00:00Z" } }"#.into(),
            ),
            _ => (404, "{}".into()),
        });
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.screen = Screen::Conversation;
            let mut t = Thread::new("c1".into(), "Alice".into(), false, 2);
            t.status.clear();
            s.thread = Some(t);
            s.session = Some(test_session(&mock.base));
        });
        send_attachment(Attachment { bytes: PNG.to_vec(), name: "a.png".into(), mime: "image/png".into(), width: Some(1), height: Some(1) }, " Voilà ");
        wait_until(|| STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| t.messages.len() == 1)));
        let seen = mock.seen();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].body.contains("name=\"file\"") && seen[0].body.contains("filename=\"blob.bin\""));
        let body = seen[1].json();
        assert_eq!((body["message_type"].as_str(), body["media_meta"]["media_id"].as_str(), body["media_meta"]["kind"].as_str()), (Some("image"), Some("up1"), Some("image")));
        // The envelope carries the key and IV that open the uploaded bytes, and the caption.
        let content = net::decode_envelope(body["encrypted_data"].as_str().expect("envelope"));
        let media = content.media.expect("media");
        assert_eq!((content.text.as_deref(), media.media_id.as_str(), media.mime.as_str(), media.size), (Some("Voilà"), "up1", "image/png", PNG.len() as u64));
        assert_eq!((media.key.len(), media.iv.len()), (43, 16), "a 32-byte key and a 12-byte IV, base64url");
    }

    #[test]
    fn kinds_follow_the_mime_type() {
        assert_eq!((kind_of("image/png"), kind_of("video/mp4"), kind_of("audio/ogg"), kind_of("application/pdf")), ("image", "video", "audio", "file"));
    }
}
