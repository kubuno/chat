//! Kubuno Chat for mobile - the app, portable (no OS, no window system).
//!
//! The app is a set of `.kbview` screens (`views/`, edited in Visual Studio like every Kubuno view) rendered by the
//! shared Kubuno mobile renderer (`kubuno-mobile-render`, core repository). The account comes from the core: the
//! shared sign-in screens (`kubuno-mobile-signin`) and the session (`kubuno-mobile-account`). The Android and iOS
//! entry points (`../android`, `../ios`) hand [`APP`] to the shell of their OS.
//!
//! This module is the view-model: it holds the app state on the UI thread, runs the real Chat server calls off it
//! ([`net`]), and publishes the state to the data-bound screens. What is wired: sign in (or restore the session), list
//! the conversations, open one (on its newest message) and read a page of its messages (and the earlier ones on
//! demand), send a text message (it shows at once, paler while it is on its way, red with a tap-to-retry if it fails)
//! and mark a conversation read when it is opened. Creating a conversation, calls, presence, reactions, editing and
//! deleting, attachments and the realtime socket (`/api/v1/chat/ws`) are still to be ported: a thread shows what the
//! server held when it was opened plus what you send, and a tap on the status line reloads it.
//!
//! The screens are bound with the renderer's primitives: every conditional part is an element with
//! `Visible="{Bind flag}"`, the colours of a row are bound (`BackColor` / `ForeColor`), and the thread's
//! `ScrollArea` is `Anchor="End"` so it opens on the newest message.
// Clippy on the Android target wrongly reports the (already `const`) thread-local initializers as non-const.
#![allow(clippy::missing_const_for_thread_local)]

mod actions;
mod alerts;
mod attach;
mod cache;
mod clock;
mod live;
mod media;
pub use media::{send_attachment, Attachment};
mod net;
mod newchat;
mod presence;
#[cfg(test)]
mod testing;

use std::cell::RefCell;
use std::collections::BTreeMap;

use kubuno_mobile_account::{platform_store, spawn, ApiClient, ApiError, ErrorClass, Session};
use kubuno_mobile_platform::storage::AppDir;
use kubuno_mobile_render::{
    input_blur, input_focus, input_set_value, input_value, post_ui, scroll_area_id, scroll_to_end, set_data, App, Scope,
    TapEvent,
};

use clock::OffsetFn;
use net::{Content, Conversation, LastMessage, Member, Message};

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
/// The `imageviewer.kbview` screen: a photo full screen.
pub const IMAGEVIEWER: &str = include_str!("views/imageviewer.kbview");

/// Where each wired screen sits in [`VIEWS`].
const IDX_LIST: usize = 0;
const IDX_CONVERSATION: usize = 3;
const IDX_NEWCHAT: usize = 4;
const IDX_YOU: usize = 6;
const IDX_VIEWER: usize = 7;
/// Where the shared sign-in screens start in [`VIEWS`].
const SIGNIN_FIRST: usize = 8;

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
    IMAGEVIEWER,
    kubuno_mobile_signin::SERVER,
    kubuno_mobile_signin::LOGIN,
    kubuno_mobile_signin::TOTP,
];

/// The `x:Name` of the composer's text field and of the thread's message list in `conversation.kbview`.
const COMPOSER: &str = "composer";
const THREAD_SCROLL: &str = "thread_scroll";
/// What the thread's status line says for a conversation with no message.
const EMPTY_STATUS: &str = "Aucun message pour le moment.";
/// The most unsent messages kept (the oldest goes first): a message that cannot be delivered must not pile up forever.
const OUTBOX_MAX: usize = 20;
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
    /// The new-discussion screen ([`State::newchat`]).
    NewChat,
    /// A photo full screen ([`State::viewer`]).
    Viewer,
    /// The profile tab.
    You,
}

/// The conversation being read. Only that one thread is held: nothing is cached across threads.
#[derive(Default)]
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
    /// The message whose actions panel is open.
    selected: Option<String>,
    /// What the composer will do on send (a new message, a reply, an edit).
    compose: actions::Compose,
    /// The deletion of the selected message waits for its second tap.
    confirm_delete: bool,
    /// A refused change (reaction, edit, deletion), shown above the composer until the next action.
    notice: String,
    /// The other person of a direct conversation (their status shows in the header).
    peer: Option<String>,
    /// The attach sheet (photos, files, camera) is open.
    attach_open: bool,
}

impl Thread {
    /// A thread just opened: nothing loaded yet.
    fn new(id: String, title: String, is_group: bool, member_count: i64) -> Self {
        Thread {
            id,
            title,
            is_group,
            member_count,
            messages: Vec::new(),
            status: "Chargement…".into(),
            has_more: false,
            loading_older: false,
            selected: None,
            compose: actions::Compose::New,
            confirm_delete: false,
            notice: String::new(),
            peer: None,
            attach_open: false,
        }
    }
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

    /// The messages sent and not confirmed yet (or refused), oldest first. They live here rather than in the open
    /// thread so one that failed is still there when its conversation is opened again.
    outbox: Vec<Outgoing>,

    /// The new-discussion screen.
    newchat: newchat::NewChat,

    /// Where the download of each photo of the threads seen stands.
    media: BTreeMap<String, media::Fetch>,
    /// The photo on the viewer screen.
    viewer: Option<media::Viewer>,

    /// One's own status (`online`, `away`, `dnd`).
    my_status: String,
    /// The live socket is connected right now.
    live_up: bool,
    /// The live socket has been connected at least once this session (a drop after that shows the banner).
    live_seen: bool,
    /// What the module last said of each person's presence (`online`, `away`, `dnd`, `offline`), by user id.
    presence: BTreeMap<String, String>,
    /// Who is typing, as `(conversation, user)`.
    typing: Vec<(String, String)>,
}

/// A message the user sent that the module has not confirmed yet (`failed` false: it is on its way) or refused
/// (`failed` true: a tap sends it again, with the same nonce, so it can never be posted twice).
#[derive(Clone, Debug, PartialEq)]
struct Outgoing {
    conv_id: String,
    /// The idempotency key of the send.
    nonce: String,
    text: String,
    created_ms: i64,
    failed: bool,
    /// The message this one answers.
    reply_to: Option<String>,
}

/// Where a bubble stands: confirmed by the module, on its way, or failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SendState {
    Sent,
    Sending,
    Failed,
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
            outbox: Vec::new(),
            newchat: newchat::NewChat::new(),
            media: BTreeMap::new(),
            viewer: None,
            my_status: String::new(),
            live_up: false,
            live_seen: false,
            presence: BTreeMap::new(),
            typing: Vec::new(),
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

/// The circle colour of each avatar slot (bound to `BackColor`).
const AVATAR_COLORS: [&str; AVATAR_SLOTS] =
    ["#1A73E8", "#D93025", "#1E8E3E", "#9334E6", "#E8710A", "#12B5CB", "#D01884", "#F9AB00"];

/// The same hues, darkened where the avatar's would not read as text on a white bubble: a sender's name (bound to
/// `ForeColor`).
const SENDER_COLORS: [&str; AVATAR_SLOTS] =
    ["#1A73E8", "#D93025", "#1E8E3E", "#9334E6", "#E8710A", "#0E8DA0", "#D01884", "#B07A00"];

/// Incoming bubbles: white, dark text, grey time.
const IN_BG: &str = "#FFFFFF";
const IN_TEXT: &str = "#111827";
const IN_TIME: &str = "#9AA0A6";
/// Outgoing bubbles: blue, white text, pale-blue time.
const OUT_BG: &str = "#2563EB";
const OUT_TEXT: &str = "#FFFFFF";
const OUT_TIME: &str = "#CDE0FF";
/// An outgoing bubble still on its way: the same blue, paler.
const SENDING_BG: &str = "#7FA0F0";
const SENDING_TIME: &str = "#E8F0FF";
/// An outgoing bubble the module refused: red.
const FAILED_BG: &str = "#D93025";
const FAILED_TIME: &str = "#FFE3E0";
/// The time line of a bubble on its way, and of one that failed.
const SENDING_NOTICE: &str = "Envoi…";
const FAILED_NOTICE: &str = "Non envoyé. Touchez pour réessayer";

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

