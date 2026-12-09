//! Acting on a message: react to it, answer it, edit it, delete it.
//!
//! A long press on a bubble (`OnLongPress`) opens an actions panel above the composer (`views/conversation.kbview`); a
//! tap on it does the same and a second tap closes it (the fallback for a finger that lifts too early): the quick
//! reactions, then Répondre / Modifier / Supprimer (the last two on one's own messages; the deletion asks for a second
//! tap). Reactions are drawn as the colour emoji the module stores ("👍 2 · ❤️ 1"), as on every client.
//!
//! Every change is optimistic: the bubble changes at once and goes back, with a notice, when the module refuses.

use kubuno_mobile_account::{spawn, ApiError};
use kubuno_mobile_render::{input_focus, input_set_value, input_value, post_ui, Scope};

use crate::net::{self, Message};
use crate::{api, begin_sign_in, publish, session_expired, thread_rows, SendState, State, Thread, COMPOSER, STATE};

/// The reactions the panel offers: the emoji the module stores, drawn as they are.
pub(crate) const REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];

/// What the next send of the composer does.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Compose {
    #[default]
    New,
    /// An answer to this message.
    Reply(String),
    /// A new text for this message.
    Edit(String),
}

/// The line under a bubble: `👍 2 · ❤️ 1`, in the order the reactions came.
pub(crate) fn reactions_line(m: &Message) -> String {
    m.reactions.iter().map(|r| format!("{} {}", r.emoji, r.users.len())).collect::<Vec<_>>().join(" · ")
}

/// The message behind row `item` of the thread, when it is one the module holds (not one still on its way or failed).
fn sent_message(s: &State, item: Option<usize>) -> Option<Message> {
    let t = s.thread.as_ref()?;
    thread_rows(s, t).into_iter().nth(item?).filter(|(_, st)| *st == SendState::Sent).map(|(m, _)| m)
}

/// The selected message, if it is still in the thread.
fn selected(t: &Thread) -> Option<&Message> {
    let id = t.selected.as_deref()?;
    t.messages.iter().find(|m| m.id == id)
}

/// A tap on a sent bubble: select it (a second tap on it closes the panel).
pub(crate) fn select(item: Option<usize>) {
    choose(item, true);
}

/// A long press on a sent bubble: select it (and keep it selected when it already is).
pub(crate) fn open_for(item: Option<usize>) {
    choose(item, false);
}

fn choose(item: Option<usize>, toggle: bool) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(m) = sent_message(&s, item) else { return };
        if m.deleted {
            return;
        }
        if let Some(t) = s.thread.as_mut() {
            t.selected = if toggle && t.selected.as_deref() == Some(m.id.as_str()) { None } else { Some(m.id) };
            t.confirm_delete = false;
        }
    });
    publish();
}

/// Close the actions panel.
pub(crate) fn close() {
    STATE.with(|s| {
        if let Some(t) = s.borrow_mut().thread.as_mut() {
            t.selected = None;
            t.confirm_delete = false;
        }
    });
    publish();
}

/// A reaction of the panel was tapped (`item` = its index in [`REACTIONS`]): toggle it on the selected message.
pub(crate) fn react(item: Option<usize>) {
    let Some(emoji) = item.and_then(|i| REACTIONS.get(i)).map(|e| (*e).to_string()) else { return };
    let Some(api) = api() else { return };
    let request = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let me = s.me.clone();
        let t = s.thread.as_mut()?;
        let id = t.selected.take()?;
        let m = t.messages.iter_mut().find(|m| m.id == id)?;
        let mine = m.reactions.iter().any(|r| r.emoji == emoji && r.users.contains(&me));
        if mine {
            m.remove_reaction(&emoji, &me);
        } else {
            m.add_reaction(&emoji, &me);
        }
        Some((id, mine))
    });
    let Some((id, was_mine)) = request else { return };
    publish();
    spawn(async move {
        let result = if was_mine { net::remove_reaction(&api, &id, &emoji).await } else { net::add_reaction(&api, &id, &emoji).await };
        post_ui(move || finish_react(id, emoji, was_mine, result));
    });
}

