//! Local notifications for new messages, and the tap that opens their conversation.
//!
//! The live socket ([`crate::live`]) is the only source: a `new_message` for a conversation that is not the one on screen
//! posts a notification (one per conversation: a newer message replaces the older one) whose payload is the conversation
//! id. Opening that conversation takes its notification away. Remote push (FCM / APNs) does not exist in the shells, so
//! nothing arrives while the process is not running, and the shells give the app no foreground / background signal: a
//! message that arrives while the app is on its list screen notifies as well.
//!
//! The permission is asked once when a session opens (Android 13+ shows its prompt; elsewhere it is granted already).
//! Notifications never carry anything but the conversation title and the message's one-line summary.

use kubuno_mobile_platform::notify::{self, NotificationTap, Permission};
use kubuno_mobile_render::post_ui;

use crate::net::Message;
use crate::{Screen, State};

/// What to show for a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Alert {
    pub id: u32,
    pub title: String,
    pub body: String,
    /// The conversation id.
    pub payload: String,
}

/// The notification id of a conversation (FNV-1a of its id, never 0).
pub(crate) fn id_of(conv_id: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in conv_id.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash.max(1)
}

/// The alert a message deserves, if any: not one's own, not deleted, not for the conversation being read.
pub(crate) fn for_message(s: &State, m: &Message) -> Option<Alert> {
    if m.sender_id == s.me || m.deleted || s.session.is_none() {
        return None;
    }
    let reading = s.screen == Screen::Conversation && s.thread.as_ref().is_some_and(|t| t.id == m.conversation_id);
    if reading {
        return None;
    }
    let conv = s.conversations.iter().find(|c| c.id == m.conversation_id);
    let title = conv.map_or("Nouveau message", |c| c.title.as_str()).to_string();
    let summary = m.content.summary();
    let body = match (conv.is_some_and(|c| c.is_group), s.member_name(&m.conversation_id, &m.sender_id)) {
        (true, Some(who)) => format!("{who} : {summary}"),
        _ => summary,
    };
    Some(Alert { id: id_of(&m.conversation_id), title, body, payload: m.conversation_id.clone() })
}

/// Show an alert (a refused or unavailable notification centre is only logged).
pub(crate) fn post(alert: &Alert) {
    if let Err(e) = notify::post_notification(alert.id, &alert.title, &alert.body, &alert.payload) {
        log::debug!("KUBUNO: notification not shown: {e}");
    }
}

/// The conversation is being read: its notification goes away.
pub(crate) fn clear(conv_id: &str) {
    let _ = notify::cancel_notification(id_of(conv_id));
}

/// Ask for the permission when the user was never asked.
pub(crate) fn ask_permission() {
    if matches!(notify::notification_permission(), Ok(Permission::NotDetermined)) {
        if let Err(e) = notify::request_notification_permission() {
            log::debug!("KUBUNO: notification permission not requested: {e}");
        }
    }
}