/// The text of a boolean a view tests with `Visible="{Bind …}"`: `1` when on, empty when off (the renderer drops an
/// element whose flag is empty, `false`, `0`, `no` or `off`, or absent).
fn flag(on: bool) -> &'static str {
    if on {
        "1"
    } else {
        ""
    }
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
            let dot = c.peer_id.as_ref().and_then(|p| s.presence.get(p)).and_then(|st| presence::dot_color(st));
            Scope::new()
                .set("title", c.title.clone())
                .set("preview", preview_line(s, c))
                .set("time", time)
                .set("initials", initials(&c.title))
                .set("count", badge_text(c.unread_count))
                .set("avatar_bg", AVATAR_COLORS[avatar_slot(&c.title)])
                .set("unread", flag(unread))
                .set("read", flag(!unread))
                .set("has_badge", flag(c.unread_count > 0))
                .set("has_dot", flag(dot.is_some()))
                .set("dot_color", dot.unwrap_or("#FFFFFF"))
        })
        .collect()
}

/// The subtitle of a group's header: its members' names once known, else how many there are. Nothing for a direct
/// conversation (presence is not ported yet).
fn thread_subtitle(s: &State, t: &Thread) -> String {
    // Someone typing says so before anything else.
    let typists: Vec<&str> = s.typing.iter().filter(|(c, _)| c == &t.id).map(|(_, u)| s.member_name(&t.id, u).unwrap_or("Quelqu'un")).collect();
    if let Some(first) = typists.first() {
        return if t.is_group { format!("{first} écrit…") } else { "écrit…".to_string() };
    }
    if !t.is_group {
        return match t.peer.as_ref().and_then(|p| s.presence.get(p)) {
            Some(status) => presence::label(status).to_string(),
            None => String::new(),
        };
    }
    match s.members.get(&t.id) {
        Some(members) if !members.is_empty() => {
            members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ").chars().take(SUBTITLE_MAX).collect()
        }
        _ if t.member_count > 0 => format!("{} participants", t.member_count),
        _ => String::new(),
    }
}

/// The messages of the open thread as the screen shows them: the module's, oldest first, then the ones still being sent
/// or failed (they are the newest, so they come last), each with where it stands.
fn thread_rows(s: &State, t: &Thread) -> Vec<(Message, SendState)> {
    let sent = t.messages.iter().map(|m| (m.clone(), SendState::Sent));
    let unsent = s.outbox.iter().filter(|o| o.conv_id == t.id).map(|o| {
        let message = Message {
            id: format!("local:{}", o.nonce),
            sender_id: s.me.clone(),
            created_ms: o.created_ms,
            reply_to: o.reply_to.clone(),
            content: Content { text: Some(o.text.clone()), ..Content::default() },
            ..Message::default()
        };
        (message, if o.failed { SendState::Failed } else { SendState::Sending })
    });
    sent.chain(unsent).collect()
}

/// The message scopes of the open thread: oldest first, each with the day separator it opens (if any), the extra
/// space when the sender changes, and either its incoming or its outgoing bubble (one set of colours bound per row).
/// In a group, an incoming bubble that starts a run names its sender in the sender's colour. The conditional parts are
/// flags the view tests with `Visible`.
fn message_scopes(s: &State, t: &Thread, now_ms: i64, off: OffsetFn) -> Vec<Scope> {
    let rows = thread_rows(s, t);
    let mut out = Vec::with_capacity(rows.len());
    let mut previous: Option<(&Message, i64)> = None;
    for (m, state) in &rows {
        let day = clock::local_day(m.created_ms, off);
        let new_day = previous.is_none_or(|(_, d)| d != day);
        // A run is a block of consecutive messages from one sender on one day.
        let run_start = new_day || previous.is_none_or(|(p, _)| p.sender_id != m.sender_id);
        let clock_time = if m.created_ms > 0 { clock::clock(m.created_ms, off) } else { String::new() };
        let time = if m.edited { format!("modifié · {clock_time}") } else { clock_time };
        let mine = m.sender_id == s.me;
        let (bubble_bg, text_color, time_color, time_line) = match (mine, state) {
            (false, _) => (IN_BG, IN_TEXT, IN_TIME, time),
            (true, SendState::Sent) => (OUT_BG, OUT_TEXT, OUT_TIME, time),
            (true, SendState::Sending) => (SENDING_BG, OUT_TEXT, SENDING_TIME, SENDING_NOTICE.to_string()),
            (true, SendState::Failed) => (FAILED_BG, OUT_TEXT, FAILED_TIME, FAILED_NOTICE.to_string()),
        };
        let show_sender = !mine && t.is_group && run_start;
        let name = s.member_name(&t.id, &m.sender_id).unwrap_or("Participant");
        let has_day = new_day && m.created_ms > 0;
        out.push(media::add_row_scope(
            Scope::new()
                // The date separator that opens a day.
                .set("has_day", flag(has_day))
                .set("day_label", if has_day { clock::date_pill(m.created_ms, now_ms, off).to_uppercase() } else { String::new() })
                // The first message of the thread has the thread's own padding above it.
                .set("run_gap", flag(run_start && previous.is_some() && !new_day))
                .set("is_in", flag(!mine))
                .set("is_out", flag(mine))
                .set("bubble_bg", bubble_bg)
                .set("text_color", text_color)
                .set("time_color", time_color)
                .set("time", time_line)
                .set("has_reply", flag(m.reply_to.is_some()))
                .set("reply_text", m.reply_to.as_deref().map(|id| actions::quote_of(s, t, id)).unwrap_or_default())
                .set("has_reactions", flag(!m.reactions.is_empty()))
                .set("reactions_text", actions::reactions_line(m))
                .set("show_sender", flag(show_sender))
                .set("sender", name)
                .set("sender_color", SENDER_COLORS[avatar_slot(&m.sender_id)]),
            &media::row(s, m),
        ));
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
        // Live updates dropped: a banner says so until the socket is back.
        .set("live_banner", flag(s.live_seen && !s.live_up))
        // The list.
        .set("list_has_status", flag(!s.list_status.is_empty()))
        .set("list_status", s.list_status.clone())
        .list("rows", row_scopes(s, now_ms, off))
        // The profile tab.
        .set("account_name", s.account_label.clone())
        .set("account_initials", initials(&s.account_label))
        .set("account_handle", handle)
        .set("account_email", s.account_email.clone());

    scope = newchat::add_scope(scope, s);
    scope = presence::add_scope(scope, s);
    if let Some(v) = &s.viewer {
        scope = media::add_viewer_scope(scope, v);
    }

    if let Some(t) = &s.thread {
        let subtitle = thread_subtitle(s, t);
        scope = scope
            .set("thread_title", t.title.clone())
            .set("thread_initials", initials(&t.title))
            .set("thread_avatar_bg", AVATAR_COLORS[avatar_slot(&t.title)])
            .set("has_subtitle", flag(!subtitle.is_empty()))
            .set("subtitle", subtitle)
            .set("thread_has_status", flag(!t.status.is_empty()))
            .set("thread_status", t.status.clone())
            .set("has_older", flag(t.has_more && !t.messages.is_empty()))
            .set("older_text", if t.loading_older { "Chargement…" } else { "Charger les messages précédents" })
            .list("messages", message_scopes(s, t, now_ms, off));
        scope = actions::add_scope(scope, s, t);
        scope = attach::add_scope(scope, t);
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
            Screen::NewChat => IDX_NEWCHAT,
            Screen::Viewer => IDX_VIEWER,
            Screen::You => IDX_YOU,
        }
    })
}

