//! The offline cache: the conversation list and the newest messages of the conversations opened last, kept on the
//! phone so the app opens on something and reads without a connection.
//!
//! The shells give this app one place to keep data, the OS secret store (the Android Keystore wrapper encrypts every
//! entry; the iOS one is the Keychain), so the cache rides on it: messages are stored encrypted at rest, a plus. It holds
//! JSON entries keyed by account (`kubuno.chat.cache.<server>.<user>.…`): the list, one entry per cached thread (at most
//! [`THREADS_MAX`], the least recently opened one leaves first) and an index of the threads. An entry carries a format
//! version; one that cannot be read is ignored. Photos are not cached (they download again) and neither are the messages
//! waiting to be sent. Signing out clears the account's entries.
//!
//! Reads happen on the UI thread when a session opens or a thread is opened (small entries); writes run on the
//! background runtime.

use kubuno_mobile_account::{platform_store, spawn, SecretStore};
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

fn key(account: &str, what: &str) -> String {
    format!("kubuno.chat.cache.{account}.{what}")
}

fn put<T: Serialize>(store: &dyn SecretStore, account: &str, what: &str, data: &T) {
    match serde_json::to_string(&Entry { v: VERSION, data }) {
        Ok(json) => {
            if let Err(e) = store.store(&key(account, what), &json) {
                log::warn!("KUBUNO: cache write failed: {e}");
            }
        }
        Err(e) => log::warn!("KUBUNO: cache encode failed: {e}"),
    }
}

fn get<T: for<'de> Deserialize<'de>>(store: &dyn SecretStore, account: &str, what: &str) -> Option<T> {
    let json = store.load(&key(account, what)).ok().flatten()?;
    let entry: Entry<T> = serde_json::from_str(&json).ok()?;
    (entry.v == VERSION).then_some(entry.data)
}

/// Keep the conversation list.
pub(crate) fn save_list(store: &dyn SecretStore, account: &str, rows: &[Conversation]) {
    put(store, account, "list", &rows);
}

/// The conversation list kept last time.
pub(crate) fn load_list(store: &dyn SecretStore, account: &str) -> Option<Vec<Conversation>> {
    get(store, account, "list")
}

/// Keep the newest messages of a conversation, and remember it among the most recently opened ones: when there are
/// more than [`THREADS_MAX`], the one opened longest ago is forgotten.
pub(crate) fn save_thread(store: &dyn SecretStore, account: &str, conv_id: &str, messages: &[Message]) {
    let start = messages.len().saturating_sub(MESSAGES_MAX);
    put(store, account, &format!("thread.{conv_id}"), &&messages[start..]);
    let mut index: Vec<String> = get(store, account, "index").unwrap_or_default();
    index.retain(|c| c != conv_id);
    index.push(conv_id.to_string());
    while index.len() > THREADS_MAX {
        let old = index.remove(0);
        if let Err(e) = store.delete(&key(account, &format!("thread.{old}"))) {
            log::warn!("KUBUNO: cache delete failed: {e}");
        }
    }
    put(store, account, "index", &index);
}

/// The messages kept for a conversation (oldest first).
pub(crate) fn load_thread(store: &dyn SecretStore, account: &str, conv_id: &str) -> Option<Vec<Message>> {
    get(store, account, &format!("thread.{conv_id}"))
}

/// Forget everything kept for the account.
pub(crate) fn clear(store: &dyn SecretStore, account: &str) {
    let index: Vec<String> = get(store, account, "index").unwrap_or_default();
    for conv in index {
        let _ = store.delete(&key(account, &format!("thread.{conv}")));
    }
    let _ = store.delete(&key(account, "index"));
    let _ = store.delete(&key(account, "list"));
}

/// The account part of the keys for the signed-in session (none while signed out).
/// The account part of the keys of `session`.
pub(crate) fn account_of_session(x: &kubuno_mobile_account::Session) -> Option<String> {
    Some(format!("{}.{}", x.account.server.trim_end_matches('/'), x.account.user_id))
}

pub(crate) fn account_of(s: &State) -> Option<String> {
    s.session.as_ref().and_then(account_of_session)
}

/// Read the cached list into the state (a session just opened).
pub(crate) fn restore_list(s: &mut State) {
    if let Some(rows) = account_of(s).and_then(|a| load_list(platform_store().as_ref(), &a)) {
        s.conversations = rows;
    }
}

/// The cached messages of a conversation about to open.
pub(crate) fn restore_thread(conv_id: &str) -> Option<Vec<Message>> {
    let account = STATE.with(|s| account_of(&s.borrow()))?;
    load_thread(platform_store().as_ref(), &account, conv_id).filter(|m| !m.is_empty())
}