/// The module answered a reaction: when it refused, the bubble goes back to what it was.
pub(crate) fn finish_react(message_id: String, emoji: String, was_mine: bool, result: Result<(), ApiError>) {
    match result {
        Ok(()) => {}
        Err(e) if session_expired(&e) => begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: reaction failed: {e}");
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                let me = s.me.clone();
                if let Some(t) = s.thread.as_mut() {
                    if let Some(m) = t.messages.iter_mut().find(|m| m.id == message_id) {
                        if was_mine {
                            m.add_reaction(&emoji, &me);
                        } else {
                            m.remove_reaction(&emoji, &me);
                        }
                    }
                    t.notice = "La réaction n'a pas pu être envoyée.".into();
                }
            });
            publish();
        }
    }
}

/// "Répondre": the next send answers the selected message.
pub(crate) fn start_reply() {
    let started = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let t = s.thread.as_mut()?;
        let id = t.selected.take()?;
        t.compose = Compose::Reply(id);
        t.confirm_delete = false;
        Some(())
    });
    if started.is_some() {
        input_focus(COMPOSER);
    }
    publish();
}

/// "Modifier": the composer takes the selected message's text, and the next send replaces it.
pub(crate) fn start_edit() {
    let text = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let me = s.me.clone();
        let t = s.thread.as_mut()?;
        let m = t.messages.iter().find(|m| Some(m.id.as_str()) == t.selected.as_deref())?;
        let text = editable_text(m, &me)?;
        t.compose = Compose::Edit(m.id.clone());
        t.selected = None;
        t.confirm_delete = false;
        Some(text)
    });
    if let Some(text) = text {
        input_set_value(COMPOSER, &text);
        input_focus(COMPOSER);
    }
    publish();
}

/// The text of `m` when `me` may edit it: one's own plain text message (an attachment or a poll has no text to edit).
fn editable_text(m: &Message, me: &str) -> Option<String> {
    let plain = m.sender_id == me && !m.deleted && m.content.media.is_none() && m.content.poll.is_none() && !m.content.has_card;
    plain.then(|| m.content.text.clone()).flatten()
}

/// The "x" of the bar above the composer: leave the reply or the edit.
pub(crate) fn cancel_compose() {
    let editing = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread.as_mut().is_some_and(|t| matches!(std::mem::take(&mut t.compose), Compose::Edit(_)))
    });
    if editing {
        input_set_value(COMPOSER, "");
    }
    publish();
}

/// "Supprimer": the first tap asks for confirmation (the label changes), the second deletes for everyone.
pub(crate) fn delete() {
    let Some(api) = api() else { return };
    let request = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let me = s.me.clone();
        let t = s.thread.as_mut()?;
        let m = t.messages.iter().find(|m| Some(m.id.as_str()) == t.selected.as_deref())?;
        if m.sender_id != me {
            return None;
        }
        if !t.confirm_delete {
            t.confirm_delete = true;
            return Some(None);
        }
        let id = m.id.clone();
        let before = m.clone();
        t.selected = None;
        t.confirm_delete = false;
        if let Some(slot) = t.messages.iter_mut().find(|x| x.id == id) {
            slot.deleted = true;
            slot.edited = false;
            slot.content = net::Content::default();
            slot.reactions.clear();
        }
        Some(Some(before))
    });
    publish();
    let Some(Some(before)) = request else { return };
    spawn(async move {
        let result = net::delete_message(&api, &before.id).await;
        post_ui(move || finish_delete(before, result));
    });
}

/// The module answered a deletion: when it refused, the message comes back.
pub(crate) fn finish_delete(before: Message, result: Result<(), ApiError>) {
    match result {
        Ok(()) => crate::load_list(),
        Err(e) if session_expired(&e) => begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: delete failed: {e}");
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut() {
                    if let Some(slot) = t.messages.iter_mut().find(|x| x.id == before.id) {
                        *slot = before;
                    }
                    t.notice = "Le message n'a pas pu être supprimé.".into();
                }
            });
            publish();
        }
    }
}

