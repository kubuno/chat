//! The "new discussion" screen: search the people directory, start a direct conversation with one tap, or pick several
//! people and name a group. The module answers a direct creation with the existing conversation of the pair when there
//! is one, so starting it twice never makes two.
//!
//! Binds (see `views/newchat.kbview`): `nc_title`, the two modes' flags `nc_direct` / `nc_group`, `nc_selection` (who
//! is picked), `nc_can_create` (a name and at least one person), `nc_busy`, `nc_has_status` + `nc_status`, and the
//! `people` list (`name`, `handle`, `initials`, `avatar_bg`, `picked`).

use kubuno_mobile_account::{spawn, ApiError};
use kubuno_mobile_render::{input_set_value, input_value, post_ui, Scope};

use crate::net::{self, Person};
use crate::{
    api, avatar_slot, begin_sign_in, flag, initials, publish, session_expired, Screen, State, Thread, AVATAR_COLORS, STATE,
};

/// The `x:Name` of the search field and of the group name field in `newchat.kbview`.
const SEARCH: &str = "nc_search";
const GROUP_NAME: &str = "nc_group_name";

/// The most people one group takes from this screen (the module's own cap is higher; this keeps the selection line
/// readable and the request small).
const GROUP_MAX: usize = 50;

/// What the new-discussion screen holds.
#[derive(Default)]
pub(crate) struct NewChat {
    /// What was typed in the search field.
    pub query: String,
    /// The directory's answer to [`Self::query`] (the user themself left out).
    pub results: Vec<Person>,
    /// The people picked for a group, in the order they were picked.
    pub selected: Vec<Person>,
    /// Picking people for a group (a tap toggles) instead of starting a direct conversation (a tap opens it).
    pub group_mode: bool,
    /// The group's name, as typed.
    pub group_name: String,
    /// The loading / empty / error line.
    pub status: String,
    /// A creation is on its way (taps are ignored until it answers).
    pub creating: bool,
    /// Bumped on every search, so a late answer for a superseded query is ignored.
    pub gen: u64,
}

impl NewChat {
    /// An empty screen (const, so the app state can be built in a `const` initializer).
    pub(crate) const fn new() -> Self {
        NewChat {
            query: String::new(),
            results: Vec::new(),
            selected: Vec::new(),
            group_mode: false,
            group_name: String::new(),
            status: String::new(),
            creating: false,
            gen: 0,
        }
    }

    /// A group can be created: it has a name and at least one other member.
    fn can_create(&self) -> bool {
        !self.creating && !self.group_name.trim().is_empty() && !self.selected.is_empty()
    }
}

/// The scope entries of the screen.
pub(crate) fn add_scope(scope: Scope, s: &State) -> Scope {
    let n = &s.newchat;
    let rows: Vec<Scope> = n
        .results
        .iter()
        .map(|p| {
            Scope::new()
                .set("name", p.name.clone())
                .set("handle", format!("@{}", p.username))
                .set("initials", initials(&p.name))
                .set("avatar_bg", AVATAR_COLORS[avatar_slot(&p.name)])
                .set("picked", flag(n.selected.iter().any(|x| x.id == p.id)))
        })
        .collect();
    let selection = match n.selected.len() {
        0 => "Choisissez au moins une personne".to_string(),
        _ => n.selected.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "),
    };
    scope
        .set("nc_title", if n.group_mode { "Nouveau groupe" } else { "Nouvelle discussion" })
        .set("nc_direct", flag(!n.group_mode))
        .set("nc_group", flag(n.group_mode))
        .set("nc_selection", selection)
        .set("nc_can_create", flag(n.can_create()))
        .set("nc_busy", flag(n.creating))
        .set("nc_has_status", flag(!n.status.is_empty()))
        .set("nc_status", n.status.clone())
        .list("people", rows)
}

/// The "+" of the list: open the screen on the unit's directory.
pub(crate) fn open() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.newchat = NewChat::default();
        s.screen = Screen::NewChat;
    });
    input_set_value(SEARCH, "");
    input_set_value(GROUP_NAME, "");
    search("");
}

