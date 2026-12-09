//! Live updates: the Chat module's own websocket (`/api/v1/chat/ws?token=<access token>`), the one the web client and
//! the retired Kotlin app use (the core's `/ws` only carries the notification bell).
//!
//! The module keeps one hub entry per user and fans every event about them out to each connection they have open, so
//! there is nothing to subscribe to: the app receives it all and keeps what concerns the screen. The events are
//! `new_message`, `message_updated` (an edit carries the message, a deletion its id), `reaction_update`,
//! `presence_update`, `typing_start` / `typing_stop`, `message_read`, `conversation_created`; call signals share the
//! socket and are ignored here (calls are not ported).
//!
//! The socket runs on the shared background runtime; its frames are parsed there ([`parse_event`], pure) and applied to
//! the state on the UI thread ([`apply`], pure too, so both are unit-tested without a socket). A fresh access token is
//! fetched at every (re)connect (they live minutes) and put in the query because a handshake cannot carry the bearer
//! header; the token is never logged. The connection reconnects with a capped exponential backoff, and every time it
//! comes back the list and the open thread are fetched again to catch up on what was missed.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use kubuno_mobile_account::{spawn, Session, TokenSource};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message as Frame;

use crate::net::{self, Message};
use crate::{publish, State, STATE};

/// Which connection is wanted: bumping it ends the running one (a sign-out, or a new session).
static GEN: AtomicU64 = AtomicU64::new(0);

/// A frame the module sent, once understood.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    NewMessage(Message),
    /// An edit: the whole message again.
    Updated(Message),
    /// A deletion: only the id.
    Deleted { message_id: String },
    Reaction { message_id: String, user_id: String, emoji: String, added: bool },
    Presence { user_id: String, status: String },
    Typing { conversation_id: String, user_id: String, on: bool },
    Read { conversation_id: String, reader_id: String },
    ConversationCreated,
}

fn text_of(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Understand one text frame (`{ "event": …, "payload": … }`); `None` for what the app does not use.
pub(crate) fn parse_event(frame: &str) -> Option<Event> {
    let value: Value = serde_json::from_str(frame).ok()?;
    let name = value.get("event")?.as_str()?;
    let payload = value.get("payload").unwrap_or(&Value::Null);
    match name {
        "new_message" => net::message_from_json(payload.get("message")?).map(Event::NewMessage),
        "message_updated" => match payload.get("message") {
            Some(m) => net::message_from_json(m).map(Event::Updated),
            None => Some(Event::Deleted { message_id: text_of(payload, "message_id")? }),
        },
        "reaction_update" => Some(Event::Reaction {
            message_id: text_of(payload, "message_id")?,
            user_id: text_of(payload, "user_id")?,
            emoji: text_of(payload, "emoji")?,
            added: payload.get("action").and_then(Value::as_str) != Some("remove"),
        }),
        "presence_update" => Some(Event::Presence { user_id: text_of(payload, "user_id")?, status: text_of(payload, "status")? }),
        "typing_start" | "typing_stop" => Some(Event::Typing {
            conversation_id: text_of(payload, "conversation_id")?,
            user_id: text_of(payload, "user_id")?,
            on: name == "typing_start",
        }),
        "message_read" => Some(Event::Read { conversation_id: text_of(payload, "conversation_id")?, reader_id: text_of(payload, "reader_id")? }),
        "conversation_created" => Some(Event::ConversationCreated),
        _ => None,
    }
}

/// The websocket URL of a server (`http` becomes `ws`, `https` becomes `wss`) with the access token in the query.
pub(crate) fn ws_url(server: &str, token: &str) -> Option<String> {
    let (scheme, rest) = server.trim_end_matches('/').split_once("://")?;
    let scheme = if scheme.eq_ignore_ascii_case("https") { "wss" } else { "ws" };
    Some(format!("{scheme}://{rest}/api/v1/chat/ws?token={token}"))
}

/// What applying an event asks of the caller, beyond the state change itself.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Effects {
    /// The list should be fetched again (a conversation or a preview the app cannot patch locally).
    pub reload_list: bool,
    /// A message arrived in the thread on screen: tell the module it was read (`(conversation, message)`).
    pub read: Option<(String, String)>,
}

