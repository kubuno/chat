//! Kubuno Chat for mobile - the app, portable (no OS, no window system).
//!
//! The app is a set of `.kbview` screens (`views/`, edited in Visual Studio like every Kubuno view) rendered by the
//! shared Kubuno mobile renderer (`kubuno-mobile-render`, core repository). The account comes from the core: the
//! shared sign-in screens (`kubuno-mobile-signin`) and the session (`kubuno-mobile-account`). The Android and iOS
//! entry points (`../android`, `../ios`) hand [`APP`] to the shell of their OS.
//!
//! This module is the view-model: it holds the app state on the UI thread, runs the real Chat server calls off it
//! ([`net`]), and publishes the state to the data-bound screens. This first functional pass is READ-ONLY: sign in (or
//! restore the session), list the conversations, open one and read a page of its messages (and the earlier ones on
//! demand). Sending, creating a conversation, calls, presence, reactions, marking a thread read and the realtime
//! socket (`/api/v1/chat/ws`) are still to be ported: a thread shows what the server held when it was opened, and a
//! tap on the status line reloads it.

mod clock;
mod net;

use std::cell::RefCell;
use std::collections::BTreeMap;

use kubuno_mobile_account::{platform_store, spawn, ApiClient, ApiError, ErrorClass, Session};
use kubuno_mobile_render::{post_ui, set_data, App, Scope, TapEvent};

use clock::OffsetFn;
use net::{Conversation, Member, Message};

/// The `conversationlist.kbview` screen: the Discussions tab.
pub const CONVERSATIONLIST: &str = include_str!("views/conversationlist.kbview");
/// The `actus.kbview` screen.
pub const ACTUS: &str = include_str!("views/actus.kbview");
/// The `call.kbview` screen.
pub const CALL: &str = include_str!("views/call.kbview");
/// The `conversation.kbview` screen: an open thread.
pub const CONVERSATION: &str = include_str!("views/conversation.kbview");
/// The `newchat.kbview` screen.
pub const NEWCHAT: &str = include_str!("views/newchat.kbview");
/// The `onboarding.kbview` screen (replaced by the shared sign-in screens of the core).
pub const ONBOARDING: &str = include_str!("views/onboarding.kbview");
/// The `you.kbview` screen: the profile tab.
pub const YOU: &str = include_str!("views/you.kbview");

/// Where each wired screen sits in [`VIEWS`].
const IDX_LIST: usize = 0;
const IDX_CONVERSATION: usize = 3;
const IDX_YOU: usize = 6;
/// Where the shared sign-in screens start in [`VIEWS`].
const SIGNIN_FIRST: usize = 7;

/// Every screen: the app's own (the conversation list first; the screens not wired yet stay for the next passes),
/// then the shared sign-in screens of the core.
pub const VIEWS: &[&str] = &[
    CONVERSATIONLIST,
    ACTUS,
    CALL,
    CONVERSATION,
    NEWCHAT,
    ONBOARDING,
    YOU,
    kubuno_mobile_signin::SERVER,
    kubuno_mobile_signin::LOGIN,
    kubuno_mobile_signin::TOTP,
];

/// How many characters of the member list a group's header subtitle shows.
const SUBTITLE_MAX: usize = 80;
/// The most conversations whose member names are remembered (they name the speaker in a group row's preview).
const NAMES_MAX: usize = 64;

/// Which full-screen view is shown; the whole-screen navigation is the app's state machine (data bindings fill each
/// screen's dynamic text and lists).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Screen {
    SignIn,
    /// The Discussions tab.
    List,
    /// An open thread ([`State::thread`]).
    Conversation,
    /// The profile tab.
    You,
}

/// The conversation being read. Only that one thread is held: nothing is cached across threads.
struct Thread {
    id: String,
    title: String,
    is_group: bool,
    member_count: i64,
    /// Oldest first.
    messages: Vec<Message>,
    /// The loading / empty / error line.
    status: String,
    /// The server may hold messages older than the first one held.
    has_more: bool,
    /// An older page is on its way.
    loading_older: bool,
}

/// The app state, on the UI thread (the shell runs `setup`, the events and the rendering on one thread). Every change
/// is published to the renderer's data context with [`publish`]; background calls post their results back here.
struct State {
    screen: Screen,
    session: Option<Session>,
    /// The signed-in user's id: tells an outgoing message from an incoming one.
    me: String,
    account_label: String,
    account_email: String,
    account_username: String,
    account_server: String,

    /// The conversations as the server sent them (the archived ones too); the list shows [`visible`] of them.
    conversations: Vec<Conversation>,
    /// The loading / empty / error line of the list.
    list_status: String,
    /// Bumped on every list load, so a late answer for a superseded load is ignored.
    list_gen: u64,

    /// The open thread, if any.
    thread: Option<Thread>,
    /// Bumped whenever a thread is opened, reloaded or closed, so a late answer for a thread no longer on screen is
    /// ignored.
    thread_gen: u64,

    /// The members of the conversations opened so far (capped), who name the speaker in a group row's preview.
    members: BTreeMap<String, Vec<Member>>,
}

impl State {
    const fn new() -> Self {
        State {
            screen: Screen::SignIn,
            session: None,
            me: String::new(),
            account_label: String::new(),
            account_email: String::new(),
            account_username: String::new(),
            account_server: String::new(),
            conversations: Vec::new(),
            list_status: String::new(),
            list_gen: 0,
            thread: None,
            thread_gen: 0,
            members: BTreeMap::new(),
        }
    }

    /// The name of `user_id` in conversation `conv_id`, once that conversation's members are known.
    fn member_name(&self, conv_id: &str, user_id: &str) -> Option<&str> {
        self.members.get(conv_id)?.iter().find(|m| m.user_id == user_id).map(|m| m.name.as_str())
    }
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::new()) };
}

fn screen() -> Screen {
    STATE.with(|s| s.borrow().screen)
}

/// The authenticated API client of the current session, if signed in (cheap to clone, `Send`, moved into a worker).
fn api() -> Option<ApiClient> {
    STATE.with(|s| s.borrow().session.as_ref().map(|x| x.api.clone()))
}

/// Whether a transport error means the session is over (the refresh token was rejected): the user must sign in again.
/// Any other failure (offline, a server hiccup) leaves the session intact.
fn session_expired(e: &ApiError) -> bool {
    e.class() == ErrorClass::SessionExpired
}

// ── What the screens bind to ──────────────────────────────────────────────────────────────────────────────────────

/// The renderer's own `Avatar` colours (eight): an avatar here is a circle in one of them, picked from the name the way
/// the renderer picks (so a row looks the same as the `Avatar` the screens were designed with).
const AVATAR_SLOTS: usize = 8;

/// Which of the [`AVATAR_SLOTS`] colours `seed` gets: the renderer's own hash.
fn avatar_slot(seed: &str) -> usize {
    seed.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b))) as usize % AVATAR_SLOTS
}