/// Back to the list.
pub(crate) fn back() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.newchat.gen = s.newchat.gen.wrapping_add(1);
        s.screen = Screen::List;
    });
    publish();
}

/// "Nouveau groupe": the same people, but a tap picks instead of opening.
pub(crate) fn start_group() {
    STATE.with(|s| s.borrow_mut().newchat.group_mode = true);
    publish();
}

/// Leave the group mode (back to one-tap direct conversations).
pub(crate) fn cancel_group() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.newchat.group_mode = false;
        s.newchat.selected.clear();
    });
    publish();
}

/// The search field changed: ask the directory for what it now holds.
pub(crate) fn typed(text: Option<&str>) {
    let query = text.map(str::to_string).or_else(|| input_value(SEARCH)).unwrap_or_default();
    search(&query);
}

/// The group name field changed.
pub(crate) fn name_typed(text: Option<&str>) {
    let name = text.map(str::to_string).or_else(|| input_value(GROUP_NAME)).unwrap_or_default();
    STATE.with(|s| s.borrow_mut().newchat.group_name = name);
    publish();
}

/// Ask the directory for `query` (the empty query lists the unit's directory).
fn search(query: &str) {
    let Some(api) = api() else { return };
    let query = query.trim().to_string();
    let gen = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.newchat.gen = s.newchat.gen.wrapping_add(1);
        s.newchat.query = query.clone();
        if s.newchat.results.is_empty() {
            s.newchat.status = "Recherche…".into();
        }
        s.newchat.gen
    });
    publish();
    spawn(async move {
        let result = net::search_users(&api, &query).await;
        post_ui(move || finish_search(gen, result));
    });
}

pub(crate) fn finish_search(gen: u64, result: Result<Vec<Person>, ApiError>) {
    if STATE.with(|s| s.borrow().newchat.gen) != gen {
        return;
    }
    match result {
        Ok(found) => STATE.with(|s| {
            let mut s = s.borrow_mut();
            let me = s.me.clone();
            s.newchat.results = found.into_iter().filter(|p| p.id != me).collect();
            s.newchat.status = if s.newchat.results.is_empty() { "Personne ne correspond.".into() } else { String::new() };
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: people search failed: {e}");
            STATE.with(|s| s.borrow_mut().newchat.status = "Impossible de charger les contacts.".into());
        }
    }
    publish();
}

/// A person was tapped (`item` = their row): open the direct conversation, or toggle them in the group.
pub(crate) fn pick(item: Option<usize>) {
    enum Next {
        Direct(Person),
        Toggled,
        Nothing,
    }
    let next = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.newchat.creating {
            return Next::Nothing;
        }
        let Some(person) = item.and_then(|i| s.newchat.results.get(i)).cloned() else { return Next::Nothing };
        if !s.newchat.group_mode {
            return Next::Direct(person);
        }
        if let Some(at) = s.newchat.selected.iter().position(|p| p.id == person.id) {
            s.newchat.selected.remove(at);
        } else if s.newchat.selected.len() < GROUP_MAX {
            s.newchat.selected.push(person);
        }
        Next::Toggled
    });
    match next {
        Next::Direct(person) => create_direct(person),
        Next::Toggled => publish(),
        Next::Nothing => {}
    }
}

fn create_direct(person: Person) {
    let Some(api) = api() else { return };
    STATE.with(|s| s.borrow_mut().newchat.creating = true);
    publish();
    spawn(async move {
        let result = net::create_direct(&api, &person.id).await;
        post_ui(move || finish_created(person.name, false, 2, Some(person.id), result));
    });
}

/// "Créer le groupe": the name and the people are checked again here, whatever the button said.
pub(crate) fn create_group() {
    let Some(api) = api() else { return };
    let request = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !s.newchat.can_create() {
            return None;
        }
        s.newchat.creating = true;
        let ids: Vec<String> = s.newchat.selected.iter().map(|p| p.id.clone()).collect();
        Some((s.newchat.group_name.trim().to_string(), ids))
    });
    let Some((name, ids)) = request else { return };
    publish();
    spawn(async move {
        let result = net::create_group(&api, &name, &ids).await;
        let members = i64::try_from(ids.len()).unwrap_or(0) + 1;
        post_ui(move || finish_created(name, true, members, None, result));
    });
}