/// Write the list as it is now (on the background runtime).
pub(crate) fn persist_list() {
    let Some((account, rows)) = STATE.with(|s| {
        let s = s.borrow();
        account_of(&s).map(|a| (a, s.conversations.clone()))
    }) else {
        return;
    };
    spawn(async move { save_list(platform_store().as_ref(), &account, &rows) });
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
    spawn(async move { save_thread(platform_store().as_ref(), &account, &id, &messages) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Content, LastMessage, Media};
    use kubuno_mobile_account::MemorySecretStore;

    fn message(id: &str, text: &str) -> Message {
        Message { id: id.into(), conversation_id: "c1".into(), sender_id: "u2".into(), created_ms: 5, content: Content { text: Some(text.into()), ..Content::default() }, ..Message::default() }
    }

    #[test]
    fn the_list_and_a_thread_survive_a_restart() {
        let store = MemorySecretStore::new();
        let rows = vec![Conversation { id: "c1".into(), title: "Alice".into(), peer_id: Some("u2".into()), last: Some(LastMessage { sender_id: "u2".into(), summary: "Salut".into() }), ..Conversation::default() }];
        assert_eq!(load_list(&store, "srv.me"), None);
        save_list(&store, "srv.me", &rows);
        assert_eq!(load_list(&store, "srv.me"), Some(rows));
        // Another account sees nothing of it.
        assert_eq!(load_list(&store, "srv.other"), None);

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
        save_thread(&store, "srv.me", "c1", &thread);
        assert_eq!(load_thread(&store, "srv.me", "c1"), Some(thread));
        assert_eq!(load_thread(&store, "srv.me", "c2"), None);
    }

    #[test]
    fn only_the_newest_messages_of_a_thread_are_kept() {
        let store = MemorySecretStore::new();
        let many: Vec<Message> = (0..MESSAGES_MAX + 7).map(|i| message(&format!("m{i}"), "x")).collect();
        save_thread(&store, "a", "c1", &many);
        let kept = load_thread(&store, "a", "c1").expect("thread");
        assert_eq!(kept.len(), MESSAGES_MAX);
        assert_eq!(kept[0].id, "m7");
        assert_eq!(kept.last().map(|m| m.id.as_str()), Some(format!("m{}", MESSAGES_MAX + 6).as_str()));
    }

    #[test]
    fn the_least_recently_opened_thread_is_forgotten_first() {
        let store = MemorySecretStore::new();
        for i in 0..THREADS_MAX {
            save_thread(&store, "a", &format!("c{i}"), &[message("m", "x")]);
        }
        save_thread(&store, "a", "c0", &[message("m", "again")]); // c0 is the most recent now
        save_thread(&store, "a", "new", &[message("m", "x")]);
        assert!(load_thread(&store, "a", "c1").is_none(), "c1 was the oldest");
        assert!(load_thread(&store, "a", "c0").is_some() && load_thread(&store, "a", "new").is_some());
    }

    #[test]
    fn signing_out_clears_the_account_and_a_stale_format_is_ignored() {
        let store = MemorySecretStore::new();
        save_list(&store, "a", &[Conversation { id: "c1".into(), ..Conversation::default() }]);
        save_thread(&store, "a", "c1", &[message("m", "x")]);
        save_thread(&store, "b", "c1", &[message("m", "x")]);
        clear(&store, "a");
        assert!(load_list(&store, "a").is_none() && load_thread(&store, "a", "c1").is_none());
        assert!(load_thread(&store, "b", "c1").is_some(), "another account is untouched");
        store.store(&key("b", "list"), r#"{"v":99,"data":[]}"#).expect("store");
        assert!(load_list(&store, "b").is_none(), "an unknown version");
        store.store(&key("b", "list"), "not json").expect("store");
        assert!(load_list(&store, "b").is_none());
    }

    #[test]
    fn a_thread_opens_on_its_cached_messages_and_the_list_on_its_cached_rows() {
        use crate::testing::{self, reset, serve, test_session};
        let _ui = testing::ui_lock();
        let mock = serve(|_| (503, "{}".into())); // offline: every call fails
        reset();
        let session = test_session(&mock.base);
        let account = account_of_session(&session).expect("account");
        let store = platform_store();
        save_list(store.as_ref(), &account, &[Conversation { id: "c1".into(), title: "Alice".into(), ..Conversation::default() }]);
        save_thread(store.as_ref(), &account, "c1", &[message("m1", "Bonjour hors ligne")]);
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
        clear(store.as_ref(), &account);
    }
}