/// Send the composer when it holds an edit: the text of the message changes at once, and goes back if refused.
/// Returns `true` when the composer was an edit (and so has been dealt with).
pub(crate) fn send_edit() -> bool {
    let Some(message_id) = STATE.with(|s| match s.borrow().thread.as_ref().map(|t| t.compose.clone()) {
        Some(Compose::Edit(id)) => Some(id),
        _ => None,
    }) else {
        return false;
    };
    let typed: String = input_value(COMPOSER).unwrap_or_default().trim().chars().take(net::TEXT_MAX).collect();
    input_focus(COMPOSER);
    let Some(api) = api() else { return true };
    if typed.is_empty() {
        return true;
    }
    let before = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let t = s.thread.as_mut()?;
        t.compose = Compose::New;
        let slot = t.messages.iter_mut().find(|m| m.id == message_id)?;
        let before = slot.clone();
        if slot.content.text.as_deref() != Some(typed.as_str()) {
            slot.content.text = Some(typed.clone());
            slot.edited = true;
        }
        Some(before)
    });
    input_set_value(COMPOSER, "");
    publish();
    let Some(before) = before else { return true };
    if before.content.text.as_deref() == Some(typed.as_str()) {
        return true; // nothing changed: nothing to tell the module
    }
    spawn(async move {
        let result = net::edit_text(&api, &before.id, &typed).await;
        post_ui(move || finish_edit(before, result));
    });
    true
}

/// The module answered an edit: it keeps the message it stored; when it refused, the old text comes back.
pub(crate) fn finish_edit(before: Message, result: Result<Message, ApiError>) {
    match result {
        Ok(stored) => STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                if let Some(slot) = t.messages.iter_mut().find(|x| x.id == stored.id) {
                    let reactions = std::mem::take(&mut slot.reactions);
                    *slot = Message { reactions, ..stored };
                }
            }
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: edit failed: {e}");
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut() {
                    if let Some(slot) = t.messages.iter_mut().find(|x| x.id == before.id) {
                        *slot = before;
                    }
                    t.notice = "La modification n'a pas pu être enregistrée.".into();
                }
            });
        }
    }
    publish();
}

/// The text a reply quotes: who wrote it and its one-line summary, cut short.
pub(crate) fn quote_of(s: &State, t: &Thread, id: &str) -> String {
    let Some(m) = t.messages.iter().find(|m| m.id == id) else { return "Message".to_string() };
    let who = if m.sender_id == s.me { "Vous".to_string() } else { s.member_name(&t.id, &m.sender_id).unwrap_or("Participant").to_string() };
    let body = if m.deleted { net::DELETED_TEXT.to_string() } else { m.content.summary() };
    let line: String = body.lines().next().unwrap_or_default().chars().take(80).collect();
    format!("{who} : {line}")
}