/// The module created (or found) the conversation: open it, and reload the list so it shows there.
pub(crate) fn finish_created(title: String, is_group: bool, member_count: i64, peer: Option<String>, result: Result<String, ApiError>) {
    match result {
        Ok(id) => {
            log::info!("KUBUNO: conversation ready: {id}");
            STATE.with(|s| s.borrow_mut().newchat = NewChat::default());
            input_set_value(SEARCH, "");
            input_set_value(GROUP_NAME, "");
            let mut thread = Thread::new(id, title, is_group, member_count);
            thread.peer = peer;
            crate::open_thread(thread);
            crate::load_list();
        }
        Err(e) if session_expired(&e) => begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: creating the conversation failed: {e}");
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.newchat.creating = false;
                s.newchat.status = "Impossible de créer la discussion. Réessayez.".into();
            });
            publish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, serve, test_session, wait_until};

    fn person(id: &str, name: &str) -> Person {
        Person { id: id.into(), name: name.into(), username: name.to_lowercase().replace(' ', ".") }
    }

    fn signed_in_on_new_chat(people: Vec<Person>) {
        crate::testing::reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::NewChat;
            s.me = "me".into();
            s.newchat.results = people;
        });
    }

    fn scope() -> Scope {
        STATE.with(|s| crate::build_scope(&s.borrow(), 0, crate::testing::utc))
    }

    #[test]
    fn the_directory_hides_the_user_and_says_when_nobody_matches() {
        let _ui = testing::ui_lock();
        signed_in_on_new_chat(Vec::new());
        finish_search(0, Ok(vec![person("me", "Zoé Test"), person("u2", "Alice Nguyen")]));
        let scope = scope();
        let rows = scope.items("people").expect("people");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text("name"), Some("Alice Nguyen"));
        assert_eq!(rows[0].text("handle"), Some("@alice.nguyen"));
        assert_eq!(rows[0].text("initials"), Some("AN"));
        finish_search(0, Ok(Vec::new()));
        assert_eq!(STATE.with(|s| s.borrow().newchat.status.clone()), "Personne ne correspond.");
        // A stale answer changes nothing.
        STATE.with(|s| s.borrow_mut().newchat.gen = 4);
        finish_search(3, Ok(vec![person("u9", "Stale")]));
        assert!(STATE.with(|s| s.borrow().newchat.results.is_empty()));
    }

    #[test]
    fn picking_people_for_a_group_toggles_them_and_the_button_needs_a_name() {
        let _ui = testing::ui_lock();
        signed_in_on_new_chat(vec![person("u2", "Alice Nguyen"), person("u3", "Marc Dupont")]);
        start_group();
        assert_eq!(scope().text("nc_title"), Some("Nouveau groupe"));
        pick(Some(1));
        pick(Some(0));
        assert_eq!(scope().text("nc_selection"), Some("Marc Dupont, Alice Nguyen"));
        assert_eq!(scope().items("people").map(|r| r.iter().all(|x| x.text("picked") == Some("1"))), Some(true));
        assert_eq!(scope().text("nc_can_create"), Some(""), "no name yet");
        name_typed(Some("  Équipe  "));
        assert_eq!(scope().text("nc_can_create"), Some("1"));
        pick(Some(1));
        assert_eq!(scope().text("nc_selection"), Some("Alice Nguyen"));
        pick(Some(0));
        assert_eq!(scope().text("nc_can_create"), Some(""), "nobody picked");
        assert_eq!(scope().text("nc_selection"), Some("Choisissez au moins une personne"));
        // A tap past the list does nothing.
        pick(Some(9));
        pick(None);
    }

    #[test]
    fn leaving_the_group_mode_forgets_the_selection() {
        let _ui = testing::ui_lock();
        signed_in_on_new_chat(vec![person("u2", "Alice Nguyen")]);
        start_group();
        pick(Some(0));
        cancel_group();
        assert!(STATE.with(|s| s.borrow().newchat.selected.is_empty() && !s.borrow().newchat.group_mode));
        assert_eq!(scope().text("nc_title"), Some("Nouvelle discussion"));
    }

    #[test]
    fn a_created_conversation_opens_on_its_thread() {
        let _ui = testing::ui_lock();
        signed_in_on_new_chat(Vec::new());
        finish_created("Alice Nguyen".into(), false, 2, None, Ok("c1".into()));
        assert_eq!(crate::screen(), Screen::Conversation);
        let (id, title) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.id.clone(), t.title.clone())
        });
        assert_eq!((id.as_str(), title.as_str()), ("c1", "Alice Nguyen"));
    }

    #[test]
    fn a_refused_creation_keeps_the_screen_and_says_so() {
        let _ui = testing::ui_lock();
        signed_in_on_new_chat(vec![person("u2", "Alice Nguyen")]);
        STATE.with(|s| s.borrow_mut().newchat.creating = true);
        finish_created("x".into(), false, 2, None, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(crate::screen(), Screen::NewChat);
        assert!(!STATE.with(|s| s.borrow().newchat.creating));
        assert!(STATE.with(|s| s.borrow().newchat.status.clone()).starts_with("Impossible de créer"));
    }

    #[test]
    fn a_direct_tap_creates_the_conversation_on_the_server_and_opens_it() {
        let _ui = testing::ui_lock();
        let mock = serve(|req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/v1/chat/conversations") => (200, r#"{ "conversation": { "id": "c7" } }"#.into()),
            ("GET", "/api/v1/chat/conversations") => (200, r#"{ "conversations": [] }"#.into()),
            _ => (404, "{}".into()),
        });
        signed_in_on_new_chat(vec![person("u2", "Alice Nguyen")]);
        STATE.with(|s| s.borrow_mut().session = Some(test_session(&mock.base)));
        pick(Some(0));
        assert!(STATE.with(|s| s.borrow().newchat.creating), "taps are ignored while it is on its way");
        pick(Some(0));
        wait_until(|| crate::screen() == Screen::Conversation);
        let posts: Vec<_> = mock.seen().into_iter().filter(|r| r.method == "POST").collect();
        assert_eq!(posts.len(), 1, "the second tap was ignored");
        assert_eq!(posts[0].json()["target_user"], "u2");
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.id.clone())), Some("c7".to_string()));
    }

    #[test]
    fn a_group_is_created_with_its_name_and_members() {
        let _ui = testing::ui_lock();
        let mock = serve(|req| match (req.method.as_str(), req.path()) {
            ("POST", "/api/v1/chat/conversations") => (200, r#"{ "conversation": { "id": "g9" } }"#.into()),
            ("GET", "/api/v1/chat/conversations") => (200, r#"{ "conversations": [] }"#.into()),
            _ => (404, "{}".into()),
        });
        signed_in_on_new_chat(vec![person("u2", "Alice Nguyen"), person("u3", "Marc Dupont")]);
        STATE.with(|s| s.borrow_mut().session = Some(test_session(&mock.base)));
        create_group(); // nothing picked, no name: refused
        assert!(mock.seen().is_empty());
        start_group();
        pick(Some(0));
        pick(Some(1));
        name_typed(Some("Équipe Design"));
        create_group();
        wait_until(|| crate::screen() == Screen::Conversation);
        let post = mock.seen().into_iter().find(|r| r.method == "POST").expect("post");
        assert_eq!(post.json(), serde_json::json!({ "conv_type": "group", "name": "Équipe Design", "member_ids": ["u2", "u3"] }));
        let (title, group, count) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.title.clone(), t.is_group, t.member_count)
        });
        assert_eq!((title.as_str(), group, count), ("Équipe Design", true, 3));
    }
}