/// The one or two letters an avatar shows (the renderer's rule: the first letter of the first two words).
fn initials(name: &str) -> String {
    let letters: String = name
        .split(|c: char| c.is_whitespace() || c == '@' || c == '.')
        .filter(|p| !p.is_empty())
        .take(2)
        .filter_map(|p| p.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    if letters.is_empty() {
        "?".to_string()
    } else {
        letters
    }
}

/// A list with one empty item, or none: how a view shows a part only when it applies (the renderer has no conditional
/// attribute, but a `Repeater` over a list of zero or one item is a conditional block).
fn one(on: bool) -> Vec<Scope> {
    if on {
        vec![Scope::new()]
    } else {
        Vec::new()
    }
}

/// A zero-or-one list holding a single `text` item.
fn line(text: &str) -> Vec<Scope> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Scope::new().set("text", text)]
    }
}

/// Add the `{prefix}0` … `{prefix}7` lists to `scope`: one item in the list of `slot`, none in the others, so the view
/// shows exactly one of its eight colour variants (none at all when `slot` is `None`).
fn with_slots(mut scope: Scope, prefix: &str, slot: Option<usize>) -> Scope {
    for i in 0..AVATAR_SLOTS {
        scope = scope.list(format!("{prefix}{i}"), one(slot == Some(i)));
    }
    scope
}

/// The conversations the list shows: not archived, pinned first, then the most recently active (the server's order
/// breaks ties). The row a tap lands on is an index into this list.
fn visible(conversations: &[Conversation]) -> Vec<&Conversation> {
    let mut rows: Vec<&Conversation> = conversations.iter().filter(|c| !c.is_archived).collect();
    rows.sort_by(|a, b| b.is_pinned.cmp(&a.is_pinned).then(b.activity_ms.cmp(&a.activity_ms)));
    rows
}

/// The unread badge: the count, `99+` past ninety-nine.
fn badge_text(count: i64) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// The preview line of a row: the newest message, led by who wrote it - "Vous" for oneself, the member's name in a
/// group once the members are known (they are learned when a conversation is opened).
fn preview_line(s: &State, conv: &Conversation) -> String {
    let Some(last) = &conv.last else { return String::new() };
    if last.summary.is_empty() {
        return String::new();
    }
    if last.sender_id == s.me {
        return format!("Vous : {}", last.summary);
    }
    if conv.is_group {
        if let Some(name) = s.member_name(&conv.id, &last.sender_id) {
            return format!("{name} : {}", last.summary);
        }
    }
    last.summary.clone()
}

/// The row scopes of the list.
fn row_scopes(s: &State, now_ms: i64, off: OffsetFn) -> Vec<Scope> {
    visible(&s.conversations)
        .into_iter()
        .map(|c| {
            let unread = c.unread();
            let time = clock::row_stamp(c.activity_ms, now_ms, off);
            let row = Scope::new()
                .set("title", c.title.clone())
                .set("preview", preview_line(s, c))
                .set("time", time)
                .set("initials", initials(&c.title))
                .set("count", badge_text(c.unread_count))
                .list("title_unread", one(unread))
                .list("title_read", one(!unread))
                .list("time_unread", one(unread))
                .list("time_read", one(!unread))
                .list("badge", one(c.unread_count > 0));
            with_slots(row, "av", Some(avatar_slot(&c.title)))
        })
        .collect()
}

/// The subtitle of a group's header: its members' names once known, else how many there are. Nothing for a direct
/// conversation (presence is not ported yet).
fn thread_subtitle(s: &State, t: &Thread) -> String {
    if !t.is_group {
        return String::new();
    }
    match s.members.get(&t.id) {
        Some(members) if !members.is_empty() => {
            members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ").chars().take(SUBTITLE_MAX).collect()
        }
        _ if t.member_count > 0 => format!("{} participants", t.member_count),
        _ => String::new(),
    }
}

/// The message scopes of the open thread: oldest first, each with the day separator it opens (if any), the extra
/// space when the sender changes, and either its incoming or its outgoing bubble. In a group, an incoming bubble that
/// starts a run names its sender.
fn message_scopes(s: &State, t: &Thread, now_ms: i64, off: OffsetFn) -> Vec<Scope> {
    let mut out = Vec::with_capacity(t.messages.len());
    let mut previous: Option<(&Message, i64)> = None;
    for m in &t.messages {
        let day = clock::local_day(m.created_ms, off);
        let new_day = previous.is_none_or(|(_, d)| d != day);
        // A run is a block of consecutive messages from one sender on one day.
        let run_start = new_day || previous.is_none_or(|(p, _)| p.sender_id != m.sender_id);
        let time = if m.created_ms > 0 { clock::clock(m.created_ms, off) } else { String::new() };

        let mut row = Scope::new()
            .list(
                "day",
                if new_day && m.created_ms > 0 {
                    vec![Scope::new().set("label", clock::date_pill(m.created_ms, now_ms, off).to_uppercase())]
                } else {
                    Vec::new()
                },
            )
            // The first message of the thread has the thread's own padding above it.
            .list("run_gap", one(run_start && previous.is_some() && !new_day));
        let bubble = Scope::new().set("text", m.body()).set("time", time);
        if m.sender_id == s.me {
            row = row.list("in", Vec::new()).list("out", vec![bubble]);
        } else {
            let name = s.member_name(&t.id, &m.sender_id).unwrap_or("Participant");
            let show_sender = t.is_group && run_start;
            let bubble = with_slots(bubble.set("sender", name), "sn", show_sender.then(|| avatar_slot(&m.sender_id)));
            row = row.list("in", vec![bubble]).list("out", Vec::new());
        }
        out.push(row);
        previous = Some((m, day));
    }
    out
}

/// The data the screens bind to, built from the state (pure, so it is unit-tested).
fn build_scope(s: &State, now_ms: i64, off: OffsetFn) -> Scope {
    let handle = match (s.account_username.is_empty(), s.account_server.is_empty()) {
        (false, false) => format!("@{} · {}", s.account_username, s.account_server),
        (false, true) => format!("@{}", s.account_username),
        _ => s.account_server.clone(),
    };
    let mut scope = Scope::new()
        // The list.
        .list("status_line", line(&s.list_status))
        .list("rows", row_scopes(s, now_ms, off))
        // The profile tab.
        .set("account_name", s.account_label.clone())
        .set("account_initials", initials(&s.account_label))
        .set("account_handle", handle)
        .set("account_email", s.account_email.clone());

    if let Some(t) = &s.thread {
        let older = if t.has_more && !t.messages.is_empty() {
            line(if t.loading_older { "Chargement…" } else { "Charger les messages précédents" })
        } else {
            Vec::new()
        };
        scope = scope
            .set("thread_title", t.title.clone())
            .set("thread_initials", initials(&t.title))
            .list("subtitle_line", line(&thread_subtitle(s, t)))
            .list("thread_status", line(&t.status))
            .list("older", older)
            .list("messages", message_scopes(s, t, now_ms, off));
        scope = with_slots(scope, "thread_av", Some(avatar_slot(&t.title)));
    }
    scope
}