/// Handle an event of the view on screen. While signing in, the shared sign-in handles it; otherwise this is the
/// app's whole interaction: opening the conversation of the row tapped (`ev.item` is the row of the list's repeater),
/// loading earlier messages, sending a message (Enter or the send button; a tap on a failed bubble sends it again, the
/// bubble being `ev.item` of the message list), going back, reloading, the two tabs and signing out.
fn on_event(ev: &TapEvent) {
    if screen() == Screen::SignIn {
        kubuno_mobile_signin::handle(ev);
        return;
    }
    match ev.handler.as_str() {
        "open_conversation" => open_conversation(ev.item),
        "back" => close_thread(),
        "load_older" => load_older(),
        "send_message" => send_message(),
        "tap_message" => tap_message(ev.item),
        "hold_message" => actions::open_for(ev.item),
        "attach_toggle" => attach::toggle(),
        "attach_photos" => attach::pick_photos(),
        "attach_files" => attach::pick_files(),
        "attach_camera" => attach::take_photo(),
        "attach_close" => attach::close(),
        "open_image" => media::open_viewer(ev.item),
        "close_viewer" => media::close_viewer(),
        h if h.starts_with("react_") => actions::react(h["react_".len()..].parse().ok()),
        "start_reply" => actions::start_reply(),
        "start_edit" => actions::start_edit(),
        "delete_message" => actions::delete(),
        "close_actions" => actions::close(),
        "cancel_compose" => actions::cancel_compose(),
        "refresh_thread" => reload_thread(),
        "refresh_list" => load_list(),
        "show_list" => show_list(),
        "open_you" => open_you(),
        "set_status" => presence::set_status(ev.item),
        "open_newchat" => newchat::open(),
        "newchat_back" => newchat::back(),
        "newchat_group" => newchat::start_group(),
        "newchat_single" => newchat::cancel_group(),
        "newchat_search" => newchat::typed(ev.text.as_deref()),
        "newchat_name" => newchat::name_typed(ev.text.as_deref()),
        "newchat_pick" => newchat::pick(ev.item),
        "newchat_create" => newchat::create_group(),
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
        Ok(rows) => {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                log::info!("KUBUNO: conversations loaded: {}", rows.len());
                s.conversations = rows;
                s.list_status = if visible(&s.conversations).is_empty() { "Aucune discussion pour le moment.".into() } else { String::new() };
            });
            cache::persist_list();
        }
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            log::warn!("KUBUNO: conversations failed: {e}");
            STATE.with(|s| s.borrow_mut().list_status = "Impossible de charger les discussions. Touchez pour réessayer.".into());
        }
    }
    presence::fetch_list_peers();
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
    open_conv(conv);
}

fn open_conv(conv: Conversation) {
    log::info!("KUBUNO: conversation opened: {}", conv.title);
    let mut thread = Thread::new(conv.id, conv.title, conv.is_group, conv.member_count);
    thread.peer = conv.peer_id;
    open_thread(thread);
}

/// Open the conversation `id` (a tap on its notification). Ignored while signed out; a conversation the list does not
/// hold yet opens untitled and the fetch fills it in.
pub(crate) fn open_conversation_by_id(id: &str) {
    if STATE.with(|s| s.borrow().session.is_none()) {
        return;
    }
    let known = STATE.with(|s| s.borrow().conversations.iter().find(|c| c.id == id).cloned());
    open_conv(known.unwrap_or_else(|| Conversation { id: id.to_string(), title: "Discussion".into(), ..Conversation::default() }));
}

/// Show `thread` and fetch its members and its newest page of messages.
fn open_thread(thread: Thread) {
    let id = thread.id.clone();
    alerts::clear(&id);
    if let Some(peer) = thread.peer.clone() {
        presence::fetch(&peer);
    }
    // What was kept last time shows at once, while the network catches up.
    let mut thread = thread;
    if thread.messages.is_empty() {
        if let Some(kept) = cache::restore_thread(&id) {
            thread.messages = kept;
            thread.status.clear();
        }
    }
    let gen = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread_gen = s.thread_gen.wrapping_add(1);
        s.thread = Some(thread);
        s.screen = Screen::Conversation;
        s.thread_gen
    });
    reset_composer();
    publish();
    fetch_thread(id, gen);
}

/// Empty the composer and drop the keyboard: a draft belongs to the conversation it was typed in.
fn reset_composer() {
    input_set_value(COMPOSER, "");
    input_blur();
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
    // The conversation was opened on this page: it is read up to the page's newest message (none: it has no message).
    let mut read_up_to: Option<(String, Option<String>)> = None;
    match result {
        Ok(page) => STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(t) = s.thread.as_mut() {
                log::info!("KUBUNO: messages loaded: {}", page.messages.len());
                let newest = page.messages.last().map(|m| m.id.clone());
                t.has_more = page.full;
                // A message sent while the page was on its way is already held: keep it.
                t.messages = merge_newer(page.messages, std::mem::take(&mut t.messages));
                t.status = if t.messages.is_empty() { EMPTY_STATUS.into() } else { String::new() };
                read_up_to = Some((t.id.clone(), newest));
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
    if let Some((conv_id, newest)) = read_up_to {
        acknowledge(&conv_id, newest.as_deref());
    }
    cache::persist_thread();
    publish();
    media::fetch_missing();
}

/// The messages of a freshly loaded page, plus any message already held that the page does not carry (one sent while
/// the page was on its way, and so newer than it): nothing the user just sent vanishes.
fn merge_newer(mut page: Vec<Message>, held: Vec<Message>) -> Vec<Message> {
    for m in held {
        if !page.iter().any(|p| p.id == m.id) && page.last().is_none_or(|last| m.created_ms >= last.created_ms) {
            page.push(m);
        }
    }
    page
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
    media::fetch_missing();
}

/// Back from the thread to the list; whatever is still on its way for the thread is dropped (a message being sent is
/// not: it stays in the outbox and its answer still updates the list's row).
fn close_thread() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.thread_gen = s.thread_gen.wrapping_add(1);
        s.thread = None;
        s.screen = Screen::List;
    });
    reset_composer();
    publish();
}

// ── Sending and reading ───────────────────────────────────────────────────────────────────────────────────────────

/// Queue `text` as a message of conversation `conv_id`, to be sent: trimmed, cut to [`net::TEXT_MAX`], `None` when
/// nothing is left. The outbox is bounded: when it is full the oldest failed message (else the oldest) makes room.
fn queue_outgoing(s: &mut State, conv_id: &str, text: &str, nonce: String, now_ms: i64, reply_to: Option<String>) -> Option<Outgoing> {
    let text: String = text.trim().chars().take(net::TEXT_MAX).collect();
    if text.is_empty() {
        return None;
    }
    if s.outbox.len() >= OUTBOX_MAX {
        let drop = s.outbox.iter().position(|o| o.failed).unwrap_or(0);
        s.outbox.remove(drop);
    }
    let out = Outgoing { conv_id: conv_id.to_string(), nonce, text, created_ms: now_ms, failed: false, reply_to };
    s.outbox.push(out.clone());
    Some(out)
}

/// Send what is in the composer (Enter, or the send button): the message shows at once, paler, and the call runs on a
/// worker; its answer makes the bubble final or red. The composer empties and keeps the keyboard for the next one.
fn send_message() {
    // An edit in the composer is not a new message.
    if actions::send_edit() {
        return;
    }
    let typed = input_value(COMPOSER).unwrap_or_default();
    // Enter and a tap on the button both drop the focus: take it back so the keyboard stays up for the next message.
    input_focus(COMPOSER);
    let Some(api) = api() else { return };
    let Some(conv_id) = STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.id.clone())) else { return };
    let reply_to = STATE.with(|s| match s.borrow().thread.as_ref().map(|t| t.compose.clone()) {
        Some(actions::Compose::Reply(id)) => Some(id),
        _ => None,
    });
    let queued = STATE.with(|s| queue_outgoing(&mut s.borrow_mut(), &conv_id, &typed, net::new_nonce(), clock::now_ms(), reply_to));
    let Some(out) = queued else { return };
    log::info!("KUBUNO: sending a message to {conv_id}");
    input_set_value(COMPOSER, "");
    STATE.with(|s| {
        if let Some(t) = s.borrow_mut().thread.as_mut() {
            t.compose = actions::Compose::New;
            t.notice.clear();
        }
    });
    publish();
    // Show it even when the user had scrolled up: the pin to the newest follows from here on.
    scroll_to_end(scroll_area_id(CONVERSATION, THREAD_SCROLL));
    dispatch_send(api, out);
}

/// Run the send of `out` on a worker and post its outcome back.
fn dispatch_send(api: ApiClient, out: Outgoing) {
    spawn(async move {
        let result = net::send_text(&api, &out.conv_id, &out.text, &out.nonce, out.reply_to.as_deref()).await;
        post_ui(move || finish_send(out.conv_id, out.nonce, result));
    });
}

/// The module stored the message: the bubble leaves the outbox for the thread (if that thread is still open) and the
/// list's row shows it as the conversation's newest.
fn confirm_sent(s: &mut State, conv_id: &str, nonce: &str, message: Message) {
    s.outbox.retain(|o| !(o.conv_id == conv_id && o.nonce == nonce));
    let summary = message.content.summary();
    let created = message.created_ms;
    let me = s.me.clone();
    if let Some(t) = s.thread.as_mut().filter(|t| t.id == conv_id) {
        // The page may have carried it already (a reload while it was on its way).
        if !t.messages.iter().any(|m| m.id == message.id) {
            t.messages.push(message);
        }
        // A conversation with no message was saying so; it has one now (a load error stays: the history is missing).
        if t.status == EMPTY_STATUS {
            t.status.clear();
        }
    }
    if let Some(c) = s.conversations.iter_mut().find(|c| c.id == conv_id) {
        c.last = Some(LastMessage { sender_id: me, summary });
        c.activity_ms = c.activity_ms.max(created);
    }
}