/// Register the tap handler (once, at start-up): a tap opens the conversation named by the payload. A tap that launched
/// the app is delivered as soon as this runs.
pub(crate) fn install_tap_handler() {
    notify::set_tap_handler(|tap: NotificationTap| {
        let conv = tap.payload;
        post_ui(move || crate::open_conversation_by_id(&conv));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Content, Conversation, Member};
    use crate::testing::{self, reset, test_session, wait_until};
    use crate::{Thread, STATE};
    use kubuno_mobile_platform::notify::RecordingNotifier;
    use std::sync::Arc;

    fn incoming(conv: &str, sender: &str, text: &str) -> Message {
        Message {
            id: "m9".into(),
            conversation_id: conv.into(),
            sender_id: sender.into(),
            content: Content { text: Some(text.into()), ..Content::default() },
            ..Message::default()
        }
    }

    fn signed_in_with_list() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.session = Some(test_session("http://127.0.0.1:9"));
            s.screen = Screen::List;
            s.conversations = vec![
                Conversation { id: "c1".into(), title: "Alice".into(), ..Conversation::default() },
                Conversation { id: "g1".into(), title: "Équipe".into(), is_group: true, ..Conversation::default() },
            ];
            s.members.insert("g1".into(), vec![Member { user_id: "u7".into(), name: "Marc".into() }]);
        });
    }

    fn alert_for(m: &Message) -> Option<Alert> {
        STATE.with(|s| for_message(&s.borrow(), m))
    }

    #[test]
    fn a_message_for_another_conversation_notifies_with_its_title_and_summary() {
        let _ui = testing::ui_lock();
        signed_in_with_list();
        let a = alert_for(&incoming("c1", "u2", "On se voit demain ?")).expect("alert");
        assert_eq!((a.title.as_str(), a.body.as_str(), a.payload.as_str()), ("Alice", "On se voit demain ?", "c1"));
        // A group names who wrote.
        let g = alert_for(&incoming("g1", "u7", "Salut")).expect("alert");
        assert_eq!((g.title.as_str(), g.body.as_str()), ("Équipe", "Marc : Salut"));
        // A conversation the list does not know yet still notifies.
        assert_eq!(alert_for(&incoming("new", "u2", "Coucou")).expect("alert").title, "Nouveau message");
        // One notification per conversation, a stable id.
        assert_eq!(id_of("c1"), a.id);
        assert_ne!(id_of("c1"), id_of("g1"));
    }

    #[test]
    fn nothing_for_my_messages_deletions_or_the_conversation_being_read() {
        let _ui = testing::ui_lock();
        signed_in_with_list();
        assert!(alert_for(&incoming("c1", "me", "moi")).is_none());
        let mut gone = incoming("c1", "u2", "x");
        gone.deleted = true;
        assert!(alert_for(&gone).is_none());
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::Conversation;
            s.thread = Some(Thread::new("c1".into(), "Alice".into(), false, 2));
        });
        assert!(alert_for(&incoming("c1", "u2", "lu")).is_none(), "being read");
        assert!(alert_for(&incoming("g1", "u7", "ailleurs")).is_some(), "another conversation still notifies");
    }

    #[test]
    fn a_live_message_posts_and_a_tap_opens_its_conversation() {
        let _ui = testing::ui_lock();
        let notifier = Arc::new(RecordingNotifier::default());
        notify::install(notifier.clone());
        install_tap_handler();
        signed_in_with_list();
        // The live path: an event arrives, the alert is posted.
        crate::live::on_event(crate::live::Event::NewMessage(incoming("c1", "u2", "Tu es là ?")));
        {
            let posted = notifier.posted.lock().expect("lock");
            assert_eq!(posted.len(), 1);
            assert_eq!((posted[0].title.as_str(), posted[0].body.as_str(), posted[0].payload.as_str()), ("Alice", "Tu es là ?", "c1"));
        }
        // The user taps it: the conversation opens, and its notification is taken away.
        let id = notifier.posted.lock().expect("lock")[0].id;
        notify::dispatch_tap(NotificationTap { id, payload: "c1".into() });
        wait_until(|| crate::screen() == Screen::Conversation);
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.title.clone())), Some("Alice".to_string()));
        assert!(notifier.posted.lock().expect("lock").is_empty());
    }

    #[test]
    fn a_tap_before_sign_in_is_ignored_and_the_permission_is_asked_once_needed() {
        let _ui = testing::ui_lock();
        let notifier = Arc::new(RecordingNotifier::default());
        notify::install(notifier.clone());
        reset(); // signed out
        crate::open_conversation_by_id("c1");
        assert_ne!(crate::screen(), Screen::Conversation);
        ask_permission();
        assert_eq!(*notifier.requests.lock().expect("lock"), 0, "already granted");
        *notifier.permission.lock().expect("lock") = Some(Permission::NotDetermined);
        ask_permission();
        assert_eq!(*notifier.requests.lock().expect("lock"), 1);
    }
}
