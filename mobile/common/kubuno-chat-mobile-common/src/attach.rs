//! Attaching something to the conversation on screen: photos or files from the OS picker, or a shot of the camera.
//!
//! The paperclip of the composer opens a small sheet (`attach_open`, like the actions panel of a message) offering
//! Photos, Fichiers and, when the device has a camera, Appareil photo. What the OS hands back is read on a worker thread
//! (a video can be large), then each file goes through [`crate::media::send_attachment`]: sealed, uploaded, sent. A file
//! over [`ATTACH_MAX`] is refused with a notice before it is read. The paperclip is hidden when the device has no picker
//! (an Android APK built without the Java glue, a host tool).

use kubuno_mobile_platform::camera::{self, CaptureKind};
use kubuno_mobile_platform::picker::{self, PickKind, PickRequest, PickedFile};
use kubuno_mobile_platform::PlatformError;
use kubuno_mobile_render::{post_ui, Scope};

use crate::media::{self, Attachment};
use crate::{flag, publish, Thread, STATE};

/// The largest attachment read into memory and sent (it is sealed whole before the upload).
pub(crate) const ATTACH_MAX: u64 = 25 * 1024 * 1024;

/// A tap on the paperclip: open or close the sheet.
pub(crate) fn toggle() {
    STATE.with(|s| {
        if let Some(t) = s.borrow_mut().thread.as_mut() {
            t.attach_open = !t.attach_open;
        }
    });
    publish();
}

/// Close the sheet.
pub(crate) fn close() {
    STATE.with(|s| {
        if let Some(t) = s.borrow_mut().thread.as_mut() {
            t.attach_open = false;
        }
    });
    publish();
}

/// "Photos": the gallery, images and videos.
pub(crate) fn pick_photos() {
    pick(PickKind::Media);
}

/// "Fichiers": any file.
pub(crate) fn pick_files() {
    pick(PickKind::Any);
}

fn open_thread_id() -> Option<String> {
    STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.id.clone()))
}

fn pick(kind: PickKind) {
    let Some(conv) = open_thread_id() else { return };
    close();
    picker::pick_files(PickRequest { multiple: true, kind }, move |result| match result {
        Ok(files) => read_in_background(conv, files),
        Err(e) => post_ui(move || finish(conv, Err(e))),
    });
}

/// "Appareil photo": one photo from the system camera.
pub(crate) fn take_photo() {
    let Some(conv) = open_thread_id() else { return };
    close();
    camera::capture(CaptureKind::Photo, move |result| match result {
        Ok(file) => read_in_background(conv, vec![file]),
        Err(e) => post_ui(move || finish(conv, Err(e))),
    });
}

/// Read the files off the UI thread, then hand them over.
fn read_in_background(conv: String, files: Vec<PickedFile>) {
    std::thread::spawn(move || {
        let loaded = load(&files);
        post_ui(move || finish(conv, loaded));
    });
}

/// The attachments for `files`; the error is the notice to show.
pub(crate) fn load(files: &[PickedFile]) -> Result<Vec<Attachment>, PlatformError> {
    let mut out = Vec::new();
    for file in files {
        if file.size > ATTACH_MAX {
            return Err(PlatformError::Invalid(format!("« {} » dépasse {} Mo.", file.name, ATTACH_MAX / (1024 * 1024))));
        }
        let bytes = file.read_all(ATTACH_MAX)?;
        let (width, height) = image_size(&bytes);
        out.push(Attachment { bytes, name: file.name.clone(), mime: file.mime.clone(), width, height });
    }
    Ok(out)
}

/// The picker or the camera answered (UI thread): send what came, or show why nothing did. A conversation left in the
/// meantime drops the files rather than sending them to another one.
fn finish(conv: String, result: Result<Vec<Attachment>, PlatformError>) {
    if open_thread_id().as_deref() != Some(conv.as_str()) {
        return;
    }
    match result {
        Ok(items) => {
            for item in items {
                media::send_attachment(item, "");
            }
        }
        Err(PlatformError::Cancelled) => {}
        Err(e) => {
            log::warn!("KUBUNO: attaching failed: {e}");
            let notice = match e {
                PlatformError::Invalid(text) => text,
                PlatformError::Unsupported(_) => "Indisponible sur cet appareil.".to_string(),
                _ => "Impossible de récupérer le fichier.".to_string(),
            };
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut().filter(|t| t.id == conv) {
                    t.notice = notice;
                }
            });
        }
    }
    publish();
}

/// The scope entries of the paperclip and its sheet.
pub(crate) fn add_scope(scope: Scope, t: &Thread) -> Scope {
    scope
        .set("attach_available", flag(picker::picker_available()))
        .set("attach_open", flag(t.attach_open && picker::picker_available()))
        .set("attach_camera", flag(camera::capture_available()))
}