/// Publish the app state to the views (`{Bind …}` / `Repeater`). While signing in, the shared sign-in publishes its
/// own data instead.
fn publish() {
    if screen() == Screen::SignIn {
        return;
    }
    let scope = STATE.with(|s| build_scope(&s.borrow(), clock::now_ms(), clock::device_offset));
    set_data(scope);
}

/// The index into [`VIEWS`] the current screen maps to (the shell renders this).
fn view_index() -> usize {
    STATE.with(|s| {
        let s = s.borrow();
        match s.screen {
            Screen::SignIn => SIGNIN_FIRST + kubuno_mobile_signin::view_index(),
            Screen::List => IDX_LIST,
            Screen::Conversation if s.thread.is_some() => IDX_CONVERSATION,
            Screen::Conversation => IDX_LIST,
            Screen::You => IDX_YOU,
        }
    })
}

/// Handle an event of the view on screen. While signing in, the shared sign-in handles it; otherwise this is the
/// app's whole interaction: opening the conversation of the row tapped (`ev.item` is the row of the list's repeater),
/// loading earlier messages, going back, reloading, the two tabs and signing out.
fn on_event(ev: &TapEvent) {
    if screen() == Screen::SignIn {
        kubuno_mobile_signin::handle(ev);
        return;
    }
    match ev.handler.as_str() {
        "open_conversation" => open_conversation(ev.item),
        "back" => close_thread(),
        "load_older" => load_older(),
        "refresh_thread" => reload_thread(),
        "refresh_list" => load_list(),
        "show_list" => show_list(),
        "open_you" => open_you(),
        "sign_out" => sign_out(),
        _ => {}
    }
}

// ── The conversation list ─────────────────────────────────────────────────────────────────────────────────────────

/// Load the conversations (`GET /conversations`): the loading line shows now (only while there is nothing to show yet,
/// so a reload does not blank the list); the real call runs on a worker and posts the rows back.
fn load_list() {
    let Some(api) = api() else { return };
    let gen = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.list_gen = s.list_gen.wrapping_add(1);
        s.list_status = if s.conversations.is_empty() { "Chargement…".into() } else { String::new() };
        s.list_gen
    });
    publish();
    spawn(async move {
        let result = net::list_conversations(&api).await;
        post_ui(move || finish_list(gen, result));
    });
}

fn finish_list(gen: u64, result: Result<Vec<Conversation>, ApiError>) {
    if STATE.with(|s| s.borrow().list_gen) != gen {
        return; // a newer load (or a sign-out) superseded this one
    }
    match result {
        Ok(rows) => STATE.with(|s| {
            let mut s = s.borrow_mut();
            log::info!("KUBUNO: conversations loaded: {}", rows.len());
            s.conversations = rows;
            s.list_status = if visible(&s.conversations).is_empty() { "Aucune discussion pour le moment.".into() } else { String::new() };
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: conversations failed: {e}");
            STATE.with(|s| s.borrow_mut().list_status = "Impossible de charger les discussions. Touchez pour réessayer.".into());
        }
    }
    publish();
}

/// The Discussions tab: show the list (and reload it when it is already on screen).
fn show_list() {
    let already = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let already = s.screen == Screen::List;
        s.screen = Screen::List;
        already
    });
    if already {
        load_list();
    } else {
        publish();
    }
}

fn open_you() {
    STATE.with(|s| s.borrow_mut().screen = Screen::You);
    publish();
}

// ── Reading a conversation ────────────────────────────────────────────────────────────────────────────────────────

/// A list row was tapped: open that conversation and fetch its members and its newest page of messages.
fn open_conversation(item: Option<usize>) {
    let conv: Option<Conversation> =
        STATE.with(|s| item.and_then(|i| visible(&s.borrow().conversations).get(i).map(|c| (*c).clone())));
    let Some(conv) = conv else { return };
    log::info!("KUBUNO: conversation opened: {}", conv.title);
    let gen = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread_gen = s.thread_gen.wrapping_add(1);
        s.thread = Some(Thread {
            id: conv.id.clone(),
            title: conv.title.clone(),
            is_group: conv.is_group,
            member_count: conv.member_count,
            messages: Vec::new(),
            status: "Chargement…".into(),
            has_more: false,
            loading_older: false,
        });
        s.screen = Screen::Conversation;
        s.thread_gen
    });
    publish();
    fetch_thread(conv.id, gen);
}

/// Fetch the open thread: its members (they name the senders of a group) and its newest page of messages, two calls
/// that answer independently.
fn fetch_thread(id: String, gen: u64) {
    let Some(api) = api() else { return };
    let (members_api, members_id) = (api.clone(), id.clone());
    spawn(async move {
        let result = net::conversation_members(&members_api, &members_id).await;
        post_ui(move || finish_members(gen, members_id, result));
    });
    spawn(async move {
        let result = net::list_messages(&api, &id, None).await;
        post_ui(move || finish_messages(gen, result));
    });
}

fn finish_members(gen: u64, id: String, result: Result<Vec<Member>, ApiError>) {
    if STATE.with(|s| s.borrow().thread_gen) != gen {
        return; // the thread was closed or reopened meanwhile
    }
    match result {
        Ok(members) => STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.members.len() >= NAMES_MAX && !s.members.contains_key(&id) {
                s.members.clear();
            }
            s.members.insert(id, members);
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        // The names are a nicety: the messages show without them.
        Err(e) => log::warn!("KUBUNO: members failed: {e}"),
    }
    publish();
}

fn finish_messages(gen: u64, result: Result<net::MessagePage, ApiError>) {
    if STATE.with(|s| s.borrow().thread_gen) != gen {
        return;
    }
    match result {
        Ok(page) => STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(t) = s.thread.as_mut() {
                log::info!("KUBUNO: messages loaded: {}", page.messages.len());
                t.status = if page.messages.is_empty() { "Aucun message pour le moment.".into() } else { String::new() };
                t.has_more = page.full;
                t.messages = page.messages;
            }
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: messages failed: {e}");
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut() {
                    t.status = "Impossible de charger les messages. Touchez pour réessayer.".into();
                }
            });
        }
    }
    publish();
}

/// Reload the open thread (a tap on its status line).
fn reload_thread() {
    let Some(id) = STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.id.clone())) else { return };
    let gen = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread_gen = s.thread_gen.wrapping_add(1);
        if let Some(t) = s.thread.as_mut() {
            t.messages.clear();
            t.status = "Chargement…".into();
            t.has_more = false;
            t.loading_older = false;
        }
        s.thread_gen
    });
    publish();
    fetch_thread(id, gen);
}

/// Load the page of messages before the oldest one held (`before` = its id) and put it in front.
fn load_older() {
    let Some(api) = api() else { return };
    let request = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let gen = s.thread_gen;
        let t = s.thread.as_mut()?;
        if !t.has_more || t.loading_older {
            return None;
        }
        let before = t.messages.first()?.id.clone();
        t.loading_older = true;
        Some((t.id.clone(), before, gen))
    });
    let Some((id, before, gen)) = request else { return };
    publish();
    spawn(async move {
        let result = net::list_messages(&api, &id, Some(&before)).await;
        post_ui(move || finish_older(gen, result));
    });
}

