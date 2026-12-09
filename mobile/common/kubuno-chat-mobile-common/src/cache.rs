//! The offline cache: the conversation list and the newest messages of the conversations opened last, kept on the
//! phone so the app opens on something and reads without a connection.
//!
//! It lives in the app's private cache directory (`kubuno_mobile_platform::storage::AppDir::cache()`), which the OS may
//! empty when space runs short - which is fine for a cache: the app just fetches again. Layout, one folder per account
//! (`chat/<server>.<user>/`): `list.json`, `index.json` (the threads kept, least recently opened first) and one
//! `thread-<id>.json` per cached thread (at most [`THREADS_MAX`], the least recently opened one leaves first). An entry
//! carries a format version; one that cannot be read is ignored. Photos are not cached (they download again) and neither
//! are the messages waiting to be sent. Signing out clears the account's folder.
//!
//! Earlier versions kept the cache in the OS secret store; [`purge_legacy`] deletes those entries when a session opens
//! (the cache is not worth migrating: it refills on the first load).
//!
//! Reads happen on the UI thread when a session opens or a thread is opened (small files); writes run on the
//! background runtime.

use kubuno_mobile_account::{platform_store, spawn, SecretStore};
use kubuno_mobile_platform::storage::AppDir;
use serde::{Deserialize, Serialize};

use crate::net::{Conversation, Message};
use crate::{State, STATE};

/// The most conversations whose messages are kept.
pub(crate) const THREADS_MAX: usize = 10;
/// The most messages kept per conversation (the newest).
pub(crate) const MESSAGES_MAX: usize = 50;
/// The version of the stored format.
const VERSION: u32 = 1;

/// One stored entry.
#[derive(Serialize, Deserialize)]
struct Entry<T> {
    v: u32,
    data: T,
}

/// `text` reduced to characters that are safe in a file name (anything else becomes `_`).
fn safe(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// The path, under the cache directory, of `what` for `account`.
fn rel(account: &str, what: &str) -> String {
    format!("chat/{}/{}.json", safe(account), what)
}

fn thread_name(conv_id: &str) -> String {
    format!("thread-{}", safe(conv_id))
}

fn put<T: Serialize>(dir: &AppDir, account: &str, what: &str, data: &T) {
    match serde_json::to_vec(&Entry { v: VERSION, data }) {
        Ok(json) => {
            if let Err(e) = dir.write(&rel(account, what), &json) {
                log::warn!("KUBUNO: cache write failed: {e}");
            }
        }
        Err(e) => log::warn!("KUBUNO: cache encode failed: {e}"),
    }
}

fn get<T: for<'de> Deserialize<'de>>(dir: &AppDir, account: &str, what: &str) -> Option<T> {
    let bytes = dir.read(&rel(account, what)).ok().flatten()?;
    let entry: Entry<T> = serde_json::from_slice(&bytes).ok()?;
    (entry.v == VERSION).then_some(entry.data)
}

/// Keep the conversation list.
pub(crate) fn save_list(dir: &AppDir, account: &str, rows: &[Conversation]) {
    put(dir, account, "list", &rows);
}

/// The conversation list kept last time.
pub(crate) fn load_list(dir: &AppDir, account: &str) -> Option<Vec<Conversation>> {
    get(dir, account, "list")
}

/// Keep the newest messages of a conversation, and remember it among the most recently opened ones: when there are
/// more than [`THREADS_MAX`], the one opened longest ago is forgotten.
pub(crate) fn save_thread(dir: &AppDir, account: &str, conv_id: &str, messages: &[Message]) {
    let start = messages.len().saturating_sub(MESSAGES_MAX);
    put(dir, account, &thread_name(conv_id), &&messages[start..]);
    let mut index: Vec<String> = get(dir, account, "index").unwrap_or_default();
    index.retain(|c| c != conv_id);
    index.push(conv_id.to_string());
    while index.len() > THREADS_MAX {
        let old = index.remove(0);
        if let Err(e) = dir.remove(&rel(account, &thread_name(&old))) {
            log::warn!("KUBUNO: cache delete failed: {e}");
        }
    }
    put(dir, account, "index", &index);
}

/// The messages kept for a conversation (oldest first).
pub(crate) fn load_thread(dir: &AppDir, account: &str, conv_id: &str) -> Option<Vec<Message>> {
    get(dir, account, &thread_name(conv_id))
}

/// Forget everything kept for the account.
pub(crate) fn clear(dir: &AppDir, account: &str) {
    let folder = format!("chat/{}", safe(account));
    for name in dir.list(&folder).unwrap_or_default() {
        let _ = dir.remove(&format!("{folder}/{name}"));
    }
}

/// Delete what older versions kept in the OS secret store (`kubuno.chat.cache.<account>.…`): the list, the index and
/// the threads it names.
pub(crate) fn purge_legacy(store: &dyn SecretStore, account: &str) {
    let key = |what: &str| format!("kubuno.chat.cache.{account}.{what}");
    let index: Vec<String> = store
        .load(&key("index"))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<Entry<Vec<String>>>(&json).ok())
        .map(|e| e.data)
        .unwrap_or_default();
    for conv in index {
        let _ = store.delete(&key(&format!("thread.{conv}")));
    }
    let _ = store.delete(&key("index"));
    let _ = store.delete(&key("list"));
}