/// The scope entries of the actions panel, the bar above the composer and the notice.
pub(crate) fn add_scope(scope: Scope, s: &State, t: &Thread) -> Scope {
    let me = &s.me;
    let sel = selected(t);
    let mut scope = scope;
    for (i, emoji) in REACTIONS.iter().enumerate() {
        let mine = sel.is_some_and(|m| m.reactions.iter().any(|r| r.emoji == *emoji && r.users.contains(me)));
        scope = scope.set(format!("r{i}_emoji"), *emoji).set(format!("r{i}_bg"), if mine { "#DBEAFE" } else { "#F1F3F4" });
    }
    let mine_msg = sel.is_some_and(|m| &m.sender_id == me);
    let bar = match &t.compose {
        Compose::New => None,
        Compose::Reply(id) => Some(("Réponse", quote_of(s, t, id))),
        Compose::Edit(id) => Some(("Modification du message", quote_of(s, t, id))),
    };
    scope
        .set("sel_open", crate::flag(sel.is_some()))
        .set("sel_can_edit", crate::flag(sel.and_then(|m| editable_text(m, me)).is_some()))
        .set("sel_can_delete", crate::flag(mine_msg))
        .set("sel_delete_label", if t.confirm_delete { "Confirmer la suppression" } else { "Supprimer" })
        .set("compose_bar", crate::flag(bar.is_some()))
        .set("compose_label", bar.as_ref().map(|b| b.0).unwrap_or_default())
        .set("compose_quote", bar.map(|b| b.1).unwrap_or_default())
        .set("thread_has_notice", crate::flag(!t.notice.is_empty()))
        .set("thread_notice", t.notice.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Content;
    use crate::testing::{self, reset, serve, test_session, utc, wait_until};
    use crate::Screen;
    use kubuno_mobile_render::input_value;

    fn text_msg(id: &str, sender: &str, text: &str) -> Message {
        Message {
            id: id.into(),
            conversation_id: "c1".into(),
            sender_id: sender.into(),
            created_ms: 1_000,
            content: Content { text: Some(text.into()), ..Content::default() },
            ..Message::default()
        }
    }

    /// An open thread `c1` holding m1 (from u2) and m2 (mine), with `session` when given.
    fn thread_with(session: Option<&str>) {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.screen = Screen::Conversation;
            let mut t = Thread::new("c1".into(), "Alice".into(), false, 2);
            t.status.clear();
            t.messages = vec![text_msg("m1", "u2", "Salut"), text_msg("m2", "me", "À demain")];
            s.thread = Some(t);
            if let Some(base) = session {
                s.session = Some(test_session(base));
            }
        });
        input_set_value(COMPOSER, "");
    }

    fn scope() -> Scope {
        STATE.with(|s| crate::build_scope(&s.borrow(), 0, utc))
    }

    fn compose() -> Compose {
        STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.compose.clone()).unwrap_or_default())
    }

    fn message(id: &str) -> Message {
        STATE.with(|s| s.borrow().thread.as_ref().and_then(|t| t.messages.iter().find(|m| m.id == id).cloned()).expect("message"))
    }

    #[test]
    fn a_long_press_selects_a_message_and_keeps_it_selected_a_tap_toggles() {
        thread_with(None);
        let selected = || STATE.with(|s| s.borrow().thread.as_ref().and_then(|t| t.selected.clone()));
        open_for(Some(0));
        assert_eq!(selected().as_deref(), Some("m1"));
        open_for(Some(0));
        assert_eq!(selected().as_deref(), Some("m1"), "a second long press does not close it");
        select(Some(0));
        assert_eq!(selected(), None, "the tap fallback toggles");
        select(Some(1));
        assert_eq!(selected().as_deref(), Some("m2"));
        open_for(Some(0));
        assert_eq!(selected().as_deref(), Some("m1"), "another message takes the selection");
        open_for(Some(9));
        assert_eq!(selected().as_deref(), Some("m1"), "a row that is not a sent message changes nothing");
    }

    fn notice() -> String {
        STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.notice.clone()).unwrap_or_default())
    }

    #[test]
    fn reactions_show_as_emoji_with_their_count() {
        let mut m = text_msg("m1", "u2", "x");
        m.add_reaction("👍", "a");
        m.add_reaction("👍", "b");
        m.add_reaction("❤️", "a");
        m.add_reaction("👍", "a"); // the same person twice counts once
        assert_eq!(reactions_line(&m), "👍 2 · ❤️ 1");
        m.remove_reaction("👍", "a");
        m.remove_reaction("👍", "b");
        assert_eq!(reactions_line(&m), "❤️ 1");
        // Any emoji the module stores is shown as it is, a reaction this app does not offer included.
        m.add_reaction("🦄", "a");
        assert_eq!(reactions_line(&m), "❤️ 1 · 🦄 1");
    }

    #[test]
    fn a_tap_selects_a_sent_message_and_a_second_tap_closes_the_panel() {
        let _ui = testing::ui_lock();
        thread_with(None);
        assert_eq!(scope().text("sel_open"), Some(""));
        select(Some(1));
        let sc = scope();
        assert_eq!(sc.text("sel_open"), Some("1"));
        assert_eq!(sc.text("sel_can_delete"), Some("1"));
        assert_eq!(sc.text("sel_can_edit"), Some("1"));
        assert_eq!((sc.text("r0_emoji"), sc.text("r5_emoji")), (Some("👍"), Some("🙏")));
        select(Some(1));
        assert_eq!(scope().text("sel_open"), Some(""));
        // Someone else's message: no edit, no delete.
        select(Some(0));
        let sc = scope();
        assert_eq!((sc.text("sel_can_edit"), sc.text("sel_can_delete")), (Some(""), Some("")));
        // Nothing past the held messages, and nothing for a message still on its way.
        STATE.with(|s| s.borrow_mut().outbox.push(crate::Outgoing { conv_id: "c1".into(), nonce: "n".into(), text: "x".into(), created_ms: 5, failed: false, reply_to: None }));
        close();
        select(Some(2));
        select(Some(9));
        assert_eq!(scope().text("sel_open"), Some(""));
    }

    #[test]
    fn a_reaction_shows_at_once_and_goes_to_the_module() {
        let _ui = testing::ui_lock();
        let mock = serve(|_| (200, r#"{ "ok": true }"#.into()));
        thread_with(Some(&mock.base));
        select(Some(0));
        react(Some(0)); // 👍
        assert_eq!(reactions_line(&message("m1")), "👍 1");
        assert_eq!(scope().text("sel_open"), Some(""), "the panel closes");
        wait_until(|| mock.seen().len() == 1);
        assert_eq!((mock.seen()[0].method.as_str(), mock.seen()[0].target.as_str()), ("POST", "/api/v1/chat/messages/m1/reactions"));
        // The same reaction again takes it back.
        select(Some(0));
        assert_eq!(scope().text("r0_bg"), Some("#DBEAFE"), "one's own reaction is highlighted");
        react(Some(0));
        assert_eq!(reactions_line(&message("m1")), "");
        wait_until(|| mock.seen().len() == 2);
        assert_eq!(mock.seen()[1].method, "DELETE");
    }

    #[test]
    fn a_refused_reaction_is_taken_back_with_a_notice() {
        let _ui = testing::ui_lock();
        thread_with(None);
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(t) = s.thread.as_mut() {
                t.messages[0].add_reaction("👍", "me");
            }
        });
        finish_react("m1".into(), "👍".into(), false, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(reactions_line(&message("m1")), "");
        assert!(notice().contains("réaction"));
        assert_eq!(scope().text("thread_has_notice"), Some("1"));
    }

    #[test]
    fn a_reply_quotes_the_message_and_is_sent_with_its_id() {
        let _ui = testing::ui_lock();
        let mock = serve(|req| match req.method.as_str() {
            "POST" => (200, r#"{ "message": { "id": "m9", "conversation_id": "c1", "sender_id": "me", "reply_to_id": "m1", "created_at": "2026-10-19T10:00:00Z" } }"#.into()),
            _ => (200, "{}".into()),
        });
        thread_with(Some(&mock.base));
        select(Some(0));
        start_reply();
        assert_eq!(compose(), Compose::Reply("m1".into()));
        let sc = scope();
        assert_eq!((sc.text("compose_bar"), sc.text("compose_label")), (Some("1"), Some("Réponse")));
        assert_eq!(sc.text("compose_quote"), Some("Participant : Salut"));
        input_set_value(COMPOSER, "Merci !");
        crate::send_message();
        assert_eq!(compose(), Compose::New, "the bar closes once sent");
        let sc = scope();
        let rows = sc.items("messages").expect("rows");
        assert_eq!(rows[2].text("reply_text"), Some("Participant : Salut"));
        assert_eq!(rows[2].text("has_reply"), Some("1"));
        wait_until(|| !mock.seen().is_empty());
        assert_eq!(mock.seen()[0].json()["reply_to_id"], "m1");
        // Leaving a reply empties nothing.
        select(Some(0));
        start_reply();
        input_set_value(COMPOSER, "brouillon");
        cancel_compose();
        assert_eq!((compose(), input_value(COMPOSER).as_deref()), (Compose::New, Some("brouillon")));
    }

    #[test]
    fn an_edit_replaces_the_text_at_once_and_goes_to_the_module() {
        let _ui = testing::ui_lock();
        let stored = format!(
            r#"{{ "message": {{ "id": "m2", "conversation_id": "c1", "sender_id": "me", "encrypted_data": "{}", "edited_at": "2026-10-19T10:05:00Z", "created_at": "2026-10-19T10:00:00Z" }} }}"#,
            net::encode_text_envelope("À demain 9h")
        );
        let mock = serve(move |_| (200, stored.clone()));
        thread_with(Some(&mock.base));
        select(Some(1));
        start_edit();
        assert_eq!(compose(), Compose::Edit("m2".into()));
        assert_eq!(input_value(COMPOSER).as_deref(), Some("À demain"), "the composer holds the text");
        assert_eq!(scope().text("compose_label"), Some("Modification du message"));
        input_set_value(COMPOSER, "À demain 9h");
        crate::send_message();
        let m = message("m2");
        assert_eq!((m.body().as_str(), m.edited), ("À demain 9h", true));
        assert_eq!(compose(), Compose::New);
        assert_eq!(input_value(COMPOSER).as_deref(), Some(""));
        wait_until(|| !mock.seen().is_empty());
        assert_eq!((mock.seen()[0].method.as_str(), mock.seen()[0].target.as_str()), ("PATCH", "/api/v1/chat/messages/m2"));
        // The edit is only for one's own plain text.
        select(Some(0));
        start_edit();
        assert_eq!(compose(), Compose::New);
    }

    #[test]
    fn a_refused_edit_brings_the_old_text_back() {
        let _ui = testing::ui_lock();
        thread_with(None);
        let before = message("m2");
        STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                t.messages[1].content.text = Some("changé".into());
                t.messages[1].edited = true;
            }
        });
        finish_edit(before, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!((message("m2").body().as_str(), message("m2").edited), ("À demain", false));
        assert!(notice().contains("modification"));
    }

    #[test]
    fn deleting_asks_twice_then_leaves_a_tombstone() {
        let _ui = testing::ui_lock();
        let mock = serve(|_| (200, r#"{ "ok": true }"#.into()));
        thread_with(Some(&mock.base));
        select(Some(1));
        assert_eq!(scope().text("sel_delete_label"), Some("Supprimer"));
        delete();
        assert_eq!(scope().text("sel_delete_label"), Some("Confirmer la suppression"));
        assert!(!message("m2").deleted, "one tap does not delete");
        delete();
        assert!(message("m2").deleted);
        assert_eq!(scope().text("sel_open"), Some(""));
        wait_until(|| mock.seen().iter().any(|r| r.method == "DELETE"));
        let delete_req = mock.seen().into_iter().find(|r| r.method == "DELETE").expect("delete");
        assert_eq!(delete_req.target, "/api/v1/chat/messages/m2");
        // Not someone else's message.
        select(Some(0));
        delete();
        delete();
        assert!(!message("m1").deleted);
    }

    #[test]
    fn a_refused_deletion_brings_the_message_back() {
        let _ui = testing::ui_lock();
        thread_with(None);
        let before = message("m2");
        STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                t.messages[1].deleted = true;
                t.messages[1].content = Content::default();
            }
        });
        finish_delete(before, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(message("m2").body(), "À demain");
        assert!(notice().contains("supprimé"));
    }

    #[test]
    fn a_tap_on_a_bubble_through_the_event_handler_opens_the_panel() {
        let _ui = testing::ui_lock();
        thread_with(None);
        let ev = kubuno_mobile_render::TapEvent { name: None, handler: "tap_message".into(), x: 0.0, y: 0.0, text: None, key: None, item: Some(0) };
        crate::on_event(&ev);
        assert_eq!(scope().text("sel_open"), Some("1"));
        let ev = kubuno_mobile_render::TapEvent { handler: "close_actions".into(), item: None, ..ev };
        crate::on_event(&ev);
        assert_eq!(scope().text("sel_open"), Some(""));
    }
}