/// Put an older page in front of the messages held, dropping any it shares with them (a message can land while a page
/// is in flight, and the module's pages may overlap by one).
fn merge_older(held: &mut Vec<Message>, mut older: Vec<Message>) {
    older.retain(|m| !held.iter().any(|h| h.id == m.id));
    older.append(held);
    *held = older;
}

fn finish_older(gen: u64, result: Result<net::MessagePage, ApiError>) {
    if STATE.with(|s| s.borrow().thread_gen) != gen {
        return;
    }
    match result {
        Ok(page) => STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                t.loading_older = false;
                t.has_more = page.full;
                merge_older(&mut t.messages, page.messages);
            }
        }),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: older messages failed: {e}");
            // Keep the button: a tap tries again.
            STATE.with(|s| {
                if let Some(t) = s.borrow_mut().thread.as_mut() {
                    t.loading_older = false;
                }
            });
        }
    }
    publish();
}

/// Back from the thread to the list; whatever is still on its way for the thread is dropped.
fn close_thread() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread_gen = s.thread_gen.wrapping_add(1);
        s.thread = None;
        s.screen = Screen::List;
    });
    publish();
}

// ── Account ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Show the shared sign-in screens; the session comes back to [`signed_in`]. Whatever the previous account had on
/// screen is dropped.
fn begin_sign_in() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.session = None;
        s.screen = Screen::SignIn;
        s.me.clear();
        s.conversations.clear();
        s.list_status.clear();
        s.list_gen = s.list_gen.wrapping_add(1);
        s.thread = None;
        s.thread_gen = s.thread_gen.wrapping_add(1);
        s.members.clear();
    });
    kubuno_mobile_signin::start("Kubuno Chat", signed_in);
}

/// A session is open (just signed in, or restored at launch): show the conversation list and load it.
fn signed_in(session: Session) {
    log::info!("KUBUNO: Chat session for {} on {}", session.account.label, session.account.server);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.me = session.account.user_id.clone();
        s.account_label = session.account.label.clone();
        s.account_server = session.account.server.split_once("://").map_or(session.account.server.clone(), |(_, h)| h.into());
        s.account_email.clear();
        s.account_username.clear();
        s.session = Some(session);
        s.screen = Screen::List;
        s.conversations.clear();
        s.thread = None;
    });
    load_list();
    refresh_profile();
}

/// Fetch the user's profile through the session (`GET /api/v1/me`, refreshing the access token when needed): it keeps
/// the account name current and proves the session works. An expired session sends the user back to sign in.
fn refresh_profile() {
    let Some(session) = STATE.with(|s| s.borrow().session.clone()) else { return };
    spawn(async move {
        let result = session.me().await;
        post_ui(move || match result {
            Ok(user) => {
                log::info!("KUBUNO: profile OK ({})", user.label());
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.account_label = user.label();
                    s.account_email = user.email.clone().unwrap_or_default();
                    s.account_username = user.username.clone().unwrap_or_default();
                });
                publish();
            }
            Err(e) if e.is_session_expired() => {
                log::warn!("KUBUNO: the session has expired: sign in again");
                begin_sign_in();
            }
            // Offline or a server hiccup: the session stays, the last known name too.
            Err(e) => log::warn!("KUBUNO: profile not refreshed: {e}"),
        });
    });
}

/// Sign out: close the server session (best effort), forget the account here, back to the sign-in screens.
fn sign_out() {
    let Some(session) = STATE.with(|s| s.borrow_mut().session.take()) else { return begin_sign_in() };
    spawn(async move {
        let result = session.sign_out(platform_store()).await;
        post_ui(move || {
            if let Err(e) = result {
                log::warn!("KUBUNO: sign-out: {e}");
            }
            log::info!("KUBUNO: signed out");
            begin_sign_in();
        });
    });
}

/// Reopen the last session (or start the sign-in). The shell calls it once, on its UI thread, after installing the OS
/// secret store and before the first frame (through [`APP`]); a tool rendering the views off-device calls it first
/// too.
pub fn setup() {
    match Session::restore_last(platform_store()) {
        Ok(Some(session)) => signed_in(session),
        Ok(None) => begin_sign_in(),
        Err(e) => {
            log::error!("KUBUNO: cannot restore the session: {e}");
            begin_sign_in();
        }
    }
}

/// The Kubuno Chat app, as the shells run it: its screens, the setup, and the navigation wiring (the shell asks
/// [`view_index`] which screen to show and hands events to [`on_event`]).
pub const APP: App =
    App { id: "chat", label: "Kubuno Chat", views: VIEWS, setup, on_event: Some(on_event), view_index: Some(view_index) };

#[cfg(test)]
mod tests {
    use super::*;
    use kubuno_mobile_render::render_view;
    use net::{Content, LastMessage};

    /// A fixed zone: Paris in winter.
    fn cet(_: i64) -> i32 {
        3600
    }
    fn utc(_: i64) -> i32 {
        0
    }
    fn at(stamp: &str) -> i64 {
        clock::parse_rfc3339_ms(stamp).expect("stamp")
    }
    /// Monday 2026-10-19, 12:00 UTC.
    fn now() -> i64 {
        at("2026-10-19T12:00:00Z")
    }

    /// Reset the state between tests (they share the one thread-local).
    fn reset() {
        STATE.with(|s| *s.borrow_mut() = State::new());
    }

    fn conv(id: &str, title: &str, activity: &str) -> Conversation {
        Conversation {
            id: id.into(),
            title: title.into(),
            is_group: false,
            member_count: 2,
            unread_count: 0,
            is_unread: false,
            is_pinned: false,
            is_archived: false,
            last: Some(LastMessage { sender_id: "u2".into(), summary: format!("dernier message de {title}") }),
            activity_ms: at(activity),
        }
    }

    fn msg(id: &str, sender: &str, stamp: &str, text: &str) -> Message {
        Message {
            id: id.into(),
            sender_id: sender.into(),
            created_ms: at(stamp),
            deleted: false,
            content: Content { text: Some(text.into()), ..Content::default() },
        }
    }

    fn thread(id: &str, title: &str, is_group: bool, messages: Vec<Message>) -> Thread {
        Thread {
            id: id.into(),
            title: title.into(),
            is_group,
            member_count: 3,
            messages,
            status: String::new(),
            has_more: false,
            loading_older: false,
        }
    }