/// Apply an event to the state (pure: the caller publishes and runs the effects).
pub(crate) fn apply(s: &mut State, ev: Event) -> Effects {
    let mut fx = Effects::default();
    match ev {
        Event::NewMessage(m) => {
            let mine = m.sender_id == s.me;
            let conv = m.conversation_id.clone();
            // The sender's own message may come back here before the answer of its send does: the bubble on its way
            // is replaced by the real one.
            if !m.nonce.is_empty() {
                s.outbox.retain(|o| o.nonce != m.nonce);
            }
            s.typing.retain(|(c, u)| !(c == &conv && u == &m.sender_id));
            let open = s.screen == crate::Screen::Conversation && s.thread.as_ref().is_some_and(|t| t.id == conv);
            if let Some(t) = s.thread.as_mut().filter(|t| t.id == conv) {
                if !t.messages.iter().any(|x| x.id == m.id) {
                    t.messages.push(m.clone());
                }
                if t.status == crate::EMPTY_STATUS {
                    t.status.clear();
                }
            }
            match s.conversations.iter_mut().find(|c| c.id == conv) {
                Some(c) => {
                    c.last = Some(net::LastMessage { sender_id: m.sender_id.clone(), summary: m.content.summary() });
                    c.activity_ms = c.activity_ms.max(m.created_ms);
                    if open && !mine {
                        fx.read = Some((conv, m.id.clone()));
                    } else if !mine {
                        c.unread_count += 1;
                    }
                }
                None => fx.reload_list = true,
            }
        }
        Event::Updated(m) => {
            if let Some(t) = s.thread.as_mut().filter(|t| t.id == m.conversation_id) {
                if let Some(slot) = t.messages.iter_mut().find(|x| x.id == m.id) {
                    // The edit does not carry the reactions: they stay.
                    let reactions = std::mem::take(&mut slot.reactions);
                    *slot = Message { reactions, ..m };
                }
            }
            fx.reload_list = true;
        }
        Event::Deleted { message_id } => {
            if let Some(t) = s.thread.as_mut() {
                if let Some(slot) = t.messages.iter_mut().find(|x| x.id == message_id) {
                    slot.deleted = true;
                    slot.edited = false;
                    slot.content = net::Content::default();
                    slot.reactions.clear();
                }
            }
            fx.reload_list = true;
        }
        Event::Reaction { message_id, user_id, emoji, added } => {
            if let Some(t) = s.thread.as_mut() {
                if let Some(m) = t.messages.iter_mut().find(|x| x.id == message_id) {
                    if added {
                        m.add_reaction(&emoji, &user_id);
                    } else {
                        m.remove_reaction(&emoji, &user_id);
                    }
                }
            }
        }
        Event::Presence { user_id, status } => {
            s.presence.insert(user_id, status);
        }
        Event::Typing { conversation_id, user_id, on } => {
            s.typing.retain(|(c, u)| !(c == &conversation_id && u == &user_id));
            if on && user_id != s.me {
                s.typing.push((conversation_id, user_id));
            }
        }
        Event::Read { conversation_id, reader_id } => {
            // Read on another device of this account: the badge clears here too.
            if reader_id == s.me {
                if let Some(c) = s.conversations.iter_mut().find(|c| c.id == conversation_id) {
                    c.unread_count = 0;
                    c.is_unread = false;
                }
            }
        }
        Event::ConversationCreated => fx.reload_list = true,
    }
    fx
}

