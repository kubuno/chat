//! Presence: who is online, and one's own status.
//!
//! The module tells each person's direct contacts when their status changes (`presence_update` on the live socket,
//! see `live.rs`) and answers `GET /presence/{user}` for the status right now. A direct conversation shows its other
//! person's status in the header (a coloured dot in the list for online / away / do-not-disturb); the "Vous" tab sets
//! one's own (`PATCH /presence`): online, away or do not disturb, the last two outliving a reconnection.

use kubuno_mobile_account::{spawn, ApiError};
use kubuno_mobile_render::{post_ui, Scope};

use crate::net;
use crate::{api, begin_sign_in, publish, session_expired, State, STATE};

/// The statuses one can choose, as the module's `status` and what the screen calls them.
pub(crate) const STATUSES: [(&str, &str); 3] = [("online", "En ligne"), ("away", "Absent"), ("dnd", "Ne pas déranger")];

/// The most direct conversations whose status is asked for when the list loads.
const LIST_PEERS_MAX: usize = 20;

/// What a status is called on screen (anything unknown, and `offline`, reads as offline).
pub(crate) fn label(status: &str) -> &'static str {
    STATUSES.iter().find(|(k, _)| *k == status).map_or("Hors ligne", |(_, l)| l)
}

/// The colour of the dot of a status; none for offline.
pub(crate) fn dot_color(status: &str) -> Option<&'static str> {
    match status {
        "online" => Some("#22C55E"),
        "away" => Some("#F59E0B"),
        "dnd" => Some("#EF4444"),
        _ => None,
    }
}

/// Ask the module for the status of `user_id` (when it is not known yet).
pub(crate) fn fetch(user_id: &str) {
    let Some(api) = api() else { return };
    if user_id.is_empty() || STATE.with(|s| s.borrow().presence.contains_key(user_id)) {
        return;
    }
    let user_id = user_id.to_string();
    spawn(async move {
        let result = net::get_presence(&api, &user_id).await;
        post_ui(move || finish_fetch(user_id, result));
    });
}

/// Ask for the status of the direct conversations' people on the list (a few, the ones not known yet).
pub(crate) fn fetch_list_peers() {
    let peers: Vec<String> = STATE.with(|s| {
        let s = s.borrow();
        s.conversations.iter().filter_map(|c| c.peer_id.clone()).filter(|p| !s.presence.contains_key(p)).take(LIST_PEERS_MAX).collect()
    });
    for peer in peers {
        fetch(&peer);
    }
}

/// The status of `user_id` came back.
pub(crate) fn finish_fetch(user_id: String, result: Result<String, ApiError>) {
    match result {
        Ok(status) => {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                if user_id == s.me {
                    s.my_status = status.clone();
                }
                s.presence.entry(user_id).or_insert(status);
            });
            publish();
        }
        Err(e) if session_expired(&e) => begin_sign_in(),
        // A nicety: the header just shows no status.
        Err(e) => log::warn!("KUBUNO: presence failed: {e}"),
    }
}

/// A status of the "Vous" tab was tapped (`item` = its index in [`STATUSES`]).
pub(crate) fn set_status(item: Option<usize>) {
    let Some(status) = item.and_then(|i| STATUSES.get(i)).map(|(k, _)| (*k).to_string()) else { return };
    let Some(api) = api() else { return };
    let before = STATE.with(|s| std::mem::replace(&mut s.borrow_mut().my_status, status.clone()));
    publish();
    spawn(async move {
        let result = net::set_presence(&api, &status).await;
        post_ui(move || finish_set(before, result));
    });
}

/// The module answered: when it refused, the previous status comes back.
pub(crate) fn finish_set(before: String, result: Result<(), ApiError>) {
    match result {
        Ok(()) => {}
        Err(e) if session_expired(&e) => begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: setting the status failed: {e}");
            STATE.with(|s| s.borrow_mut().my_status = before);
            publish();
        }
    }
}