fn finish_send(conv_id: String, nonce: String, result: Result<Message, ApiError>) {
    match result {
        Ok(message) => STATE.with(|s| confirm_sent(&mut s.borrow_mut(), &conv_id, &nonce, message)),
        Err(e) if session_expired(&e) => return begin_sign_in(),
        Err(e) => {
            // Kept, red: a tap sends it again (same nonce: it cannot be posted twice).
            log::warn!("KUBUNO: send failed: {e}");
            STATE.with(|s| {
                if let Some(o) = s.borrow_mut().outbox.iter_mut().find(|o| o.conv_id == conv_id && o.nonce == nonce) {
                    o.failed = true;
                }
            });
        }
    }
    publish();
}

/// A tap on an outgoing bubble (`item` = its row of the message list): if it is one that failed, send it again. The
/// unsent messages come after the module's in the list, so a row past the held messages is an outbox entry.
fn retry_send(item: Option<usize>) -> bool {
    let Some(api) = api() else { return false };
    let Some(out) = STATE.with(|s| take_retry(&mut s.borrow_mut(), item)) else { return false };
    publish();
    dispatch_send(api, out);
    true
}

/// The failed message behind row `item` of the open thread's message list, put back on its way (`None` when the row is
/// not a failed unsent message: a sent one, one still on its way, or no row).
fn take_retry(s: &mut State, item: Option<usize>) -> Option<Outgoing> {
    let t = s.thread.as_ref()?;
    let (id, held) = (t.id.clone(), t.messages.len());
    let nth = item?.checked_sub(held)?;
    let out = s.outbox.iter_mut().filter(|o| o.conv_id == id).nth(nth)?;
    if !out.failed {
        return None;
    }
    out.failed = false;
    Some(out.clone())
}

/// A tap on a bubble: a failed outgoing one is sent again, a sent one opens its actions panel.
fn tap_message(item: Option<usize>) {
    if retry_send(item) {
        return;
    }
    actions::select(item);
}

/// Take the unread marks off the row of conversation `id` (it is being read), returning what they were - `(count,
/// marked unread by hand)` - or `None` when the row was not unread (nothing to tell the module).
fn clear_unread(s: &mut State, id: &str) -> Option<(i64, bool)> {
    let c = s.conversations.iter_mut().find(|c| c.id == id)?;
    if !c.unread() {
        return None;
    }
    let before = (c.unread_count, c.is_unread);
    c.unread_count = 0;
    c.is_unread = false;
    Some(before)
}

/// The conversation `conv_id` was opened on its newest message `newest` (`None`: it has no message): if it was unread,
/// mark it read - the badge clears at once and the module is told on a worker (the senders see their messages read, the
/// other devices clear the badge too). Without a message to read up to, only a hand-set "unread" mark can be cleared.
fn acknowledge(conv_id: &str, newest: Option<&str>) {
    let Some(api) = api() else { return };
    let Some(before) = STATE.with(|s| clear_unread(&mut s.borrow_mut(), conv_id)) else { return };
    log::info!("KUBUNO: marking {conv_id} read");
    let (conv_id, newest) = (conv_id.to_string(), newest.map(str::to_string));
    spawn(async move {
        let result = match &newest {
            Some(newest) => net::mark_read(&api, &conv_id, newest).await,
            None => net::clear_unread_mark(&api, &conv_id).await,
        };
        post_ui(move || finish_acknowledge(conv_id, before, result));
    });
}

/// A message arrived in the thread on screen: it is read as it lands (the module is told, with no badge to clear).
fn mark_read_quietly(conv_id: &str, message_id: &str) {
    let Some(api) = api() else { return };
    let (conv_id, message_id) = (conv_id.to_string(), message_id.to_string());
    spawn(async move {
        if let Err(e) = net::mark_read(&api, &conv_id, &message_id).await {
            log::warn!("KUBUNO: mark read failed: {e}");
        }
    });
}

/// Fetch the open thread again without blanking it (after the live connection came back): what was missed is merged in.
fn refresh_thread_quietly() {
    let Some((id, gen)) = STATE.with(|s| {
        let s = s.borrow();
        s.thread.as_ref().map(|t| (t.id.clone(), s.thread_gen))
    }) else {
        return;
    };
    fetch_thread(id, gen);
}

fn finish_acknowledge(conv_id: String, before: (i64, bool), result: Result<(), ApiError>) {
    match result {
        Ok(()) => {}
        Err(e) if session_expired(&e) => begin_sign_in(),
        Err(e) => {
            // The module did not take it: the row says what is true again.
            log::warn!("KUBUNO: mark read failed: {e}");
            STATE.with(|s| {
                if let Some(c) = s.borrow_mut().conversations.iter_mut().find(|c| c.id == conv_id).filter(|c| !c.unread()) {
                    (c.unread_count, c.is_unread) = before;
                }
            });
            publish();
        }
    }
}