/// An event reached the UI thread: apply it, show it, run what it asked.
pub(crate) fn on_event(ev: Event) {
    // A message for a conversation that is not on screen notifies (decided before the event changes the state).
    let alert = match &ev {
        Event::NewMessage(m) => STATE.with(|s| crate::alerts::for_message(&s.borrow(), m)),
        _ => None,
    };
    if let Some(alert) = alert {
        crate::alerts::post(&alert);
    }
    let fx = STATE.with(|s| apply(&mut s.borrow_mut(), ev));
    publish();
    crate::media::fetch_missing();
    if fx.reload_list {
        crate::load_list();
    }
    if let Some((conv, message)) = fx.read {
        crate::mark_read_quietly(&conv, &message);
    }
}

/// The socket came up or went down (UI thread). A (re)connection fetches again what was missed meanwhile.
fn set_connected(up: bool) {
    let catch_up = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let was_up = s.live_up;
        s.live_up = up;
        if up {
            s.live_seen = true;
        }
        up && !was_up && s.session.is_some()
    });
    publish();
    if catch_up {
        crate::load_list();
        crate::refresh_thread_quietly();
    }
}

/// Start the live connection of `session` (ends the previous one, if any).
pub(crate) fn start(session: Session) {
    let gen = GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    spawn(async move { run(session, gen).await });
}

/// End the live connection (sign-out).
pub(crate) fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.live_up = false;
        s.live_seen = false;
    });
}

/// The wait before the next attempt: 2 s, doubling, capped at 30 s, so a module restart does not become a reconnect
/// storm from every phone at once.
pub(crate) fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((2u64 << attempt.min(4)).min(30))
}

async fn run(session: Session, gen: u64) {
    let mut attempt = 0u32;
    while GEN.load(Ordering::SeqCst) == gen {
        let was_up = connect_once(&session, gen).await;
        if GEN.load(Ordering::SeqCst) != gen {
            break;
        }
        if was_up {
            kubuno_mobile_render::post_ui(|| set_connected(false));
            attempt = 0;
        } else {
            attempt = attempt.saturating_add(1);
        }
        tokio::time::sleep(backoff(attempt)).await;
    }
}