/// The status chips of the "Vous" tab.
pub(crate) fn add_scope(scope: Scope, s: &State) -> Scope {
    let chips: Vec<Scope> = STATUSES
        .iter()
        .map(|(key, name)| {
            let on = *key == s.my_status;
            Scope::new()
                .set("name", *name)
                .set("bg", if on { "#DBEAFE" } else { "#F1F3F4" })
                .set("fg", if on { "#1D4ED8" } else { "#374151" })
        })
        .collect();
    scope.list("statuses", chips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, reset, serve, test_session, wait_until};

    #[test]
    fn statuses_have_names_and_dots() {
        assert_eq!((label("online"), label("away"), label("dnd"), label("offline"), label("???")), ("En ligne", "Absent", "Ne pas déranger", "Hors ligne", "Hors ligne"));
        assert_eq!((dot_color("online"), dot_color("offline")), (Some("#22C55E"), None));
    }

    #[test]
    fn a_status_is_fetched_once_and_kept() {
        let _ui = testing::ui_lock();
        let mock = serve(|req| match req.path() {
            "/api/v1/chat/presence/u2" => (200, r#"{ "presence": { "user_id": "u2", "status": "away", "custom_status": null } }"#.into()),
            _ => (404, "{}".into()),
        });
        reset();
        STATE.with(|s| s.borrow_mut().session = Some(test_session(&mock.base)));
        fetch("u2");
        wait_until(|| STATE.with(|s| s.borrow().presence.get("u2").cloned()).is_some());
        assert_eq!(STATE.with(|s| s.borrow().presence.get("u2").cloned()).as_deref(), Some("away"));
        fetch("u2");
        fetch("");
        assert_eq!(mock.seen().len(), 1, "known statuses are not asked again");
    }

    #[test]
    fn the_list_asks_for_the_direct_conversations_people_only() {
        let _ui = testing::ui_lock();
        let mock = serve(|_| (200, r#"{ "presence": { "status": "online" } }"#.into()));
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.session = Some(test_session(&mock.base));
            s.conversations = vec![
                net::Conversation { id: "c1".into(), peer_id: Some("u2".into()), ..net::Conversation::default() },
                net::Conversation { id: "c2".into(), peer_id: None, is_group: true, ..net::Conversation::default() },
            ];
        });
        fetch_list_peers();
        wait_until(|| !mock.seen().is_empty());
        assert_eq!(mock.seen().len(), 1);
        assert_eq!(mock.seen()[0].target, "/api/v1/chat/presence/u2");
    }

    #[test]
    fn choosing_a_status_shows_at_once_and_goes_back_when_refused() {
        let _ui = testing::ui_lock();
        let mock = serve(|_| (200, r#"{ "ok": true }"#.into()));
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.my_status = "online".into();
            s.session = Some(test_session(&mock.base));
        });
        set_status(Some(2));
        assert_eq!(STATE.with(|s| s.borrow().my_status.clone()), "dnd");
        wait_until(|| !mock.seen().is_empty());
        let req = &mock.seen()[0];
        assert_eq!((req.method.as_str(), req.target.as_str()), ("PATCH", "/api/v1/chat/presence"));
        assert_eq!(req.json()["status"], "dnd");
        let scope = STATE.with(|s| add_scope(Scope::new(), &s.borrow()));
        let chips = scope.items("statuses").expect("chips");
        assert_eq!((chips[2].text("bg"), chips[0].text("bg")), (Some("#DBEAFE"), Some("#F1F3F4")));
        finish_set("online".into(), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(STATE.with(|s| s.borrow().my_status.clone()), "online");
        set_status(Some(9)); // not a status
        assert_eq!(STATE.with(|s| s.borrow().my_status.clone()), "online");
    }

    #[test]
    fn a_direct_header_and_row_show_the_other_persons_status() {
        let _ui = testing::ui_lock();
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.screen = crate::Screen::List;
            s.conversations = vec![net::Conversation { id: "c1".into(), title: "Alice".into(), peer_id: Some("u2".into()), activity_ms: 1, ..net::Conversation::default() }];
            let mut t = crate::Thread::new("c1".into(), "Alice".into(), false, 2);
            t.peer = Some("u2".into());
            t.status.clear();
            s.thread = Some(t);
        });
        let scope = || STATE.with(|s| crate::build_scope(&s.borrow(), 0, testing::utc));
        assert_eq!(scope().text("subtitle"), Some(""), "unknown until the module says");
        assert_eq!(scope().items("rows").expect("rows")[0].text("has_dot"), Some(""));
        finish_fetch("u2".into(), Ok("dnd".into()));
        assert_eq!(scope().text("subtitle"), Some("Ne pas déranger"));
        let row = &scope().items("rows").expect("rows")[0].clone();
        assert_eq!((row.text("has_dot"), row.text("dot_color")), (Some("1"), Some("#EF4444")));
        // The live event moves it; offline has no dot.
        STATE.with(|s| s.borrow_mut().presence.insert("u2".into(), "offline".into()));
        assert_eq!(scope().text("subtitle"), Some("Hors ligne"));
        assert_eq!(scope().items("rows").expect("rows")[0].text("has_dot"), Some(""));
    }
}