// ── Account ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Show the shared sign-in screens; the session comes back to [`signed_in`]. Whatever the previous account had on
/// screen is dropped.
fn begin_sign_in() {
    live::stop();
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
        s.outbox.clear();
        s.media.clear();
        s.viewer = None;
        s.newchat = newchat::NewChat::default();
        s.live_up = false;
        s.live_seen = false;
        s.presence.clear();
        s.typing.clear();
    });
    reset_composer();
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
        cache::restore_list(&mut s);
    });
    if let Some(session) = STATE.with(|s| s.borrow().session.clone()) {
        live::start(session);
    }
    alerts::ask_permission();
    load_list();
    refresh_profile();
    presence::fetch(&STATE.with(|s| s.borrow().me.clone()));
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
    if let Some(account) = cache::account_of_session(&session) {
        cache::clear(&AppDir::cache(), &account);
    }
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
    // After the session: a tap on the notification that launched the app is delivered right here.
    alerts::install_tap_handler();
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
            peer_id: None,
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
            content: Content { text: Some(text.into()), ..Content::default() },
            ..Message::default()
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
            ..Thread::default()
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

    /// Whether a flag of a scope is on, the way the renderer reads `Visible="{Bind flag}"` (an absent key is off).
    fn on(scope: &Scope, key: &str) -> bool {
        scope.text(key).is_some_and(|t| !matches!(t.trim().to_ascii_lowercase().as_str(), "" | "false" | "0" | "no" | "off"))
    }

    #[test]
    fn every_screen_renders() {
        let _ui = testing::ui_lock();
        for src in VIEWS {
            assert!(render_view(src, 1080, 2340, None, None).is_some(), "{}", src.lines().nth(2).unwrap_or_default());
        }
    }

    #[test]
    fn the_screen_indexes_point_at_their_views() {
        let _ui = testing::ui_lock();
        assert_eq!(VIEWS[IDX_LIST], CONVERSATIONLIST);
        assert_eq!(VIEWS[IDX_CONVERSATION], CONVERSATION);
        assert_eq!(VIEWS[IDX_YOU], YOU);
        assert_eq!(VIEWS[SIGNIN_FIRST], kubuno_mobile_signin::SERVER);
        assert_eq!(VIEWS.len(), SIGNIN_FIRST + 3);
    }

    #[test]
    fn a_launch_without_an_account_opens_the_sign_in() {
        let _ui = testing::ui_lock();
        reset();
        assert_eq!(screen(), Screen::SignIn);
        assert_eq!(view_index(), SIGNIN_FIRST, "the server screen of the shared sign-in");
    }

    #[test]
    fn avatars_follow_the_renderers_initials_and_colours() {
        let _ui = testing::ui_lock();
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
    fn every_avatar_slot_has_a_circle_colour_and_a_readable_name_colour() {
        let _ui = testing::ui_lock();
        assert_eq!(AVATAR_COLORS.len(), AVATAR_SLOTS);
        assert_eq!(SENDER_COLORS.len(), AVATAR_SLOTS);
        for c in AVATAR_COLORS.iter().chain(SENDER_COLORS.iter()) {
            assert!(c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|h| h.is_ascii_hexdigit()), "{c}");
        }
        // The slot of a name picks its colour: the same name always gets the same one.
        let slot = avatar_slot("Alice Nguyen");
        assert_eq!(AVATAR_COLORS[slot], AVATAR_COLORS[avatar_slot("Alice Nguyen")]);
        assert!((0..50).all(|i| avatar_slot(&format!("name{i}")) < AVATAR_SLOTS));
        // A flag is "1" or empty, and the renderer's rule reads exactly that.
        assert!(on(&Scope::new().set("f", flag(true)), "f"));
        assert!(!on(&Scope::new().set("f", flag(false)), "f"));
        assert!(!on(&Scope::new(), "f"), "an absent flag hides");
    }

    #[test]
    fn the_list_hides_archived_pins_first_then_the_most_recent() {
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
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
        assert!(on(alice, "unread") && !on(alice, "read"), "an unread row gets the bold title and the blue time");
        assert!(on(alice, "has_badge"));
        assert_eq!(alice.text("avatar_bg"), Some(AVATAR_COLORS[avatar_slot("Alice Nguyen")]), "the avatar colour is bound per row");

        let lea = &rows[1];
        assert_eq!(lea.text("time"), Some("Hier"));
        assert!(!on(lea, "unread") && on(lea, "read"));
        assert!(!on(lea, "has_badge"), "no badge when nothing is unread");

        let thomas = &rows[2];
        assert_eq!(thomas.text("preview"), Some("Vous : parfait, je m'en occupe"), "one's own last message is led by Vous");
        assert_eq!(thomas.text("time"), Some("sam."));
    }

    #[test]
    fn a_conversation_marked_unread_by_hand_is_bold_without_a_badge() {
        let _ui = testing::ui_lock();
        let mut c = conv("c1", "Alice", "2026-10-19T09:42:00Z");
        c.is_unread = true;
        listing(vec![c]);
        let scope = scope();
        let row = &scope.items("rows").expect("rows")[0];
        assert!(on(row, "unread") && !on(row, "read"));
        assert!(!on(row, "has_badge"));
    }

    #[test]
    fn the_unread_badge_caps_at_ninety_nine() {
        let _ui = testing::ui_lock();
        assert_eq!(badge_text(1), "1");
        assert_eq!(badge_text(99), "99");
        assert_eq!(badge_text(100), "99+");
    }

    #[test]
    fn a_group_row_names_the_speaker_once_the_members_are_known() {
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        assert!(!on(&scope(), "list_has_status"));
        STATE.with(|s| s.borrow_mut().list_status = "Chargement…".into());
        let scope = scope();
        assert!(on(&scope, "list_has_status"));
        assert_eq!(scope.text("list_status"), Some("Chargement…"));
    }

    #[test]
    fn a_loaded_list_replaces_the_rows_and_an_empty_one_says_so() {
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        finish_list(0, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert!(STATE.with(|s| s.borrow().list_status.clone()).starts_with("Impossible de charger"));
        assert_eq!(STATE.with(|s| s.borrow().conversations.len()), 1, "the rows already there stay");
        assert_eq!(screen(), Screen::List);
    }

    #[test]
    fn tapping_a_row_opens_that_conversation_by_its_sorted_index() {
        let _ui = testing::ui_lock();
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
        assert!(on(&scope, "thread_has_status"));
        assert_eq!(scope.text("thread_status"), Some("Chargement…"));
    }

    #[test]
    fn a_tap_outside_the_rows_does_nothing() {
        let _ui = testing::ui_lock();
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(None);
        open_conversation(Some(5));
        assert_eq!(screen(), Screen::List);
        assert!(STATE.with(|s| s.borrow().thread.is_none()));
    }

    #[test]
    fn back_returns_to_the_list_and_drops_the_thread() {
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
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
        assert!(on(&rows[0], "has_day") && !on(&rows[0], "run_gap"));
        assert_eq!(rows[0].text("day_label"), Some("HIER"));
        assert!(on(&rows[1], "has_day"));
        assert_eq!(rows[1].text("day_label"), Some("AUJOURD'HUI"));
        assert!(!on(&rows[2], "has_day"), "same day: no separator");
        assert!(!on(&rows[3], "has_day"));

        // Incoming on the left (sender "u2"), outgoing on the right (sender "me"): exactly one of the two flags is on.
        assert!(on(&rows[0], "is_in") && !on(&rows[0], "is_out"));
        assert_eq!((rows[0].text("text"), rows[0].text("time")), (Some("Salut !"), Some("20:00")));
        assert!(on(&rows[1], "is_out") && !on(&rows[1], "is_in"));
        assert_eq!((rows[1].text("text"), rows[1].text("time")), (Some("Oui bien sûr, 9h ça te va ?"), Some("09:30")));

        // The sender changes at m4 (and not between m2 and m3): extra space there only.
        assert!(!on(&rows[2], "run_gap"));
        assert!(on(&rows[3], "run_gap"));

        // A direct thread never names its sender.
        assert!(rows.iter().all(|r| !on(r, "show_sender")));
    }

    #[test]
    fn each_bubble_binds_its_own_colours() {
        let _ui = testing::ui_lock();
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.thread = Some(thread(
                "c1",
                "Alice",
                false,
                vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "reçu"), msg("m2", "me", "2026-10-19T09:01:00Z", "envoyé")],
            ));
        });
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        // Incoming: white bubble, dark text, grey time.
        assert_eq!((rows[0].text("bubble_bg"), rows[0].text("text_color"), rows[0].text("time_color")), (Some("#FFFFFF"), Some("#111827"), Some("#9AA0A6")));
        // Outgoing: the blue bubble, white text, pale-blue time.
        assert_eq!((rows[1].text("bubble_bg"), rows[1].text("text_color"), rows[1].text("time_color")), (Some("#2563EB"), Some("#FFFFFF"), Some("#CDE0FF")));
    }

    #[test]
    fn message_times_follow_the_device_zone() {
        let _ui = testing::ui_lock();
        reset();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.me = "me".into();
            s.thread = Some(thread("c1", "Alice", false, vec![msg("m1", "u2", "2026-10-19T23:30:00Z", "tard")]));
        });
        let in_paris = STATE.with(|s| build_scope(&s.borrow(), now(), cet));
        let row = &in_paris.items("messages").expect("messages")[0];
        assert_eq!(row.text("time"), Some("00:30"));
        assert_eq!(row.text("day_label"), Some("20 OCTOBRE 2026"), "the next local day");
    }

    #[test]
    fn a_group_names_the_sender_of_each_run_in_their_colour() {
        let _ui = testing::ui_lock();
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
                    msg("m5", "me", "2026-10-19T09:04:00Z", "Je regarde"),
                ],
            ));
        });
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        assert!(on(&rows[0], "show_sender"), "the first message of a run names its sender");
        assert_eq!(rows[0].text("sender"), Some("Marc"));
        assert_eq!(rows[0].text("sender_color"), Some(SENDER_COLORS[avatar_slot("u7")]), "in the sender's own colour");
        assert!(!on(&rows[1], "show_sender"), "the second message of the same run does not repeat the name");
        assert!(on(&rows[2], "show_sender"));
        assert_eq!(rows[2].text("sender"), Some("Léa"));
        assert_eq!(rows[2].text("sender_color"), Some(SENDER_COLORS[avatar_slot("u8")]));
        assert!(on(&rows[3], "show_sender"));
        assert_eq!(rows[3].text("sender"), Some("Participant"), "a sender whose name is unknown");
        // One's own bubble never names its sender, in a group either.
        assert!(!on(&rows[4], "show_sender"));
        // The sender's text is still published on the bubble that does not show it (the view only reveals it).
        assert_eq!(rows[1].text("sender"), Some("Marc"));
    }

    #[test]
    fn the_group_header_lists_the_members_then_how_many_there_are() {
        let _ui = testing::ui_lock();
        reset();
        STATE.with(|s| s.borrow_mut().thread = Some(thread("g1", "Équipe", true, Vec::new())));
        let subtitle = |scope: &Scope| on(scope, "has_subtitle").then(|| scope.text("subtitle").map(str::to_string)).flatten();
        assert_eq!(subtitle(&scope()).as_deref(), Some("3 participants"));
        STATE.with(|s| {
            s.borrow_mut().members.insert(
                "g1".into(),
                vec![Member { user_id: "a".into(), name: "Alice".into() }, Member { user_id: "b".into(), name: "Marc".into() }],
            );
        });
        assert_eq!(subtitle(&scope()).as_deref(), Some("Alice, Marc"));
        // A direct conversation has no subtitle.
        STATE.with(|s| s.borrow_mut().thread = Some(thread("c1", "Alice", false, Vec::new())));
        assert_eq!(subtitle(&scope()), None);
        // A very long member list is cut.
        let many: Vec<Member> = (0..40).map(|i| Member { user_id: format!("u{i}"), name: format!("Participante {i}") }).collect();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.members.insert("g1".into(), many);
            s.thread = Some(thread("g1", "Équipe", true, Vec::new()));
        });
        assert_eq!(subtitle(&scope()).map(|t| t.chars().count()), Some(SUBTITLE_MAX));
    }

    #[test]
    fn deleted_and_empty_messages_say_so() {
        let _ui = testing::ui_lock();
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
        assert_eq!(rows[0].text("text"), Some("Ce message a été supprimé"));
        assert_eq!(rows[1].text("text"), Some("Message non pris en charge"));
    }

    #[test]
    fn messages_load_into_the_open_thread_and_a_stale_answer_is_ignored() {
        let _ui = testing::ui_lock();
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
        assert!(on(&scope, "has_older"));
        assert_eq!(scope.text("older_text"), Some("Charger les messages précédents"));
    }

    #[test]
    fn an_empty_thread_says_so_and_a_failed_load_offers_to_retry() {
        let _ui = testing::ui_lock();
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        finish_messages(gen, Ok(net::MessagePage::default()));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).as_deref(), Some("Aucun message pour le moment."));
        assert!(!on(&scope(), "has_older"), "nothing older than nothing");

        finish_messages(gen, Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).is_some_and(|s| s.starts_with("Impossible de charger")));
        assert_eq!(screen(), Screen::Conversation, "an offline error does not sign the user out");
    }

    #[test]
    fn an_older_page_goes_in_front_without_duplicates() {
        let _ui = testing::ui_lock();
        let held = vec![msg("m3", "u2", "2026-10-19T09:30:00Z", "c"), msg("m4", "me", "2026-10-19T09:31:00Z", "d")];
        let mut messages = held.clone();
        // The older page overlaps by one message (m3 landed while the page was in flight).
        merge_older(&mut messages, vec![msg("m1", "u2", "2026-10-19T09:10:00Z", "a"), msg("m2", "u2", "2026-10-19T09:20:00Z", "b"), held[0].clone()]);
        assert_eq!(messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m2", "m3", "m4"]);
    }

    #[test]
    fn loading_older_messages_uses_the_oldest_held_and_ignores_a_stale_answer() {
        let _ui = testing::ui_lock();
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
        assert!(on(&scope(), "has_older"));
        assert_eq!(scope().text("older_text"), Some("Chargement…"));
        finish_older(3, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "a")], full: true }));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.messages.len())), Some(1), "a stale answer changes nothing");
        finish_older(4, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "a")], full: false }));
        let (ids, has_more, loading) = STATE.with(|s| {
            let s = s.borrow();
            let t = s.thread.as_ref().expect("thread");
            (t.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), t.has_more, t.loading_older)
        });
        assert_eq!((ids, has_more, loading), (vec!["m1".to_string(), "m5".to_string()], false, false));
        assert!(!on(&scope(), "has_older"), "no more to load");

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
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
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
        let _ui = testing::ui_lock();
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

    /// A signed-in state on an open thread of conversation `c1` (listed too), me = "me".
    fn open_thread(messages: Vec<Message>) {
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.screen = Screen::Conversation;
            s.thread = Some(thread("c1", "Alice", false, messages));
        });
    }

    fn queue(text: &str, nonce: &str) -> Option<Outgoing> {
        STATE.with(|s| queue_outgoing(&mut s.borrow_mut(), "c1", text, nonce.into(), at("2026-10-19T10:00:00Z"), None))
    }

    fn last_row() -> Scope {
        scope().items("messages").and_then(<[Scope]>::last).cloned().expect("a row")
    }

    #[test]
    fn a_message_being_sent_shows_at_once_paler_then_becomes_final() {
        let _ui = testing::ui_lock();
        open_thread(vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "Salut")]);
        STATE.with(|s| s.borrow_mut().thread.as_mut().expect("thread").status = EMPTY_STATUS.into());
        let out = queue("  Bonjour  ", "n1").expect("queued");
        assert_eq!((out.text.as_str(), out.nonce.as_str(), out.failed), ("Bonjour", "n1", false), "trimmed, on its way");

        // On its way: an outgoing bubble, paler, with "Envoi…" as its time, after the module's messages.
        let row = last_row();
        assert!(on(&row, "is_out") && !on(&row, "is_in"));
        assert_eq!(row.text("text"), Some("Bonjour"));
        assert_eq!((row.text("bubble_bg"), row.text("time"), row.text("time_color")), (Some(SENDING_BG), Some("Envoi…"), Some(SENDING_TIME)));
        assert_eq!(scope().items("messages").map(<[Scope]>::len), Some(2));

        // The module answers: the bubble leaves the outbox for the thread and turns final blue with its time.
        let stored = Message { content: net::Content { text: Some("Bonjour".into()), ..Default::default() }, ..msg("m2", "me", "2026-10-19T10:00:01Z", "") };
        STATE.with(|s| confirm_sent(&mut s.borrow_mut(), "c1", "n1", stored.clone()));
        assert!(STATE.with(|s| s.borrow().outbox.is_empty()));
        let rows = scope();
        let rows = rows.items("messages").expect("messages");
        assert_eq!(rows.len(), 2, "still one bubble, not two");
        assert_eq!((rows[1].text("bubble_bg"), rows[1].text("time"), rows[1].text("text")), (Some(OUT_BG), Some("10:00"), Some("Bonjour")));
        assert_eq!(STATE.with(|s| s.borrow().thread.as_ref().map(|t| t.status.clone())).as_deref(), Some(""), "the empty notice goes");

        // The conversation's row in the list shows it as the newest.
        let (last, activity) = STATE.with(|s| {
            let s = s.borrow();
            (s.conversations[0].last.clone(), s.conversations[0].activity_ms)
        });
        assert_eq!(last, Some(LastMessage { sender_id: "me".into(), summary: "Bonjour".into() }));
        assert_eq!(activity, at("2026-10-19T10:00:01Z"));

        // The same answer again (a reload that carried it) adds nothing.
        STATE.with(|s| confirm_sent(&mut s.borrow_mut(), "c1", "n1", stored));
        assert_eq!(scope().items("messages").map(<[Scope]>::len), Some(2));
    }

    #[test]
    fn a_failed_load_notice_is_not_cleared_by_a_send() {
        let _ui = testing::ui_lock();
        open_thread(Vec::new());
        STATE.with(|s| s.borrow_mut().thread.as_mut().expect("thread").status = "Impossible de charger les messages. Touchez pour réessayer.".into());
        queue("coucou", "n1");
        STATE.with(|s| confirm_sent(&mut s.borrow_mut(), "c1", "n1", msg("m1", "me", "2026-10-19T10:00:00Z", "coucou")));
        assert!(STATE.with(|s| s.borrow().thread.as_ref().is_some_and(|t| t.status.starts_with("Impossible"))), "the history is still missing");
    }

    #[test]
    fn nothing_is_queued_for_a_blank_text_and_the_text_is_capped() {
        let _ui = testing::ui_lock();
        open_thread(Vec::new());
        assert!(queue("", "n").is_none() && queue("   \n ", "n").is_none());
        assert!(STATE.with(|s| s.borrow().outbox.is_empty()));
        let long = "é".repeat(net::TEXT_MAX + 50);
        let out = queue(&long, "n2").expect("queued");
        assert_eq!(out.text.chars().count(), net::TEXT_MAX, "cut to what one send carries");
    }

    #[test]
    fn the_outbox_is_bounded_and_the_failed_go_first() {
        let _ui = testing::ui_lock();
        open_thread(Vec::new());
        for i in 0..OUTBOX_MAX {
            queue(&format!("m{i}"), &format!("n{i}"));
        }
        // Make the third one failed: when room is needed, it goes before the oldest.
        STATE.with(|s| s.borrow_mut().outbox[2].failed = true);
        queue("newest", "nn").expect("queued");
        let nonces: Vec<String> = STATE.with(|s| s.borrow().outbox.iter().map(|o| o.nonce.clone()).collect());
        assert_eq!(nonces.len(), OUTBOX_MAX);
        assert!(!nonces.contains(&"n2".to_string()) && nonces.contains(&"n0".to_string()) && nonces.last().map(String::as_str) == Some("nn"));
        // With none failed, the oldest goes.
        queue("again", "n3x").expect("queued");
        assert!(STATE.with(|s| !s.borrow().outbox.iter().any(|o| o.nonce == "n0")));
        assert_eq!(STATE.with(|s| s.borrow().outbox.len()), OUTBOX_MAX);
    }

    #[test]
    fn a_failed_send_turns_red_and_a_tap_sends_it_again_with_the_same_nonce() {
        let _ui = testing::ui_lock();
        let held = vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "Salut"), msg("m2", "me", "2026-10-19T09:31:00Z", "Re")];
        open_thread(held);
        queue("un", "n1");
        queue("deux", "n2");
        // Another conversation's unsent message must not shift the rows of this thread.
        STATE.with(|s| s.borrow_mut().outbox.insert(0, Outgoing { conv_id: "other".into(), nonce: "x".into(), text: "ailleurs".into(), created_ms: 1, failed: true, reply_to: None }));

        finish_send("c1".into(), "n2".into(), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        let scope = scope();
        let rows = scope.items("messages").expect("messages");
        assert_eq!(rows.len(), 4, "the module's two, then the two of this thread");
        assert_eq!((rows[2].text("bubble_bg"), rows[2].text("time")), (Some(SENDING_BG), Some("Envoi…")), "the first is still on its way");
        assert_eq!((rows[3].text("bubble_bg"), rows[3].text("time")), (Some(FAILED_BG), Some(FAILED_NOTICE)));
        assert_eq!(rows[3].text("time_color"), Some(FAILED_TIME));
        assert_eq!(screen(), Screen::Conversation, "an offline error does not sign the user out");

        // A tap on a sent bubble (row 1), on one still on its way (row 2) or on nothing does not send anything.
        for item in [Some(0), Some(1), Some(2), Some(9), None] {
            assert!(STATE.with(|s| take_retry(&mut s.borrow_mut(), item)).is_none(), "{item:?}");
        }
        // A tap on the failed one (row 3) puts it back on its way, as the same message.
        let again = STATE.with(|s| take_retry(&mut s.borrow_mut(), Some(3))).expect("the failed message");
        assert_eq!((again.conv_id.as_str(), again.nonce.as_str(), again.text.as_str(), again.failed), ("c1", "n2", "deux", false));
        assert_eq!(last_row().text("bubble_bg"), Some(SENDING_BG));
        // It cannot be taken twice.
        assert!(STATE.with(|s| take_retry(&mut s.borrow_mut(), Some(3))).is_none());
    }

    #[test]
    fn an_answer_for_a_closed_thread_still_updates_the_list() {
        let _ui = testing::ui_lock();
        listing(vec![conv("c1", "Alice", "2026-10-19T09:42:00Z")]);
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.outbox.push(Outgoing { conv_id: "c1".into(), nonce: "n1".into(), text: "tard".into(), created_ms: 1, failed: false, reply_to: None });
        });
        STATE.with(|s| confirm_sent(&mut s.borrow_mut(), "c1", "n1", msg("m1", "me", "2026-10-19T10:00:00Z", "tard")));
        assert!(STATE.with(|s| s.borrow().outbox.is_empty() && s.borrow().thread.is_none()));
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].last.as_ref().map(|l| l.summary.clone())).as_deref(), Some("tard"));
        let rows = scope();
        assert_eq!(rows.items("rows").expect("rows")[0].text("preview"), Some("Vous : tard"));
        // A failure after leaving keeps the message for when the conversation is opened again.
        STATE.with(|s| s.borrow_mut().outbox.push(Outgoing { conv_id: "c1".into(), nonce: "n2".into(), text: "perdu".into(), created_ms: 1, failed: false, reply_to: None }));
        finish_send("c1".into(), "n2".into(), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        open_conversation(Some(0));
        assert_eq!(last_row().text("bubble_bg"), Some(FAILED_BG));
    }

    #[test]
    fn a_message_sent_while_the_page_loads_is_kept_by_the_page() {
        let _ui = testing::ui_lock();
        let sent = msg("m9", "me", "2026-10-19T10:00:00Z", "pendant");
        let page = vec![msg("m1", "u2", "2026-10-19T09:00:00Z", "a"), msg("m2", "u2", "2026-10-19T09:30:00Z", "b")];
        let merged = merge_newer(page.clone(), vec![sent.clone()]);
        assert_eq!(merged.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m2", "m9"]);
        // The page already carries it: no duplicate.
        assert_eq!(merge_newer(vec![page[0].clone(), sent.clone()], vec![sent]).len(), 2);
        // Nothing held: the page as it is.
        assert_eq!(merge_newer(page, Vec::new()).len(), 2);
    }

    #[test]
    fn opening_an_unread_conversation_marks_it_read_and_a_failure_puts_the_badge_back() {
        let _ui = testing::ui_lock();
        let mut unread = conv("c1", "Alice", "2026-10-19T09:42:00Z");
        unread.unread_count = 3;
        let mut by_hand = conv("c2", "Léa", "2026-10-19T09:00:00Z");
        by_hand.is_unread = true;
        listing(vec![unread, by_hand, conv("c3", "Marc", "2026-10-18T09:00:00Z")]);

        let before = STATE.with(|s| clear_unread(&mut s.borrow_mut(), "c1"));
        assert_eq!(before, Some((3, false)));
        assert!(!STATE.with(|s| s.borrow().conversations[0].unread()), "the badge clears at once");
        assert_eq!(STATE.with(|s| clear_unread(&mut s.borrow_mut(), "c1")), None, "already read: the module is not told twice");
        assert_eq!(STATE.with(|s| clear_unread(&mut s.borrow_mut(), "c3")), None, "a read conversation has nothing to mark");
        assert_eq!(STATE.with(|s| clear_unread(&mut s.borrow_mut(), "nope")), None);
        // Marked unread by hand: reading it clears the mark.
        assert_eq!(STATE.with(|s| clear_unread(&mut s.borrow_mut(), "c2")), Some((0, true)));
        assert!(!STATE.with(|s| s.borrow().conversations[1].unread()));

        // The module took it: nothing changes. It did not: the row says what is true again.
        finish_acknowledge("c1".into(), (3, false), Ok(()));
        assert!(!STATE.with(|s| s.borrow().conversations[0].unread()));
        finish_acknowledge("c1".into(), (3, false), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(STATE.with(|s| (s.borrow().conversations[0].unread_count, s.borrow().conversations[0].unread())), (3, true));
        let scope = scope();
        assert!(on(&scope.items("rows").expect("rows")[0], "has_badge"));
        // A failure must not undo an unread state that is newer than the call (a message landed meanwhile).
        STATE.with(|s| s.borrow_mut().conversations[1].unread_count = 1);
        finish_acknowledge("c2".into(), (0, true), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        assert_eq!(STATE.with(|s| s.borrow().conversations[1].unread_count), 1);
    }

    #[test]
    fn a_page_load_does_not_touch_the_unread_marks_without_a_session() {
        let _ui = testing::ui_lock();
        // Marking read needs the session's client: with none (a tool rendering the views), nothing is cleared
        // behind the module's back.
        let mut unread = conv("c1", "Alice", "2026-10-19T09:42:00Z");
        unread.unread_count = 2;
        listing(vec![unread]);
        open_conversation(Some(0));
        let gen = STATE.with(|s| s.borrow().thread_gen);
        finish_messages(gen, Ok(net::MessagePage { messages: vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "x")], full: false }));
        assert_eq!(STATE.with(|s| s.borrow().conversations[0].unread_count), 2);
    }

    // ── The views with the real renderer ──────────────────────────────────────────────────────────────────────────

    /// The `outgoing_bubble` rows (the message list's row index of each) the renderer lays out for the open thread.
    fn outgoing_rows() -> Vec<usize> {
        set_data(scope());
        let hits = kubuno_mobile_render::view_hits(CONVERSATION, 1080, 2340, None, None);
        let mut items: Vec<usize> =
            hits.iter().filter(|h| h.name.as_deref() == Some("outgoing_bubble")).filter_map(|h| h.item).collect();
        items.sort_unstable();
        items
    }

    /// How many pixels of `pm` are exactly the opaque colour `#RRGGBB`.
    fn pixels_of(pm: &kubuno_mobile_render::tiny_skia::Pixmap, hex: &str) -> usize {
        let v = u32::from_str_radix(&hex[1..], 16).expect("hex");
        let (r, g, b) = ((v >> 16) as u8, (v >> 8) as u8, v as u8);
        pm.pixels().iter().filter(|p| (p.red(), p.green(), p.blue(), p.alpha()) == (r, g, b, 255)).count()
    }

    #[test]
    fn an_outgoing_bubble_exists_only_for_the_rows_that_are_outgoing() {
        let _ui = testing::ui_lock();
        let sender = |i: usize| if [1, 4, 5].contains(&i) { "me" } else { "u2" };
        open_thread((0..8).map(|i| msg(&format!("m{i}"), sender(i), "2026-10-19T09:30:00Z", "x")).collect());
        // Visible="{Bind is_out}" drops the bubble of the incoming rows: only rows 1, 4 and 5 have one.
        assert_eq!(outgoing_rows(), [1, 4, 5]);
        // An unsent message is one more outgoing row, after the module's.
        queue("encore", "n1");
        assert_eq!(outgoing_rows(), [1, 4, 5, 8]);
    }

    #[test]
    fn the_thread_opens_on_the_newest_message() {
        let _ui = testing::ui_lock();
        // 80 outgoing messages: far more than one screen holds, so where the list opens shows in which rows are on screen.
        open_thread((0..80).map(|i| msg(&format!("m{i}"), "me", "2026-10-19T09:30:00Z", "x")).collect());
        let rows = outgoing_rows();
        assert!(rows.contains(&79), "the newest message is on screen: {rows:?}");
        assert!(!rows.contains(&0), "the oldest is scrolled out of sight: {rows:?}");
        // The scroll id the app drives is the renderer's own for the thread's list.
        set_data(scope());
        let (_, scrolls) = kubuno_mobile_render::view_targets(CONVERSATION, 1080, 2340, None, None);
        assert!(scrolls.iter().any(|t| t.id == scroll_area_id(CONVERSATION, THREAD_SCROLL)), "{scrolls:?}");
    }

    #[test]
    fn each_bubbles_bound_colour_reaches_the_pixels() {
        let _ui = testing::ui_lock();
        open_thread(vec![msg("m1", "u2", "2026-10-19T09:30:00Z", "x"), msg("m2", "me", "2026-10-19T09:31:00Z", "y")]);
        set_data(scope());
        let sent = kubuno_mobile_render::render_view(CONVERSATION, 1080, 2340, None, None).expect("render");
        assert!(pixels_of(&sent, OUT_BG) > 5000, "the sent bubble is blue (and so is the send button)");
        assert_eq!(pixels_of(&sent, SENDING_BG) + pixels_of(&sent, FAILED_BG), 0, "no unsent bubble yet");

        queue("en route", "n1");
        set_data(scope());
        let sending = kubuno_mobile_render::render_view(CONVERSATION, 1080, 2340, None, None).expect("render");
        assert!(pixels_of(&sending, SENDING_BG) > 300, "the message on its way is paler");

        finish_send("c1".into(), "n1".into(), Err(ApiError::Network { message: "offline".into(), maybe_sent: false }));
        set_data(scope());
        let failed = kubuno_mobile_render::render_view(CONVERSATION, 1080, 2340, None, None).expect("render");
        assert!(pixels_of(&failed, FAILED_BG) > 300, "the failed message is red");
        assert_eq!(pixels_of(&failed, SENDING_BG), 0);
    }

    #[test]
    fn the_avatars_are_bound_per_row() {
        let _ui = testing::ui_lock();
        // The list: each row's avatar circle is in its own bound colour.
        let names = ["Alice Nguyen", "Léa Rousseau", "Thomas Petit", "Marc Dubois"];
        listing(names.iter().enumerate().map(|(i, n)| conv(&format!("c{i}"), n, "2026-10-19T09:42:00Z")).collect());
        set_data(scope());
        let list = kubuno_mobile_render::render_view(CONVERSATIONLIST, 1080, 2340, None, None).expect("render");
        for n in names {
            assert!(pixels_of(&list, AVATAR_COLORS[avatar_slot(n)]) > 1000, "{n}");
        }
        // The thread header's avatar too.
        open_thread(Vec::new());
        STATE.with(|s| s.borrow_mut().thread = Some(thread("c1", "Léa Rousseau", false, Vec::new())));
        set_data(scope());
        let header = kubuno_mobile_render::render_view(CONVERSATION, 1080, 2340, None, None).expect("render");
        assert!(pixels_of(&header, AVATAR_COLORS[avatar_slot("Léa Rousseau")]) > 1000);
    }

    #[test]
    fn the_views_hold_no_zero_or_one_repeater_and_declare_what_the_app_relies_on() {
        let _ui = testing::ui_lock();
        // The conditionals are Visible flags: the only Repeater is the message list (the reaction chips are static: a Repeater stacks in a column).
        assert_eq!(CONVERSATION.matches("<Repeater").count(), 1);
        assert!(CONVERSATION.contains(r#"OnClick="react_5""#));
        assert!(CONVERSATION.contains(r#"<Repeater Items="messages">"#));
        assert_eq!(CONVERSATIONLIST.matches("<Repeater").count(), 1);
        assert!(CONVERSATIONLIST.contains(r#"<Repeater Items="rows">"#));
        // What the app finds by name: the composer, its cap, the list it scrolls and anchors, and the handlers.
        assert!(CONVERSATION.contains(&format!(r#"x:Name="{COMPOSER}""#)));
        assert!(CONVERSATION.contains(&format!(r#"MaxLength="{}""#, net::TEXT_MAX)));
        assert!(CONVERSATION.contains(&format!(r#"<ScrollArea x:Name="{THREAD_SCROLL}" Dock="Fill" Anchor="End">"#)));
        for handler in [r#"OnKeyDown="send_message""#, r#"OnClick="send_message""#, r#"OnClick="tap_message""#] {
            assert!(CONVERSATION.contains(handler), "{handler}");
        }
    }

    #[test]
    fn enter_in_the_composer_raises_the_send_event_with_the_typed_text() {
        let _ui = testing::ui_lock();
        use kubuno_mobile_render::{input_clear, input_key, register_input_fields, InputKey};
        input_clear();
        open_thread(Vec::new());
        set_data(scope());
        register_input_fields(&kubuno_mobile_render::view_hits(CONVERSATION, 1080, 2340, None, None));
        input_focus(COMPOSER);
        assert!(input_key(InputKey::Text("Bonjour à tous".into())).is_empty());
        let events = input_key(InputKey::Enter);
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].handler.as_str(), events[0].text.as_deref(), events[0].key.as_deref()), ("send_message", Some("Bonjour à tous"), Some("Enter")));
        // The engine closed the keyboard after the last field: the handler takes the focus back (see send_message).
        assert!(kubuno_mobile_render::input_focused().is_none());
        send_message();
        assert_eq!(kubuno_mobile_render::input_focused().as_deref(), Some(COMPOSER), "the keyboard stays up");
        input_clear();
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
        if let Some(emoji) = std::env::var("KUBUNO_EMOJI").ok().and_then(|p| std::fs::read(p).ok()) {
            font = font.with_emoji(emoji);
        }
        // The attach sheet needs a picker and a camera on the device.
        kubuno_mobile_platform::picker::install(std::sync::Arc::new(kubuno_mobile_platform::picker::ScriptedPicker::default()));
        kubuno_mobile_platform::camera::install(std::sync::Arc::new(kubuno_mobile_platform::camera::ScriptedCamera::default()));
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

        // The composer with its attach sheet open.
        STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                t.attach_open = true;
            }
        });
        shot("composer", CONVERSATION);

        // Reactions drawn as emoji, under the bubbles and in the actions panel.
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(t) = s.thread.as_mut() {
                t.attach_open = false;
                t.messages[1].add_reaction("👍", "u2");
                t.messages[1].add_reaction("👍", "u3");
                t.messages[1].add_reaction("❤️", "u2");
                t.messages[4].add_reaction("😂", "me");
                t.selected = Some("m5".into());
            }
        });
        shot("reactions", CONVERSATION);
        STATE.with(|s| {
            if let Some(t) = s.borrow_mut().thread.as_mut() {
                t.selected = None;
            }
        });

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