    /// A signed-in state (without a real session) on the list screen with `rows` loaded.
    fn listing(rows: Vec<Conversation>) {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::List;
            s.me = "me".into();
            s.account_label = "Zoe Android".into();
            s.conversations = rows;
        });
    }

    fn scope() -> Scope {
        STATE.with(|s| build_scope(&s.borrow(), now(), utc))
    }

    fn texts(items: &[Scope], key: &str) -> Vec<String> {
        items.iter().map(|i| i.text(key).unwrap_or_default().to_string()).collect()
    }

    #[test]
    fn every_screen_renders() {
        for src in VIEWS {
            assert!(render_view(src, 1080, 2340, None, None).is_some());
        }
    }

    #[test]
    fn the_screen_indexes_point_at_their_views() {
        assert_eq!(VIEWS[IDX_LIST], CONVERSATIONLIST);
        assert_eq!(VIEWS[IDX_CONVERSATION], CONVERSATION);
        assert_eq!(VIEWS[IDX_YOU], YOU);
        assert_eq!(VIEWS[SIGNIN_FIRST], kubuno_mobile_signin::SERVER);
        assert_eq!(VIEWS.len(), SIGNIN_FIRST + 3);
    }

    #[test]
    fn a_launch_without_an_account_opens_the_sign_in() {
        reset();
        assert_eq!(screen(), Screen::SignIn);
        assert_eq!(view_index(), SIGNIN_FIRST, "the server screen of the shared sign-in");
    }

    #[test]
    fn avatars_follow_the_renderers_initials_and_colours() {
        assert_eq!(initials("Alice Nguyen"), "AN");
        assert_eq!(initials("Équipe Design"), "ÉD");
        assert_eq!(initials("zzandroid2"), "Z");
        assert_eq!(initials("marc@kubuno.com"), "MK");
        assert_eq!(initials("   "), "?");
        // The renderer's hash: h = h * 31 + byte over the name, modulo its eight colours.
        let by_hand = "Alice".bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b))) as usize % 8;
        assert_eq!(avatar_slot("Alice"), by_hand);
        assert!((0..50).all(|i| avatar_slot(&format!("name{i}")) < AVATAR_SLOTS));
    }

    #[test]
    fn exactly_one_colour_variant_is_published() {
        let s = with_slots(Scope::new(), "av", Some(3));
        let shown: Vec<usize> = (0..AVATAR_SLOTS).filter(|i| !s.items(&format!("av{i}")).expect("list").is_empty()).collect();
        assert_eq!(shown, [3]);
        let none = with_slots(Scope::new(), "sn", None);
        assert!((0..AVATAR_SLOTS).all(|i| none.items(&format!("sn{i}")).expect("list").is_empty()));
    }

    #[test]
    fn the_list_hides_archived_pins_first_then_the_most_recent() {
        let mut archived = conv("a", "Archivée", "2026-10-19T11:00:00Z");
        archived.is_archived = true;
        let mut pinned = conv("p", "Épinglée", "2026-10-01T08:00:00Z");
        pinned.is_pinned = true;
        listing(vec![
            conv("old", "Ancienne", "2026-10-10T08:00:00Z"),
            archived,
            conv("new", "Récente", "2026-10-19T09:42:00Z"),
            pinned,
        ]);
        let rows = scope();
        let rows = rows.items("rows").expect("rows");
        assert_eq!(texts(rows, "title"), ["Épinglée", "Récente", "Ancienne"]);
        assert_eq!(texts(rows, "time"), ["01/10/2026", "09:42", "10/10/2026"]);
    }

    #[test]
    fn a_row_shows_its_preview_time_unread_state_and_badge() {
        let mut unread = conv("c1", "Alice Nguyen", "2026-10-19T09:42:00Z");
        unread.unread_count = 3;
        unread.is_unread = true;
        let read = conv("c2", "Léa Rousseau", "2026-10-18T20:00:00Z");
        let mut mine = conv("c3", "Thomas Petit", "2026-10-17T10:00:00Z");
        mine.last = Some(LastMessage { sender_id: "me".into(), summary: "parfait, je m'en occupe".into() });
        listing(vec![unread, read, mine]);
        let scope = scope();
        let rows = scope.items("rows").expect("rows");
        assert_eq!(rows.len(), 3);

        let alice = &rows[0];
        assert_eq!(alice.text("title"), Some("Alice Nguyen"));
        assert_eq!(alice.text("preview"), Some("dernier message de Alice Nguyen"));
        assert_eq!(alice.text("time"), Some("09:42"));
        assert_eq!(alice.text("initials"), Some("AN"));
        assert_eq!(alice.text("count"), Some("3"));
        assert_eq!(alice.items("title_unread").map(<[_]>::len), Some(1));
        assert_eq!(alice.items("title_read").map(<[_]>::len), Some(0));
        assert_eq!(alice.items("time_unread").map(<[_]>::len), Some(1));
        assert_eq!(alice.items("badge").map(<[_]>::len), Some(1));
        let colours = (0..AVATAR_SLOTS).filter(|i| alice.items(&format!("av{i}")).is_some_and(|l| !l.is_empty())).count();
        assert_eq!(colours, 1, "one avatar colour");

        let lea = &rows[1];
        assert_eq!(lea.text("time"), Some("Hier"));
        assert_eq!(lea.items("title_unread").map(<[_]>::len), Some(0));
        assert_eq!(lea.items("title_read").map(<[_]>::len), Some(1));
        assert_eq!(lea.items("badge").map(<[_]>::len), Some(0), "no badge when nothing is unread");

        let thomas = &rows[2];
        assert_eq!(thomas.text("preview"), Some("Vous : parfait, je m'en occupe"), "one's own last message is led by Vous");
        assert_eq!(thomas.text("time"), Some("sam."));
    }

    #[test]
    fn a_conversation_marked_unread_by_hand_is_bold_without_a_badge() {
        let mut c = conv("c1", "Alice", "2026-10-19T09:42:00Z");
        c.is_unread = true;
        listing(vec![c]);
        let scope = scope();
        let row = &scope.items("rows").expect("rows")[0];
        assert_eq!(row.items("title_unread").map(<[_]>::len), Some(1));
        assert_eq!(row.items("badge").map(<[_]>::len), Some(0));
    }

    #[test]
    fn the_unread_badge_caps_at_ninety_nine() {
        assert_eq!(badge_text(1), "1");
        assert_eq!(badge_text(99), "99");
        assert_eq!(badge_text(100), "99+");
    }

    #[test]
    fn a_group_row_names_the_speaker_once_the_members_are_known() {
        let mut g = conv("g1", "Équipe Design", "2026-10-19T08:15:00Z");
        g.is_group = true;
        g.last = Some(LastMessage { sender_id: "u7".into(), summary: "j'ai poussé la nouvelle maquette".into() });
        listing(vec![g]);
        let before = scope();
        assert_eq!(before.items("rows").expect("rows")[0].text("preview"), Some("j'ai poussé la nouvelle maquette"));
        STATE.with(|s| {
            s.borrow_mut().members.insert("g1".into(), vec![Member { user_id: "u7".into(), name: "Marc".into() }]);
        });
        let after = scope();
        assert_eq!(after.items("rows").expect("rows")[0].text("preview"), Some("Marc : j'ai poussé la nouvelle maquette"));
    }

    #[test]
    fn the_list_status_line_is_there_only_when_there_is_something_to_say() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        assert_eq!(scope().items("status_line").map(<[_]>::len), Some(0));
        STATE.with(|s| s.borrow_mut().list_status = "Chargement…".into());
        let scope = scope();
        assert_eq!(texts(scope.items("status_line").expect("status"), "text"), ["Chargement…"]);
    }

    #[test]
    fn a_loaded_list_replaces_the_rows_and_an_empty_one_says_so() {
        listing(Vec::new());
        STATE.with(|s| s.borrow_mut().list_gen = 3);
        finish_list(2, Ok(vec![conv("c1", "Stale", "2026-10-19T09:42:00Z")]));
        assert!(STATE.with(|s| s.borrow().conversations.is_empty()), "a stale answer changes nothing");
        finish_list(3, Ok(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]));
        assert_eq!(STATE.with(|s| s.borrow().conversations.len()), 1);
        assert_eq!(STATE.with(|s| s.borrow().list_status.clone()), "");
        finish_list(3, Ok(Vec::new()));
        assert_eq!(STATE.with(|s| s.borrow().list_status.clone()), "Aucune discussion pour le moment.");
        // Only archived conversations: the list is empty too.
        let mut archived = conv("c2", "Archivée", "2026-10-19T09:42:00Z");
        archived.is_archived = true;
        finish_list(3, Ok(vec![archived]));
        assert_eq!(STATE.with(|s| s.borrow().list_status.clone()), "Aucune discussion pour le moment.");
    }

    #[test]
    fn a_failed_list_load_keeps_the_rows_and_does_not_sign_out() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        finish_list(0, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert!(STATE.with(|s| s.borrow().list_status.clone()).starts_with("Impossible de charger"));
        assert_eq!(STATE.with(|s| s.borrow().conversations.len()), 1, "the rows already there stay");
        assert_eq!(screen(), Screen::List);
    }

    #[test]
    fn tapping_a_row_opens_that_conversation_by_its_sorted_index() {
        let mut pinned = conv("p", "Épinglée", "2026-10-01T08:00:00Z");
        pinned.is_pinned = true;
        listing(vec![conv("new", "Récente", "2026-10-19T09:42:00Z"), pinned]);
        // Sorted: Épinglée (0), Récente (1). The server sent Récente first, but the row index follows the screen.
        open_conversation(Some(1)); // no session: the fetch bails, but the navigation is recorded
        assert_eq!(screen(), Screen::Conversation);
        assert_eq!(view_index(), IDX_CONVERSATION);
        let (id, title, status) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.id.clone(), t.title.clone(), t.status.clone())
        });
        assert_eq!((id.as_str(), title.as_str(), status.as_str()), ("new", "Récente", "Chargement…"));
        let scope = scope();
        assert_eq!(scope.text("thread_title"), Some("Récente"));
        assert_eq!(texts(scope.items("thread_status").expect("status"), "text"), ["Chargement…"]);
    }

    #[test]
    fn a_tap_outside_the_rows_does_nothing() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(None);
        open_conversation(Some(5));
        assert_eq!(screen(), Screen::List);
        assert!(STATE.with(|s| s.borrow().thread.is_none()));
    }

    #[test]
    fn back_returns_to_the_list_and_drops_the_thread() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        close_thread();
        assert_eq!(screen(), Screen::List);
        assert_eq!(view_index(), IDX_LIST);
        assert!(STATE.with(|s| s.borrow().thread.is_none()));
        // The answer of the closed thread arrives late: ignored.
        finish_messages(gen, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "x")], full: false }));
        assert!(STATE.with(|s| s.borrow().thread.is_none()));
    }

    #[test]
    fn a_thread_shows_its_messages_oldest_first_with_the_day_separator() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::Conversation;
            s.me = "me".into();
            s.thread = Some(thread(
                "c1",
                "Alice Nguyen",
                false,
                vec![
                    msg("m1", "u2", "2026-10-18T20:00:00Z", "Salut !"),
                    msg("m2", "me", "2026-10-19T09:30:00Z", "Oui bien sûr, 9h ça te va ?"),
                    msg("m3", "me", "2026-10-19T09:31:00Z", "Super"),
                    msg("m4", "u2", "2026-10-19T09:42:00Z", "D'accord"),
                ],
            ));
        });
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        assert_eq!(rows.len(), 4);

        // Day separators open each day; the first row has no extra gap above it.
        assert_eq!(texts(rows[0].items("day").expect("day"), "label"), ["HIER"]);
        assert_eq!(rows[0].items("run_gap").map(<[_]>::len), Some(0));
        assert_eq!(texts(rows[1].items("day").expect("day"), "label"), ["AUJOURD'HUI"]);
        assert_eq!(rows[2].items("day").map(<[_]>::len), Some(0), "same day: no separator");
        assert_eq!(rows[3].items("day").map(<[_]>::len), Some(0));

        // Incoming on the left (sender "u2"), outgoing on the right (sender "me").
        let incoming = rows[0].items("in").expect("in");
        assert_eq!((incoming.len(), rows[0].items("out").map(<[_]>::len)), (1, Some(0)));
        assert_eq!(incoming[0].text("text"), Some("Salut !"));
        assert_eq!(incoming[0].text("time"), Some("20:00"));
        let outgoing = rows[1].items("out").expect("out");
        assert_eq!((outgoing.len(), rows[1].items("in").map(<[_]>::len)), (1, Some(0)));
        assert_eq!(outgoing[0].text("text"), Some("Oui bien sûr, 9h ça te va ?"));
        assert_eq!(outgoing[0].text("time"), Some("09:30"));

        // The sender changes at m4 (and not between m2 and m3): extra space there only.
        assert_eq!(rows[2].items("run_gap").map(<[_]>::len), Some(0));
        assert_eq!(rows[3].items("run_gap").map(<[_]>::len), Some(1));

        // A direct thread never names its sender.
        let names_shown = (0..AVATAR_SLOTS).filter(|i| incoming[0].items(&format!("sn{i}")).is_some_and(|l| !l.is_empty())).count();
        assert_eq!(names_shown, 0);
    }

    #[test]
    fn message_times_follow_the_device_zone() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.thread = Some(thread("c1", "Alice", false, vec![msg("m1", "u2", "2026-10-19T23:30:00Z", "tard")]));
        });
        let in_paris = STATE.with(|s| build_scope(&s.borrow(), now(), cet));
        let row = &in_paris.items("messages").expect("messages")[0];
        assert_eq!(row.items("in").expect("in")[0].text("time"), Some("00:30"));
        assert_eq!(texts(row.items("day").expect("day"), "label"), ["20 OCTOBRE 2026"], "the next local day");
    }

    #[test]
    fn a_group_names_the_sender_of_each_run_in_their_colour() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.members.insert(
                "g1".into(),
                vec![Member { user_id: "u7".into(), name: "Marc".into() }, Member { user_id: "u8".into(), name: "Léa".into() }],
            );
            s.thread = Some(thread(
                "g1",
                "Équipe Design",
                true,
                vec![
                    msg("m1", "u7", "2026-10-19T09:00:00Z", "Bonjour"),
                    msg("m2", "u7", "2026-10-19T09:01:00Z", "Vous avez vu ?"),
                    msg("m3", "u8", "2026-10-19T09:02:00Z", "Oui"),
                    msg("m4", "u9", "2026-10-19T09:03:00Z", "Moi non"),
                ],
            ));
        });
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        let sender_of = |i: usize| -> Option<(String, usize)> {
            let bubble = &rows[i].items("in")?[0];
            let slot = (0..AVATAR_SLOTS).find(|k| bubble.items(&format!("sn{k}")).is_some_and(|l| !l.is_empty()))?;
            Some((bubble.text("sender")?.to_string(), slot))
        };
        let (name, slot) = sender_of(0).expect("the first message of a run names its sender");
        assert_eq!((name.as_str(), slot), ("Marc", avatar_slot("u7")));
        assert!(sender_of(1).is_none(), "the second message of the same run does not repeat the name");
        assert_eq!(sender_of(2).map(|s| s.0).as_deref(), Some("Léa"));
        assert_eq!(sender_of(3).map(|s| s.0).as_deref(), Some("Participant"), "a sender whose name is unknown");
        // The sender's text is still published on the bubble that does not show it (the view only reveals the colour variant).
        assert_eq!(rows[1].items("in").expect("in")[0].text("sender"), Some("Marc"));
    }

    #[test]
    fn the_group_header_lists_the_members_then_how_many_there_are() {
        reset();
        STATE.with(|s| s.borrow_mut().thread = Some(thread("g1", "Équipe", true, Vec::new())));
        assert_eq!(texts(scope().items("subtitle_line").expect("line"), "text"), ["3 participants"]);
        STATE.with(|s| {
            s.borrow_mut().members.insert(
                "g1".into(),
                vec![Member { user_id: "a".into(), name: "Alice".into() }, Member { user_id: "b".into(), name: "Marc".into() }],
            );
        });
        assert_eq!(texts(scope().items("subtitle_line").expect("line"), "text"), ["Alice, Marc"]);
        // A direct conversation has no subtitle.
        STATE.with(|s| s.borrow_mut().thread = Some(thread("c1", "Alice", false, Vec::new())));
        assert_eq!(scope().items("subtitle_line").map(<[_]>::len), Some(0));
        // A very long member list is cut.
        let many: Vec<Member> = (0..40).map(|i| Member { user_id: format!("u{i}"), name: format!("Participante {i}") }).collect();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.members.insert("g1".into(), many);
            s.thread = Some(thread("g1", "Équipe", true, Vec::new()));
        });
        let scope = scope();
        assert_eq!(scope.items("subtitle_line").expect("line")[0].text("text").map(|t| t.chars().count()), Some(SUBTITLE_MAX));
    }

    #[test]
    fn deleted_and_empty_messages_say_so() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            let mut deleted = msg("m1", "u2", "2026-10-19T09:00:00Z", "ignored");
            deleted.deleted = true;
            deleted.content = Content::default();
            let mut empty = msg("m2", "u2", "2026-10-19T09:01:00Z", "");
            empty.content = Content::default();
            s.thread = Some(thread("c1", "Alice", false, vec![deleted, empty]));
        });
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        assert_eq!(rows[0].items("in").expect("in")[0].text("text"), Some("Ce message a été supprimé"));
        assert_eq!(rows[1].items("in").expect("in")[0].text("text"), Some("Message non pris en charge"));
    }

    #[test]
    fn messages_load_into_the_open_thread_and_a_stale_answer_is_ignored() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        finish_messages(gen.wrapping_sub(1), Ok(net::MessagePage { messages: vec![msg("x", "u2", "2026-10-19T09:30:00Z", "stale")], full: false }));
        assert!(STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| t.messages.is_empty())), "a stale answer changes nothing");

        let page = net::MessagePage {
            messages: vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "a"), msg("m2", "me", "2026-10-19T09:31:00Z", "b")],
            full: true,
        };
        finish_messages(gen, Ok(page));
        let (count, has_more, status) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.messages.len(), t.has_more, t.status.clone())
        });
        assert_eq!((count, has_more, status.as_str()), (2, true, ""));
        // A full page offers the earlier messages.
        let scope = scope();
        assert_eq!(texts(scope.items("older").expect("older"), "text"), ["Charger les messages précédents"]);
    }

    #[test]
    fn an_empty_thread_says_so_and_a_failed_load_offers_to_retry() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        finish_messages(gen, Ok(net::MessagePage::default()));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).as_deref(), Some("Aucun message pour le moment."));
        assert_eq!(scope().items("older").map(<[_]>::len), Some(0), "nothing older than nothing");

        finish_messages(gen, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).is_some_and(|s| s.starts_with("Impossible de charger")));
        assert_eq!(screen(), Screen::Conversation, "an offline error does not sign the user out");
    }

    #[test]
    fn an_older_page_goes_in_front_without_duplicates() {
        let held = vec![msg("m3", "u2", "2026-10-19T09:30:00Z", "c"), msg("m4", "me", "2026-10-19T09:31:00Z", "d")];
        let mut messages = held.clone();
        // The older page overlaps by one message (m3 landed while the page was in flight).
        merge_older(&mut messages, vec![msg("m1", "u2", "2026-10-19T09:10:00Z", "a"), msg("m2", "u2", "2026-10-19T09:20:00Z", "b"), held[0].clone()]);
        assert_eq!(messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m2", "m3", "m4"]);
    }

    #[test]
    fn loading_older_messages_uses_the_oldest_held_and_ignores_a_stale_answer() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::Conversation;
            let mut t = thread("c1", "Alice", false, vec![msg("m5", "u2", "2026-10-19T09:30:00Z", "e")]);
            t.has_more = true;
            s.thread = Some(t);
            s.thread_gen = 4;
        });
        // Without a session the request is not sent (and the flag is not left set).
        load_older();
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.loading_older)), Some(false));

        // Simulate the in-flight state, then both answers.
        STATE.with(|s| s.borrow_mut().thread.as_mut().expect("thread").loading_older = true);
        assert_eq!(texts(scope().items("older").expect("older"), "text"), ["Chargement…"]);
        finish_older(3, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "a")], full: true }));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.messages.len())), Some(1), "a stale answer changes nothing");
        finish_older(4, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "a")], full: false }));
        let (ids, has_more, loading) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), t.has_more, t.loading_older)
        });
        assert_eq!((ids, has_more, loading), (vec!["m1".to_string(), "m5".to_string()], false, false));
        assert_eq!(scope().items("older").map(<[_]>::len), Some(0), "no more to load");

        // A failed older page keeps the button and clears the spinner.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let t = s.thread.as_mut().expect("thread");
            t.has_more = true;
            t.loading_older = true;
        });
        finish_older(4, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| (t.loading_older, t.has_more))), Some((false, true)));
    }

    #[test]
    fn reloading_a_thread_clears_it_and_bumps_the_generation() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        finish_messages(gen, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        reload_thread();
        assert!(STATE.with(|s| s.borrow().thread_gen) != gen, "the failed load's late answers are now stale");
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).as_deref(), Some("Chargement…"));
    }

    #[test]
    fn the_member_cache_is_capped() {
        reset();
        STATE.with(|s| s.borrow_mut().thread_gen = 1);
        for i in 0..=NAMES_MAX {
            finish_members(1, format!("c{i}"), Ok(vec![Member { user_id: "u".into(), name: "N".into() }]));
        }
        assert!(STATE.with(|s| s.borrow().members.len()) <= NAMES_MAX);
        assert!(STATE.with(|s| s.borrow().members.contains_key(&format!("c{NAMES_MAX}"))), "the newest is kept");
    }

    #[test]
    fn the_tabs_switch_between_the_list_and_the_profile() {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        on_event(&TapEvent { name: Some("tab_you".into()), handler: "open_you".into(), x: 0.0, y: 0.0, text: None, key: None, item: None });
        assert_eq!(screen(), Screen::You);
        assert_eq!(view_index(), IDX_YOU);
        on_event(&TapEvent { name: Some("tab_chats".into()), handler: "show_list".into(), x: 0.0, y: 0.0, text: None, key: None, item: None });
        assert_eq!(screen(), Screen::List);
        assert_eq!(view_index(), IDX_LIST);
    }

    #[test]
    fn the_profile_tab_shows_the_account() {
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.account_label = "Zoe Android".into();
            s.account_email = "zzandroid2@kubuno.local".into();
            s.account_username = "zzandroid2".into();
            s.account_server = "dev.kubuno.com".into();
        });
        let scope = scope();
        assert_eq!(scope.text("account_name"), Some("Zoe Android"));
        assert_eq!(scope.text("account_initials"), Some("ZA"));
        assert_eq!(scope.text("account_handle"), Some("@zzandroid2 · dev.kubuno.com"));
        assert_eq!(scope.text("account_email"), Some("zzandroid2@kubuno.local"));
        STATE.with(|s| s.borrow_mut().account_username.clear());
        assert_eq!(self::scope().text("account_handle"), Some("dev.kubuno.com"));
    }

    /// Render the wired screens with sample data to PNG files, to look at the layout without a device:
    /// `KUBUNO_FONT=<font.ttf> KUBUNO_OUT=<dir> cargo test -p kubuno-chat-mobile-common -- --ignored render_wired`.
    #[test]
    #[ignore = "writes PNG files; needs KUBUNO_FONT and KUBUNO_OUT"]
    fn render_wired_screens_to_png() {
        use kubuno_mobile_render::FontHandle;
        let (Ok(font_path), Ok(out)) = (std::env::var("KUBUNO_FONT"), std::env::var("KUBUNO_OUT")) else { return };
        let mut font = FontHandle::from_bytes(std::fs::read(&font_path).expect("read font"));
        if let Ok(bold) = std::fs::read(font_bold_path(&font_path)) {
            font = font.with_bold(bold);
        }
        std::fs::create_dir_all(&out).expect("create out dir");
        let shot = |name: &str, view: &str| {
            let data = STATE.with(|s| build_scope(&s.borrow(), now(), cet));
            set_data(data);
            let pm = render_view(view, 1080, 2340, Some(&font), None).expect("render");
            pm.save_png(std::path::Path::new(&out).join(format!("{name}.png"))).expect("save png");
        };

        // The list.
        let mut unread = conv("c1", "Alice Nguyen", "2026-10-19T09:42:00Z");
        unread.unread_count = 3;
        unread.last = Some(LastMessage { sender_id: "u2".into(), summary: "D'accord, on se voit demain à 9h devant le café de la gare".into() });
        let mut group = conv("g1", "Équipe Design", "2026-10-19T08:15:00Z");
        group.is_group = true;
        group.last = Some(LastMessage { sender_id: "u7".into(), summary: "j'ai poussé la nouvelle maquette".into() });
        let mut pinned = conv("p1", "Famille", "2026-10-02T08:15:00Z");
        pinned.is_pinned = true;
        pinned.unread_count = 120;
        let mut mine = conv("c3", "Thomas Petit", "2026-10-17T10:00:00Z");
        mine.last = Some(LastMessage { sender_id: "me".into(), summary: "parfait, je m'en occupe".into() });
        listing(vec![unread, group, pinned, mine, conv("c5", "Léa Rousseau", "2026-10-18T20:00:00Z")]);
        STATE.with(|s| {
            s.borrow_mut().members.insert("g1".into(), vec![Member { user_id: "u7".into(), name: "Marc".into() }]);
        });
        shot("list", CONVERSATIONLIST);

        // A direct thread.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::Conversation;
            let mut t = thread(
                "c1",
                "Alice Nguyen",
                false,
                vec![
                    msg("m1", "u2", "2026-10-18T20:00:00Z", "Salut ! Tu es dispo pour un point demain matin ?"),
                    msg("m2", "me", "2026-10-19T09:30:00Z", "Oui bien sûr, 9h ça te va ?"),
                    msg("m3", "u2", "2026-10-19T09:31:00Z", "Parfait"),
                    msg("m4", "me", "2026-10-19T09:32:00Z", "Super, à demain alors !"),
                    msg("m5", "u2", "2026-10-19T09:42:00Z", "D'accord, on se voit demain à 9h devant le café de la gare, celui avec la grande terrasse et les parasols bleus."),
                    msg("m6", "me", "2026-10-19T09:43:00Z", "Je prends un café pour toi aussi, tu le veux comment ? Et pour les croissants, on en prend combien ?"),
                ],
            );
            t.has_more = true;
            s.thread = Some(t);
        });
        shot("thread", CONVERSATION);

        // A group thread.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.members.insert("g1".into(), vec![Member { user_id: "u7".into(), name: "Marc".into() }, Member { user_id: "u8".into(), name: "Léa Rousseau".into() }]);
            s.thread = Some(thread(
                "g1",
                "Équipe Design",
                true,
                vec![
                    msg("m1", "u7", "2026-10-19T09:00:00Z", "Bonjour tout le monde"),
                    msg("m2", "u7", "2026-10-19T09:01:00Z", "J'ai poussé la nouvelle maquette, dites-moi ce que vous en pensez."),
                    msg("m3", "u8", "2026-10-19T09:05:00Z", "Super !"),
                    msg("m4", "me", "2026-10-19T09:06:00Z", "Je regarde ça"),
                ],
            ));
        });
        shot("group", CONVERSATION);

        // An empty and a loading thread.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let mut t = thread("c9", "Nouvelle discussion", false, Vec::new());
            t.status = "Aucun message pour le moment.".into();
            s.thread = Some(t);
        });
        shot("thread-empty", CONVERSATION);

        // The profile.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.account_email = "zzandroid2@kubuno.local".into();
            s.account_username = "zzandroid2".into();
            s.account_server = "dev.kubuno.com".into();
        });
        shot("you", YOU);
    }

    /// `arial.ttf` -> `arialbd.ttf` (Windows), `X-Regular.ttf` -> `X-Bold.ttf`: the bold sibling of a preview font.
    fn font_bold_path(regular: &str) -> String {
        let path = std::path::Path::new(regular);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let candidates = [format!("{stem}bd.ttf"), format!("{stem}-Bold.ttf"), format!("{stem} Bold.ttf")];
        candidates.iter().map(|c| path.with_file_name(c)).find(|p| p.exists()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }
}