/// One connection, from the handshake to its end; whether it ever came up.
async fn connect_once(session: &Session, gen: u64) -> bool {
    let Ok(token) = session.owner.access_token().await else { return false };
    let Some(url) = ws_url(&session.account.server, token.expose()) else { return false };
    let socket = match tokio_tungstenite::connect_async(url).await {
        Ok((socket, _)) => socket,
        Err(e) => {
            // Not the URL: it holds the token.
            log::warn!("KUBUNO: live connection failed: {}", e.to_string().split("token=").next().unwrap_or_default());
            return false;
        }
    };
    log::info!("KUBUNO: live connection up");
    let (mut sink, mut stream) = socket.split();
    kubuno_mobile_render::post_ui(|| set_connected(true));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut seconds = 0u32;
    loop {
        tokio::select! {
            frame = stream.next() => match frame {
                Some(Ok(Frame::Text(text))) => {
                    if let Some(ev) = parse_event(text.as_str()) {
                        kubuno_mobile_render::post_ui(move || on_event(ev));
                    }
                }
                Some(Ok(Frame::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = tick.tick() => {
                if GEN.load(Ordering::SeqCst) != gen {
                    let _ = sink.close().await;
                    break;
                }
                seconds += 1;
                // A ping every 25 s keeps the connection alive through the mobile networks' idle timeouts.
                if seconds.is_multiple_of(25) && sink.send(Frame::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Content, Conversation, LastMessage};
    use crate::testing::{self, reset, test_session, wait_until};
    use crate::{Screen, Thread};

    fn frame(event: &str, payload: &str) -> String {
        format!(r#"{{ "event": "{event}", "payload": {payload} }}"#)
    }

    fn message_json(id: &str, sender: &str, text: &str, nonce: &str) -> String {
        format!(
            r#"{{ "id": "{id}", "conversation_id": "c1", "sender_id": "{sender}", "encrypted_data": "{}", "message_type": "text",
                 "reply_to_id": null, "edited_at": null, "deleted_at": null, "nonce": "{nonce}", "created_at": "2026-10-19T09:42:00Z" }}"#,
            net::encode_text_envelope(text)
        )
    }

    fn conv(id: &str) -> Conversation {
        Conversation {
            id: id.into(),
            peer_id: None,
            title: "Alice".into(),
            is_group: false,
            member_count: 2,
            unread_count: 0,
            is_unread: false,
            is_pinned: false,
            is_archived: false,
            last: Some(LastMessage { sender_id: "u2".into(), summary: "avant".into() }),
            activity_ms: 1,
        }
    }

    /// A state with conversation `c1` listed, and open on screen when `open`.
    fn state(open: bool) {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.conversations = vec![conv("c1")];
            if open {
                s.screen = Screen::Conversation;
                s.thread = Some(Thread::new("c1".into(), "Alice".into(), false, 2));
            } else {
                s.screen = Screen::List;
            }
        });
    }

    fn apply_frame(text: &str) -> Effects {
        let ev = parse_event(text).expect("an event");
        STATE.with(|s| apply(&mut s.borrow_mut(), ev))
    }

    #[test]
    fn the_websocket_url_follows_the_servers_scheme() {
        assert_eq!(ws_url("https://dev.kubuno.com", "tok").as_deref(), Some("wss://dev.kubuno.com/api/v1/chat/ws?token=tok"));
        assert_eq!(ws_url("http://10.0.2.2:8787/", "t").as_deref(), Some("ws://10.0.2.2:8787/api/v1/chat/ws?token=t"));
        assert_eq!(ws_url("not a url", "t"), None);
    }

    #[test]
    fn the_reconnect_backoff_doubles_and_is_capped() {
        let secs: Vec<u64> = (0..7).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn every_event_the_module_sends_is_understood() {
        let m = message_json("m1", "u2", "Salut", "n1");
        assert!(matches!(parse_event(&frame("new_message", &format!(r#"{{ "message": {m}, "ephemeral_key": null }}"#))), Some(Event::NewMessage(x)) if x.id == "m1" && x.nonce == "n1"));
        assert!(matches!(parse_event(&frame("message_updated", &format!(r#"{{ "message": {m} }}"#))), Some(Event::Updated(_))));
        assert_eq!(parse_event(&frame("message_updated", r#"{ "message_id": "m1", "deleted": true }"#)), Some(Event::Deleted { message_id: "m1".into() }));
        assert_eq!(
            parse_event(&frame("reaction_update", r#"{ "message_id": "m1", "user_id": "u2", "emoji": "👍", "action": "remove" }"#)),
            Some(Event::Reaction { message_id: "m1".into(), user_id: "u2".into(), emoji: "👍".into(), added: false })
        );
        assert_eq!(parse_event(&frame("presence_update", r#"{ "user_id": "u2", "status": "away", "custom_status": null }"#)), Some(Event::Presence { user_id: "u2".into(), status: "away".into() }));
        assert_eq!(parse_event(&frame("typing_start", r#"{ "conversation_id": "c1", "user_id": "u2" }"#)), Some(Event::Typing { conversation_id: "c1".into(), user_id: "u2".into(), on: true }));
        assert_eq!(parse_event(&frame("message_read", r#"{ "conversation_id": "c1", "reader_id": "me", "up_to": "m1" }"#)), Some(Event::Read { conversation_id: "c1".into(), reader_id: "me".into() }));
        assert_eq!(parse_event(&frame("conversation_created", "{}")), Some(Event::ConversationCreated));
        // What the app does not use, and what is not an event.
        assert_eq!(parse_event(&frame("call_signal", r#"{ "from_user_id": "u2" }"#)), None);
        assert_eq!(parse_event("not json"), None);
        assert_eq!(parse_event(r#"{ "payload": {} }"#), None);
    }

    #[test]
    fn a_message_in_the_open_thread_is_shown_and_read() {
        let _ui = testing::ui_lock();
        state(true);
        let fx = apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m1", "u2", "Salut", "n1"))));
        assert_eq!(fx, Effects { reload_list: false, read: Some(("c1".into(), "m1".into())) });
        STATE.with(|s| {
            let s = s.borrow();
            assert_eq!(s.thread.as_ref().map(|t| t.messages.len()), Some(1));
            assert_eq!(s.conversations[0].unread_count, 0, "read as it lands");
            assert_eq!(s.conversations[0].last.as_ref().map(|l| l.summary.as_str()), Some("Salut"));
        });
        // The same event again (a reconnect replay) adds nothing.
        apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m1", "u2", "Salut", "n1"))));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.messages.len())), Some(1));
    }

    #[test]
    fn a_message_elsewhere_raises_the_badge_and_an_unknown_conversation_reloads_the_list() {
        let _ui = testing::ui_lock();
        state(false);
        let fx = apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m1", "u2", "Salut", "n1"))));
        assert_eq!(fx, Effects::default());
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].unread_count), 1);
        // One's own message from another device does not count as unread.
        apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m2", "me", "Ok", "n2"))));
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].unread_count), 1);
        let other = message_json("m3", "u2", "x", "n3").replace("\"c1\"", "\"c9\"");
        assert!(apply_frame(&frame("new_message", &format!(r#"{{ "message": {other} }}"#))).reload_list);
    }

    #[test]
    fn the_echo_of_ones_own_send_replaces_the_bubble_on_its_way() {
        let _ui = testing::ui_lock();
        state(true);
        STATE.with(|s| {
            s.borrow_mut().outbox.push(crate::Outgoing { conv_id: "c1".into(), nonce: "n7".into(), text: "Coucou".into(), created_ms: 5, failed: false, reply_to: None });
        });
        apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m7", "me", "Coucou", "n7"))));
        STATE.with(|s| {
            let s = s.borrow();
            assert!(s.outbox.is_empty());
            assert_eq!(s.thread.as_ref().map(|t| t.messages.len()), Some(1));
        });
    }

    #[test]
    fn an_edit_a_deletion_and_reactions_change_the_message_in_place() {
        let _ui = testing::ui_lock();
        state(true);
        apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m1", "u2", "Salut", "n1"))));
        apply_frame(&frame("reaction_update", r#"{ "message_id": "m1", "user_id": "me", "emoji": "👍", "action": "add" }"#));
        apply_frame(&frame("reaction_update", r#"{ "message_id": "m1", "user_id": "u2", "emoji": "👍", "action": "add" }"#));
        let users = |s: &State| s.thread.as_ref().map(|t| t.messages[0].reactions.iter().map(|r| r.users.len()).collect::<Vec<_>>());
        assert_eq!(STATE.with(|s| users(&s.borrow())), Some(vec![2]));
        apply_frame(&frame("reaction_update", r#"{ "message_id": "m1", "user_id": "me", "emoji": "👍", "action": "remove" }"#));
        assert_eq!(STATE.with(|s| users(&s.borrow())), Some(vec![1]));

        let edited = message_json("m1", "u2", "Salut tout le monde", "n1").replace(r#""edited_at": null"#, r#""edited_at": "2026-10-19T09:50:00Z""#);
        let fx = apply_frame(&frame("message_updated", &format!(r#"{{ "message": {edited} }}"#)));
        assert!(fx.reload_list);
        STATE.with(|s| {
            let s = s.borrow();
            let m = &s.thread.as_ref().expect("thread").messages[0];
            assert_eq!((m.body().as_str(), m.edited), ("Salut tout le monde", true));
            assert_eq!(m.reactions.len(), 1, "an edit keeps the reactions");
        });

        apply_frame(&frame("message_updated", r#"{ "message_id": "m1", "deleted": true }"#));
        STATE.with(|s| {
            let m = s.borrow().thread.as_ref().expect("thread").messages[0].clone();
            assert!(m.deleted && m.reactions.is_empty() && m.content == Content::default());
        });
    }

    #[test]
    fn typing_shows_in_the_header_until_it_stops_or_the_message_lands() {
        let _ui = testing::ui_lock();
        state(true);
        apply_frame(&frame("typing_start", r#"{ "conversation_id": "c1", "user_id": "u2" }"#));
        let scope = STATE.with(|s| crate::build_scope(&s.borrow(), 0, testing::utc));
        assert_eq!(scope.text("subtitle"), Some("écrit…"));
        apply_frame(&frame("typing_stop", r#"{ "conversation_id": "c1", "user_id": "u2" }"#));
        assert!(STATE.with(|s| s.borrow().typing.is_empty()));
        apply_frame(&frame("typing_start", r#"{ "conversation_id": "c1", "user_id": "u2" }"#));
        apply_frame(&frame("new_message", &format!(r#"{{ "message": {} }}"#, message_json("m1", "u2", "Salut", "n1"))));
        assert!(STATE.with(|s| s.borrow().typing.is_empty()), "a message ends the typing");
        // One's own typing, echoed by another device, is not shown.
        apply_frame(&frame("typing_start", r#"{ "conversation_id": "c1", "user_id": "me" }"#));
        assert!(STATE.with(|s| s.borrow().typing.is_empty()));
    }

    #[test]
    fn presence_and_reads_from_other_devices_update_the_state() {
        let _ui = testing::ui_lock();
        state(false);
        apply_frame(&frame("presence_update", r#"{ "user_id": "u2", "status": "dnd" }"#));
        assert_eq!(STATE.with(|s| s.borrow().presence.get("u2").cloned()), Some("dnd".to_string()));
        STATE.with(|s| s.borrow_mut().conversations[0].unread_count = 3);
        apply_frame(&frame("message_read", r#"{ "conversation_id": "c1", "reader_id": "u2" }"#));
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].unread_count), 3, "someone else read it");
        apply_frame(&frame("message_read", r#"{ "conversation_id": "c1", "reader_id": "me" }"#));
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].unread_count), 0);
    }

    #[test]
    fn the_banner_shows_only_after_a_drop() {
        let _ui = testing::ui_lock();
        state(false);
        let banner = || STATE.with(|s| crate::build_scope(&s.borrow(), 0, testing::utc)).text("live_banner").map(str::to_string);
        assert_eq!(banner().as_deref(), Some(""), "not connected yet at launch: nothing to report");
        set_connected(true);
        assert_eq!(banner().as_deref(), Some(""));
        set_connected(false);
        assert_eq!(banner().as_deref(), Some("1"));
    }

    /// A one-connection websocket server: it checks the handshake path (token in the query), sends `frames`, then
    /// holds the connection until the client leaves.
    fn ws_server(frames: Vec<String>) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            #[allow(clippy::result_large_err)]
            let callback = |req: &tungstenite::handshake::server::Request, resp| {
                let _ = tx.send(req.uri().to_string());
                Ok(resp)
            };
            let Ok(mut ws) = tungstenite::accept_hdr(stream, callback) else { return };
            for f in frames {
                if ws.send(tungstenite::Message::text(f)).is_err() {
                    return;
                }
            }
            while ws.read().is_ok() {}
        });
        (base, rx)
    }

    #[test]
    fn the_socket_connects_with_a_token_and_delivers_events_to_the_state() {
        let _ui = testing::ui_lock();
        let m = message_json("m1", "u2", "En direct", "n1");
        let (base, uri) = ws_server(vec![frame("new_message", &format!(r#"{{ "message": {m} }}"#))]);
        state(true);
        let session = test_session(&base);
        STATE.with(|s| s.borrow_mut().session = Some(session.clone()));
        start(session);
        wait_until(|| STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| !t.messages.is_empty())));
        let path = uri.recv_timeout(Duration::from_secs(5)).expect("handshake");
        assert!(path.starts_with("/api/v1/chat/ws?token="), "{path}");
        assert!(STATE.with(|s| s.borrow().live_up));
        stop();
    }
}