/// The pixel size of a PNG or JPEG, read from its header (`(None, None)` for anything else): the thread draws a photo in
/// the box of its shape.
pub(crate) fn image_size(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() > 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        let be = |i: usize| u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        return (Some(be(16)), Some(be(20)));
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            match marker {
                0xff => i += 1,
                // Markers without a length.
                0x01 | 0xd0..=0xd8 => i += 2,
                // Start of frame (not DHT, JPG, DAC): height then width.
                0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                    let h = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                    let w = u32::from(u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]));
                    return (Some(w).filter(|w| *w > 0), Some(h).filter(|h| *h > 0));
                }
                _ => i += 2 + usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]])),
            }
        }
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net;
    use crate::testing::{self, reset, serve, test_session, wait_until};
    use crate::Screen;
    use kubuno_mobile_platform::camera::ScriptedCamera;
    use kubuno_mobile_platform::picker::ScriptedPicker;
    use std::sync::Arc;

    /// A tiny valid 1x1 PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
        0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00,
        0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn mock() -> testing::Mock {
        serve(|req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/v1/chat/media/upload") => (200, r#"{ "media_id": "up1", "content_type": "application/octet-stream" }"#.into()),
            ("POST", "/api/v1/chat/conversations/c1/messages") => (
                200,
                r#"{ "message": { "id": "m5", "conversation_id": "c1", "sender_id": "me", "message_type": "image", "encrypted_data": "", "created_at": "2026-10-19T10:00:00Z" } }"#.into(),
            ),
            _ => (404, "{}".into()),
        })
    }

    fn open_conversation(base: &str) {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.screen = Screen::Conversation;
            let mut t = Thread::new("c1".into(), "Alice".into(), false, 2);
            t.status.clear();
            s.thread = Some(t);
            s.session = Some(test_session(base));
        });
    }

    fn scope() -> Scope {
        STATE.with(|s| crate::build_scope(&s.borrow(), 0, testing::utc))
    }

    #[test]
    fn image_headers_give_their_size() {
        assert_eq!(image_size(PNG), (Some(1), Some(1)));
        // SOI, APP0 (length 4), SOF0: 8 bits, height 300, width 400.
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x01, 0x2c, 0x01, 0x90, 0x01, 0x01, 0x11, 0x00];
        assert_eq!(image_size(&jpeg), (Some(400), Some(300)));
        assert_eq!(image_size(b"%PDF-1.7"), (None, None));
        assert_eq!(image_size(&[0xff, 0xd8, 0xff]), (None, None), "a truncated JPEG");
    }

    #[test]
    fn the_sheet_opens_only_where_a_picker_exists() {
        let _ui = testing::ui_lock();
        open_conversation("http://127.0.0.1:9");
        picker::install(Arc::new(picker::UnsupportedPicker("none")));
        toggle();
        let sc = scope();
        assert_eq!((sc.text("attach_available"), sc.text("attach_open")), (Some(""), Some("")), "no picker: no button, no sheet");
        picker::install(Arc::new(ScriptedPicker::default()));
        let sc = scope();
        assert_eq!((sc.text("attach_available"), sc.text("attach_open")), (Some("1"), Some("1")));
        close();
        assert_eq!(scope().text("attach_open"), Some(""));
    }

    #[test]
    fn a_picked_photo_is_sent_to_the_conversation() {
        let _ui = testing::ui_lock();
        let mock = mock();
        open_conversation(&mock.base);
        let picker = Arc::new(ScriptedPicker::default());
        *picker.answer.lock().expect("lock") = Some(Ok(vec![PickedFile::from_bytes("a.png", "image/png", PNG.to_vec())]));
        picker::install(picker.clone());
        toggle();
        pick_photos();
        wait_until(|| STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| t.messages.len() == 1)));
        let requests = picker.requests.lock().expect("lock").clone();
        assert_eq!(requests, vec![PickRequest { multiple: true, kind: PickKind::Media }]);
        assert_eq!(scope().text("attach_open"), Some(""), "the sheet closed");
        let seen = mock.seen();
        assert_eq!(seen.len(), 2);
        let media = net::decode_envelope(seen[1].json()["encrypted_data"].as_str().expect("envelope")).media.expect("media");
        assert_eq!((media.name.as_str(), media.mime.as_str(), media.width, media.height), ("a.png", "image/png", Some(1), Some(1)));
    }

    #[test]
    fn a_camera_shot_goes_the_same_way() {
        let _ui = testing::ui_lock();
        let mock = mock();
        open_conversation(&mock.base);
        let cam = Arc::new(ScriptedCamera::default());
        *cam.answer.lock().expect("lock") = Some(Ok(PickedFile::from_bytes("capture.jpg", "image/jpeg", PNG.to_vec())));
        camera::install(cam.clone());
        assert_eq!(scope().text("attach_camera"), Some("1"));
        take_photo();
        wait_until(|| STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| t.messages.len() == 1)));
        assert_eq!(*cam.requests.lock().expect("lock"), vec![CaptureKind::Photo]);
        assert_eq!(mock.seen().len(), 2);
    }

    #[test]
    fn a_cancelled_pick_is_silent_a_big_file_is_refused_and_a_late_answer_is_dropped() {
        let _ui = testing::ui_lock();
        open_conversation("http://127.0.0.1:9");
        picker::install(Arc::new(ScriptedPicker::default())); // no answer scripted: cancelled
        pick_files();
        wait_until(|| true);
        assert_eq!(scope().text("thread_has_notice"), Some(""));

        let big = PickedFile::new("film.mp4", "video/mp4", ATTACH_MAX + 1, Arc::new(picker::BytesSource(Vec::new())));
        let err = load(&[big]).err().expect("refused");
        assert!(err.to_string().contains("film.mp4"), "{err}");
        finish("c1".into(), Err(err));
        assert_eq!(scope().text("thread_has_notice"), Some("1"));
        assert!(scope().text("thread_notice").unwrap_or_default().contains("25 Mo"));

        // The user left the conversation before the picker answered: nothing is sent, nothing is shown.
        STATE.with(|s| s.borrow_mut().thread.as_mut().expect("thread").notice.clear());
        finish("other".into(), Err(PlatformError::Invalid("x".into())));
        assert_eq!(scope().text("thread_has_notice"), Some(""));
    }
}