/// The account part of the keys of `session`.
pub(crate) fn account_of_session(x: &kubuno_mobile_account::Session) -> Option<String> {
    Some(format!("{}.{}", x.account.server.trim_end_matches('/'), x.account.user_id))
}

pub(crate) fn account_of(s: &State) -> Option<String> {
    s.session.as_ref().and_then(account_of_session)
}

/// Read the cached list into the state (a session just opened), and drop the entries older versions left in the
/// secret store.
pub(crate) fn restore_list(s: &mut State) {
    let Some(account) = account_of(s) else { return };
    if let Some(rows) = load_list(&AppDir::cache(), &account) {
        s.conversations = rows;
    }
    spawn(async move { purge_legacy(platform_store().as_ref(), &account) });
}

/// The cached messages of a conversation about to open.
pub(crate) fn restore_thread(conv_id: &str) -> Option<Vec<Message>> {
    let account = STATE.with(|s| account_of(&s.borrow()))?;
    load_thread(&AppDir::cache(), &account, conv_id).filter(|m| !m.is_empty())
}

/// Write the list as it is now (on the background runtime).
pub(crate) fn persist_list() {
    let Some((account, rows)) = STATE.with(|s| {
        let s = s.borrow();
        account_of(&s).map(|a| (a, s.conversations.clone()))
    }) else {
        return;
    };
    spawn(async move { save_list(&AppDir::cache(), &account, &rows) });
}

/// Write the open thread's newest messages (on the background runtime).
pub(crate) fn persist_thread() {
    let Some((account, id, messages)) = STATE.with(|s| {
        let s = s.borrow();
        let t = s.thread.as_ref()?;
        let start = t.messages.len().saturating_sub(MESSAGES_MAX);
        Some((account_of(&s)?, t.id.clone(), t.messages[start..].to_vec()))
    }) else {
        return;
    };
    if messages.is_empty() {
        return;
    }
    spawn(async move { save_thread(&AppDir::cache(), &account, &id, &messages) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Content, LastMessage, Media};
    use kubuno_mobile_account::MemorySecretStore;
    use kubuno_mobile_platform::storage::FixedStorage;

    /// A cache directory of its own, empty.
    fn scratch(tag: &str) -> AppDir {
        let root = std::env::temp_dir().join(format!("kubuno-chat-cache-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        AppDir::at(root)
    }

    fn message(id: &str, text: &str) -> Message {
        Message { id: id.into(), conversation_id: "c1".into(), sender_id: "u2".into(), created_ms: 5, content: Content { text: Some(text.into()), ..Content::default() }, ..Message::default() }
    }

    #[test]
    fn the_list_and_a_thread_survive_a_restart() {
        let dir = scratch("restart");
        let rows = vec![Conversation { id: "c1".into(), title: "Alice".into(), peer_id: Some("u2".into()), last: Some(LastMessage { sender_id: "u2".into(), summary: "Salut".into() }), ..Conversation::default() }];
        assert_eq!(load_list(&dir, "https://srv.me"), None);
        save_list(&dir, "https://srv.me", &rows);
        assert_eq!(load_list(&dir, "https://srv.me"), Some(rows));
        // Another account sees nothing of it.
        assert_eq!(load_list(&dir, "https://srv.other"), None);

        let mut with_media = message("m2", "Vue");
        with_media.content.media = Some(Media {
            media_id: "img".into(),
            kind: "image".into(),
            name: "a.jpg".into(),
            voice: false,
            key: "k".into(),
            iv: "i".into(),
            mime: "image/jpeg".into(),
            size: 9,
            width: Some(4),
            height: Some(3),
        });
        with_media.add_reaction("👍", "me");
        let thread = vec![message("m1", "Bonjour"), with_media];
        save_thread(&dir, "https://srv.me", "c1", &thread);
        assert_eq!(load_thread(&dir, "https://srv.me", "c1"), Some(thread));
        assert_eq!(load_thread(&dir, "https://srv.me", "c2"), None);
        let _ = std::fs::remove_dir_all(dir.root());
    }

    #[test]
    fn hostile_ids_cannot_leave_the_cache_folder() {
        let dir = scratch("hostile");
        save_thread(&dir, "a", "../../etc/passwd", &[message("m", "x")]);
        assert!(load_thread(&dir, "a", "../../etc/passwd").is_some());
        assert_eq!(dir.list("chat/a").expect("list").len(), 2, "the index and one thread file, nothing outside");
        let _ = std::fs::remove_dir_all(dir.root());
    }

    #[test]
    fn only_the_newest_messages_of_a_thread_are_kept() {
        let dir = scratch("newest");
        let many: Vec<Message> = (0..MESSAGES_MAX + 7).map(|i| message(&format!("m{i}"), "x")).collect();
        save_thread(&dir, "a", "c1", &many);
        let kept = load_thread(&dir, "a", "c1").expect("thread");
        assert_eq!(kept.len(), MESSAGES_MAX);
        assert_eq!(kept[0].id, "m7");
        assert_eq!(kept.last().map(|m| m.id.as_str()), Some(format!("m{}", MESSAGES_MAX + 6).as_str()));
        let _ = std::fs::remove_dir_all(dir.root());
    }

    #[test]
    fn the_least_recently_opened_thread_is_forgotten_first() {
        let dir = scratch("lru");
        for i in 0..THREADS_MAX {
            save_thread(&dir, "a", &format!("c{i}"), &[message("m", "x")]);
        }
        save_thread(&dir, "a", "c0", &[message("m", "again")]); // c0 is the most recent now
        save_thread(&dir, "a", "new", &[message("m", "x")]);
        assert!(load_thread(&dir, "a", "c1").is_none(), "c1 was the oldest");
        assert!(load_thread(&dir, "a", "c0").is_some() && load_thread(&dir, "a", "new").is_some());
        let _ = std::fs::remove_dir_all(dir.root());
    }

    #[test]
    fn signing_out_clears_the_account_and_a_stale_format_is_ignored() {
        let dir = scratch("clear");
        save_list(&dir, "a", &[Conversation { id: "c1".into(), ..Conversation::default() }]);
        save_thread(&dir, "a", "c1", &[message("m", "x")]);
        save_thread(&dir, "b", "c1", &[message("m", "x")]);
        clear(&dir, "a");
        assert!(load_list(&dir, "a").is_none() && load_thread(&dir, "a", "c1").is_none());
        assert!(load_thread(&dir, "b", "c1").is_some(), "another account is untouched");
        dir.write(&rel("b", "list"), br#"{"v":99,"data":[]}"#).expect("write");
        assert!(load_list(&dir, "b").is_none(), "an unknown version");
        dir.write(&rel("b", "list"), b"not json").expect("write");
        assert!(load_list(&dir, "b").is_none());
        let _ = std::fs::remove_dir_all(dir.root());
    }

    #[test]
    fn the_entries_older_versions_left_in_the_secret_store_are_deleted() {
        let store = MemorySecretStore::new();
        let key = |what: &str| format!("kubuno.chat.cache.srv.me.{what}");
        for (what, json) in [("list", r#"{"v":1,"data":[]}"#), ("index", r#"{"v":1,"data":["c1","c2"]}"#), ("thread.c1", "{}"), ("thread.c2", "{}")] {
            store.store(&key(what), json).expect("store");
        }
        store.store("kubuno.chat.cache.srv.other.list", "{}").expect("store");
        store.store("kubuno.account.token", "secret").expect("store");
        purge_legacy(&store, "srv.me");
        for what in ["list", "index", "thread.c1", "thread.c2"] {
            assert_eq!(store.load(&key(what)).expect("load"), None, "{what}");
        }
        assert!(store.load("kubuno.chat.cache.srv.other.list").expect("load").is_some(), "another account is untouched");
        assert!(store.load("kubuno.account.token").expect("load").is_some(), "the session is untouched");
    }

    #[test]
    fn a_thread_opens_on_its_cached_messages_and_the_list_on_its_cached_rows() {
        use crate::testing::{self, reset, serve, test_session};
        let _ui = testing::ui_lock();
        let dir = scratch("open");
        kubuno_mobile_platform::storage::install(std::sync::Arc::new(FixedStorage { files: dir.root().join("files"), cache: dir.root().join("cache") }));
        let mock = serve(|_| (503, "{}".into())); // offline: every call fails
        reset();
        let session = test_session(&mock.base);
        let account = account_of_session(&session).expect("account");
        let cache = AppDir::cache();
        save_list(&cache, &account, &[Conversation { id: "c1".into(), title: "Alice".into(), ..Conversation::default() }]);
        save_thread(&cache, &account, "c1", &[message("m1", "Bonjour hors ligne")]);
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.session = Some(session);
            restore_list(&mut s);
            assert_eq!(s.conversations.len(), 1);
        });
        crate::open_thread(crate::Thread::new("c1".into(), "Alice".into(), false, 2));
        STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            assert_eq!((t.messages.len(), t.status.as_str()), (1, ""));
        });
        clear(&cache, &account);
        let _ = std::fs::remove_dir_all(dir.root());
    }
}
