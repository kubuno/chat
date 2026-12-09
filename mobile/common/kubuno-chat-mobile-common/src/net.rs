//! The Chat server calls and the records the screens bind to.
//!
//! Every call goes through the signed-in session's [`ApiClient`] (a fresh access token and one retry on 401 are the
//! client's job), to the Chat module the core proxies under `/api/v1/chat/`. The functions are `async` and pure of UI:
//! an event handler runs one on the background runtime ([`kubuno_mobile_account::spawn`]) and posts the result back to
//! the UI thread with the renderer's `post_ui`. Responses are parsed into the small records the screens bind to
//! ([`Conversation`], [`Member`], [`Message`]); the parsing and the message envelope are unit-tested off-device.
//!
//! The calls are: listing the conversations, a conversation's members, a page of its messages, sending a text message
//! and marking a conversation read. Nothing here edits, deletes or reacts yet. (The module itself marks the fetched
//! messages as delivered when a page is read, as it does for the web client.)
//!
//! **Messages are not encrypted.** The `encrypted_data` field is, despite its name, `base64url(JSON)` of
//! `{ "text", "media"?, "poll"?, "card"? }`: the web client (`chatStore.ts`, `decodeEnvelope` / `encodeTextMessage`) and
//! the retired Kotlin app read and write it exactly this way, and the X3DH prekeys the module publishes are never
//! consumed. [`decode_envelope`] and [`encode_text_envelope`] are the two functions that change the day the module
//! grows a real protocol.

use kubuno_mobile_account::{ApiClient, ApiError, ApiRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::clock::parse_rfc3339_ms;

/// The Chat endpoints, under the server base URL (the core proxies the module at `/api/v1/chat/`).
const CONVERSATIONS: &str = "/api/v1/chat/conversations";

/// The longest message text one send carries (characters). The composer caps what is typed; this is the guard.
pub const TEXT_MAX: usize = 4000;

/// How many messages one page asks for (the web client's page; the module caps a page at 200). A thread is laid out and
/// painted whole, so a page stays modest: the earlier ones come on demand.
pub const PAGE_SIZE: usize = 50;

/// What a deleted message reads as: the module keeps a tombstone in the thread.
pub const DELETED_TEXT: &str = "Ce message a été supprimé";

// ── Records the screens bind to ───────────────────────────────────────────────────────────────────────────────────

/// The newest message of a conversation, as its row previews it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastMessage {
    pub sender_id: String,
    /// One line, already worded (`"Photo"`, `"Sondage : …"`, the text itself, the deleted notice).
    pub summary: String,
}

/// One row of the conversation list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    /// The other person of a direct conversation.
    pub peer_id: Option<String>,
    pub title: String,
    /// A group or a channel (anything but a direct conversation).
    pub is_group: bool,
    pub member_count: i64,
    pub unread_count: i64,
    /// Marked unread by hand, or anything past the read position.
    pub is_unread: bool,
    pub is_pinned: bool,
    pub is_archived: bool,
    pub last: Option<LastMessage>,
    /// When the conversation last moved, in epoch milliseconds: its last message, else its own update time.
    pub activity_ms: i64,
}

impl Conversation {
    /// Whether the row reads as unread (bold title, badge).
    pub fn unread(&self) -> bool {
        self.is_unread || self.unread_count > 0
    }
}

/// Someone in a conversation, named for the sender line of a group bubble and the header subtitle.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub user_id: String,
    pub name: String,
}

/// What a message holds once its envelope is opened.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Content {
    pub text: Option<String>,
    pub media: Option<Media>,
    /// A poll's question.
    pub poll: Option<String>,
    /// A cross-module data card (not shown: only its presence is known).
    pub has_card: bool,
}

/// The descriptor of an attachment. Only the kind and the name are read here: the bytes (and the key that opens them)
/// are for the viewers of a later pass.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Media {
    /// The module's id of the stored (encrypted) blob.
    pub media_id: String,
    /// `image`, `video`, `audio`, `file`, `sticker` or `gif`.
    pub kind: String,
    pub name: String,
    pub voice: bool,
    /// The AES-256-GCM key and IV of the blob, base64url (they travel in the envelope).
    pub key: String,
    pub iv: String,
    pub mime: String,
    /// The size of the original, in bytes.
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// One emoji reaction on a message, with who left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: String,
    /// The user ids, in the order the module sent them.
    pub users: Vec<String>,
}

/// One message of a thread.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub conversation_id: String,
    /// The idempotency key the sender gave it.
    pub nonce: String,
    pub sender_id: String,
    pub created_ms: i64,
    pub deleted: bool,
    /// Edited after it was sent.
    pub edited: bool,
    /// The message this one answers.
    pub reply_to: Option<String>,
    pub content: Content,
    pub reactions: Vec<Reaction>,
}

/// A page of a thread: its messages oldest first, and whether older ones may exist.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    /// The page was full, so there may be more before it.
    pub full: bool,
}

// ── The message envelope ──────────────────────────────────────────────────────────────────────────────────────────

impl Media {
    /// How the attachment is worded in a preview or a bubble (no emoji: the font may not carry them).
    pub fn label(&self) -> String {
        match self.kind.as_str() {
            "image" => "Photo".to_string(),
            "video" => "Vidéo".to_string(),
            "audio" if self.voice => "Message vocal".to_string(),
            "audio" => "Audio".to_string(),
            "sticker" => "Sticker".to_string(),
            "gif" => "GIF".to_string(),
            _ if self.name.trim().is_empty() => "Document".to_string(),
            _ => format!("Document : {}", self.name.trim()),
        }
    }
}

impl Content {
    fn text_trimmed(&self) -> Option<&str> {
        self.text.as_deref().map(str::trim).filter(|t| !t.is_empty())
    }

    /// The one line a conversation row shows for this message.
    pub fn summary(&self) -> String {
        if let Some(media) = &self.media {
            let label = media.label();
            return match self.text_trimmed() {
                Some(caption) if media.kind == "image" => format!("{label} : {caption}"),
                _ => label,
            };
        }
        if let Some(question) = &self.poll {
            return if question.trim().is_empty() { "Sondage".to_string() } else { format!("Sondage : {}", question.trim()) };
        }
        if self.has_card {
            return "Carte Kubuno".to_string();
        }
        self.text_trimmed().unwrap_or_default().to_string()
    }

    /// What a bubble shows: the attachment's label (the bytes are not fetched in this pass), a poll's question, then the
    /// text or caption. A message with nothing this app can show says so rather than drawing an empty bubble.
    pub fn body(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        if let Some(media) = &self.media {
            lines.push(media.label());
        }
        if let Some(question) = &self.poll {
            lines.push(if question.trim().is_empty() { "Sondage".to_string() } else { format!("Sondage : {}", question.trim()) });
        }
        if self.has_card {
            lines.push("Carte Kubuno".to_string());
        }
        // A poll carries its question as the text too: do not say it twice.
        if self.poll.is_none() {
            if let Some(text) = self.text_trimmed() {
                lines.push(text.to_string());
            }
        }
        if lines.is_empty() {
            "Message non pris en charge".to_string()
        } else {
            lines.join("\n")
        }
    }
}

impl Message {
    /// Record that `user` reacted with `emoji` (a user counts once per emoji).
    pub fn add_reaction(&mut self, emoji: &str, user: &str) {
        match self.reactions.iter_mut().find(|r| r.emoji == emoji) {
            Some(r) if r.users.iter().any(|u| u == user) => {}
            Some(r) => r.users.push(user.to_string()),
            None => self.reactions.push(Reaction { emoji: emoji.to_string(), users: vec![user.to_string()] }),
        }
    }

    /// Record that `user` took their `emoji` reaction back.
    pub fn remove_reaction(&mut self, emoji: &str, user: &str) {
        for r in &mut self.reactions {
            if r.emoji == emoji {
                r.users.retain(|u| u != user);
            }
        }
        self.reactions.retain(|r| !r.users.is_empty());
    }

    /// What the bubble shows.
    pub fn body(&self) -> String {
        if self.deleted {
            DELETED_TEXT.to_string()
        } else {
            self.content.body()
        }
    }
}

/// Decode a base64 string, standard or URL-safe alphabet, padded or not (the web client writes URL-safe, unpadded).
/// `None` for a character outside both alphabets. Leftover bits of an incomplete group are dropped.
pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn str_of<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn content_of_object(map: &Map<String, Value>) -> Content {
    let text = str_of(map, "text").map(str::to_string);
    let media = map.get("media").and_then(Value::as_object).filter(|m| m.get("media_id").is_some_and(Value::is_string)).map(|m| Media {
        media_id: str_of(m, "media_id").unwrap_or_default().to_string(),
        kind: str_of(m, "kind").unwrap_or("file").to_string(),
        name: str_of(m, "name").unwrap_or_default().to_string(),
        voice: m.get("voice").and_then(Value::as_bool).unwrap_or(false),
        key: str_of(m, "key").unwrap_or_default().to_string(),
        iv: str_of(m, "iv").unwrap_or_default().to_string(),
        mime: str_of(m, "mime").unwrap_or("application/octet-stream").to_string(),
        size: m.get("size").and_then(Value::as_u64).unwrap_or(0),
        width: m.get("width").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()),
        height: m.get("height").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()),
    });
    let poll = map
        .get("poll")
        .and_then(Value::as_object)
        .filter(|p| p.get("options").is_some_and(Value::is_array))
        .map(|p| str_of(p, "question").or(text.as_deref()).unwrap_or_default().to_string());
    let has_card = map.get("card").is_some_and(Value::is_object);
    Content { text, media, poll, has_card }
}

/// Open a message's `encrypted_data`: `base64(JSON)`, or - for the oldest messages - plain base64 text. Anything that
/// cannot be read gives an empty [`Content`].
pub fn decode_envelope(encoded: &str) -> Content {
    let Some(bytes) = base64_decode(encoded) else { return Content::default() };
    let raw = String::from_utf8_lossy(&bytes);
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => content_of_object(&map),
        // Not an envelope: a message stored as plain base64 text.
        _ => Content { text: Some(raw.into_owned()).filter(|t| !t.trim().is_empty()), ..Content::default() },
    }
}

/// Encode bytes as base64url (RFC 4648 section 5), without padding: the web client's `b64urlEncode`.
pub(crate) fn base64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        // A chunk of 1, 2 or 3 bytes gives 2, 3 or 4 characters.
        for k in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * k)) & 63) as usize]));
        }
    }
    out
}

/// The `encrypted_data` of a plain text message: `base64url({"text": <text>})`, exactly what the web client's
/// `encodeTextMessage` writes (so every client opens it with [`decode_envelope`]).
pub fn encode_text_envelope(text: &str) -> String {
    base64url_encode(json!({ "text": text }).to_string().as_bytes())
}

/// A fresh nonce for a send. The module treats it as the message's idempotency key (a retry of the same nonce gets the
/// message that already exists instead of a duplicate) and keeps it in a 64-character column: a random UUID (36).
pub fn new_nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ── Server DTOs (only the fields the client reads) ────────────────────────────────────────────────────────────────

/// `{ "message": <message> }` from `POST /conversations/{id}/messages` (a retried nonce adds `"duplicate": true`).
#[derive(Deserialize)]
struct SendResponse {
    message: RawMessage,
}

/// `{ "conversations": [ <summary> ] }` from `GET /conversations`.
#[derive(Deserialize)]
struct ConversationsResponse {
    #[serde(default)]
    conversations: Vec<RawSummary>,
}

#[derive(Deserialize)]
struct RawSummary {
    conversation: RawConversation,
    #[serde(default)]
    unread_count: i64,
    #[serde(default)]
    is_unread: bool,
    #[serde(default)]
    member_count: i64,
    #[serde(default)]
    is_pinned: bool,
    #[serde(default)]
    is_archived: bool,
    /// Only set for a direct conversation: the other party, who gives the row its title.
    #[serde(default)]
    other_user: Option<RawOtherUser>,
    #[serde(default)]
    last_message: Option<RawLast>,
}

#[derive(Deserialize)]
struct RawConversation {
    id: String,
    /// `direct`, `group` or `channel`.
    conv_type: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    updated_at: String,
}

#[derive(Deserialize)]
struct RawOtherUser {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    username: String,
}

/// The preview the list endpoint carries for the newest message (no conversation id: its entry names it).
#[derive(Deserialize)]
struct RawLast {
    sender_id: String,
    #[serde(default)]
    message_type: String,
    #[serde(default)]
    encrypted_data: String,
    #[serde(default)]
    created_at: String,
}

/// `{ "conversation": …, "members": [ … ] }` from `GET /conversations/{id}`.
#[derive(Deserialize)]
struct DetailResponse {
    #[serde(default)]
    members: Vec<RawMember>,
}

#[derive(Deserialize)]
struct RawMember {
    user_id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    username: Option<String>,
}

/// `{ "messages": [ <message> ], "reactions": […] }` from `GET /conversations/{id}/messages`, newest first.
#[derive(Deserialize)]
struct MessagesResponse {
    #[serde(default)]
    messages: Vec<RawMessage>,
    #[serde(default)]
    reactions: Vec<RawReaction>,
}

/// One reaction row of a page (`{ message_id, user_id, emoji }`).
#[derive(Deserialize)]
struct RawReaction {
    message_id: String,
    user_id: String,
    emoji: String,
}

#[derive(Deserialize)]
struct RawMessage {
    id: String,
    sender_id: String,
    #[serde(default)]
    encrypted_data: String,
    #[serde(default)]
    message_type: String,
    #[serde(default)]
    deleted_at: Option<String>,
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    reply_to_id: Option<String>,
    #[serde(default)]
    edited_at: Option<String>,
    created_at: String,
}

// ── Parsing ───────────────────────────────────────────────────────────────────────────────────────────────────────

fn non_blank(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The title of a row: the conversation's own name, else the other party of a direct one.
fn title_of(name: Option<String>, other: Option<&RawOtherUser>) -> String {
    non_blank(name)
        .or_else(|| other.map(|o| non_blank(o.display_name.clone()).unwrap_or_else(|| o.username.clone())))
        .unwrap_or_else(|| "Conversation".to_string())
}

impl From<RawSummary> for Conversation {
    fn from(r: RawSummary) -> Self {
        let last = r.last_message.as_ref().map(|l| LastMessage {
            sender_id: l.sender_id.clone(),
            summary: if l.message_type == "deleted" { DELETED_TEXT.to_string() } else { decode_envelope(&l.encrypted_data).summary() },
        });
        let activity_ms = r
            .last_message
            .as_ref()
            .and_then(|l| parse_rfc3339_ms(&l.created_at))
            .or_else(|| parse_rfc3339_ms(&r.conversation.updated_at))
            .unwrap_or(0);
        let peer_id = r.other_user.as_ref().and_then(|o| o.id.clone());
        Conversation {
            title: title_of(r.conversation.name.clone(), r.other_user.as_ref()),
            id: r.conversation.id,
            peer_id,
            is_group: r.conversation.conv_type != "direct",
            member_count: r.member_count,
            unread_count: r.unread_count,
            is_unread: r.is_unread,
            is_pinned: r.is_pinned,
            is_archived: r.is_archived,
            last,
            activity_ms,
        }
    }
}

impl From<RawMember> for Member {
    fn from(r: RawMember) -> Self {
        let name = non_blank(r.display_name)
            .or_else(|| non_blank(r.username))
            .unwrap_or_else(|| r.user_id.chars().take(8).collect());
        Member { user_id: r.user_id, name }
    }
}

impl From<RawMessage> for Message {
    fn from(r: RawMessage) -> Self {
        // A tombstone comes back as type `deleted` with an empty envelope.
        let deleted = r.deleted_at.is_some() || r.message_type == "deleted";
        Message {
            created_ms: parse_rfc3339_ms(&r.created_at).unwrap_or(0),
            content: if deleted { Content::default() } else { decode_envelope(&r.encrypted_data) },
            deleted,
            edited: r.edited_at.is_some() && !deleted,
            reply_to: r.reply_to_id,
            conversation_id: r.conversation_id,
            nonce: r.nonce,
            id: r.id,
            sender_id: r.sender_id,
            reactions: Vec::new(),
        }
    }
}

/// A page of raw messages (the server sends newest first) as a [`MessagePage`], oldest first.
fn page_of(resp: MessagesResponse) -> MessagePage {
    let full = resp.messages.len() >= PAGE_SIZE;
    let mut messages: Vec<Message> = resp.messages.into_iter().map(Message::from).collect();
    messages.reverse();
    for r in resp.reactions {
        if let Some(m) = messages.iter_mut().find(|m| m.id == r.message_id) {
            m.add_reaction(&r.emoji, &r.user_id);
        }
    }
    MessagePage { messages, full }
}

/// A message as the module sends it inside an event (`{ "message": … }`).
pub fn message_from_json(value: &Value) -> Option<Message> {
    serde_json::from_value::<RawMessage>(value.clone()).ok().map(Message::from)
}

// ── Calls ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The signed-in user's conversations (`GET /conversations`), in the server's order (most recently updated first); the
/// archived ones are included and flagged. Each carries the preview of its newest message.
pub async fn list_conversations(api: &ApiClient) -> Result<Vec<Conversation>, ApiError> {
    let parsed: ConversationsResponse = api.send(ApiRequest::get(CONVERSATIONS)).await?.json()?;
    Ok(parsed.conversations.into_iter().map(Conversation::from).collect())
}

/// The members of a conversation (`GET /conversations/{id}`), named for the sender lines of a group thread.
pub async fn conversation_members(api: &ApiClient, id: &str) -> Result<Vec<Member>, ApiError> {
    let parsed: DetailResponse = api.send(ApiRequest::get(format!("{CONVERSATIONS}/{id}"))).await?.json()?;
    Ok(parsed.members.into_iter().map(Member::from).collect())
}

/// A page of a conversation's messages (`GET /conversations/{id}/messages?limit=&before=`). `before` is the id of the
/// oldest message already held (`None` = the newest page). The page comes back oldest first.
pub async fn list_messages(api: &ApiClient, id: &str, before: Option<&str>) -> Result<MessagePage, ApiError> {
    let mut req = ApiRequest::get(format!("{CONVERSATIONS}/{id}/messages")).query("limit", PAGE_SIZE);
    if let Some(before) = before {
        req = req.query("before", before);
    }
    let parsed: MessagesResponse = api.send(req).await?.json()?;
    Ok(page_of(parsed))
}

/// The request that sends `text` to a conversation (`POST /conversations/{id}/messages`): the envelope and the nonce.
/// The nonce doubles as the `Idempotency-Key`, so the transport may replay the request after a transient failure (the
/// module answers a repeated nonce with the message it already holds, never a second one).
fn send_request(id: &str, text: &str, nonce: &str, reply_to: Option<&str>) -> ApiRequest {
    ApiRequest::post(format!("{CONVERSATIONS}/{id}/messages")).json(send_body(text, nonce, reply_to)).idempotency_key(nonce)
}

/// The JSON body of a text send (`message_type` is left out: the module defaults it to `text`).
fn send_body(text: &str, nonce: &str, reply_to: Option<&str>) -> Value {
    let mut body = json!({ "encrypted_data": encode_text_envelope(text), "nonce": nonce });
    if let (Some(reply_to), Some(map)) = (reply_to, body.as_object_mut()) {
        map.insert("reply_to_id".to_string(), Value::String(reply_to.to_string()));
    }
    body
}

/// Send a text message (`POST /conversations/{id}/messages`) and return the message as the module stored it. `nonce`
/// comes from [`new_nonce`]; sending the same nonce again (a retry) returns the same message. `reply_to` is the message answered.
pub async fn send_text(api: &ApiClient, id: &str, text: &str, nonce: &str, reply_to: Option<&str>) -> Result<Message, ApiError> {
    let parsed: SendResponse = api.send(send_request(id, text, nonce, reply_to)).await?.json()?;
    Ok(Message::from(parsed.message))
}

/// The request that marks a conversation read up to a message (`POST /conversations/{id}/read`).
fn mark_read_request(id: &str, up_to_message_id: &str) -> ApiRequest {
    ApiRequest::post(format!("{CONVERSATIONS}/{id}/read")).json(json!({ "up_to_message_id": up_to_message_id }))
}

/// Mark a conversation read up to `up_to_message_id` (its newest message): the unread count drops to zero, the senders
/// see their messages as read.
pub async fn mark_read(api: &ApiClient, id: &str, up_to_message_id: &str) -> Result<(), ApiError> {
    api.send(mark_read_request(id, up_to_message_id)).await?;
    Ok(())
}

/// The request that clears a conversation's hand-set "unread" mark (`PATCH /conversations/{id}/member-settings`).
fn clear_unread_mark_request(id: &str) -> ApiRequest {
    ApiRequest::patch(format!("{CONVERSATIONS}/{id}/member-settings")).json(json!({ "mark_unread": false }))
}

/// Clear the "marked as unread" flag of a conversation that has no message to read up to (`mark_read` needs a message
/// id; this is how the web client reads such a conversation).
pub async fn clear_unread_mark(api: &ApiClient, id: &str) -> Result<(), ApiError> {
    api.send(clear_unread_mark_request(id)).await?;
    Ok(())
}

// ── New conversations ─────────────────────────────────────────────────────────────────────────────────────────────

/// The core's people directory (`GET /api/v1/users/search`): the same one the web client's "new chat" searches.
const USER_SEARCH: &str = "/api/v1/users/search";

/// How many people one directory request asks for (the empty query lists the unit's directory).
pub const PEOPLE_LIMIT: usize = 50;

/// The longest group name accepted (characters), as the module's own limit.
pub const GROUP_NAME_MAX: usize = 100;

/// Someone the user can start a conversation with.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: String,
    /// The display name, else the username.
    pub name: String,
    pub username: String,
}

#[derive(Deserialize)]
struct UsersResponse {
    #[serde(default)]
    users: Vec<RawPerson>,
}

#[derive(Deserialize)]
struct RawPerson {
    id: String,
    username: String,
    #[serde(default)]
    display_name: Option<String>,
}

impl From<RawPerson> for Person {
    fn from(r: RawPerson) -> Self {
        Person { name: non_blank(r.display_name).unwrap_or_else(|| r.username.clone()), id: r.id, username: r.username }
    }
}

/// `{ "conversation": <row> }` from `POST /conversations`.
#[derive(Deserialize)]
struct CreatedResponse {
    conversation: RawCreated,
}

#[derive(Deserialize)]
struct RawCreated {
    id: String,
}

/// The request that searches the directory for `query` (empty: the directory itself), narrowed to the user's unit like
/// the web client does, so a name never turns up someone the user could not otherwise see.
fn search_users_request(query: &str) -> ApiRequest {
    ApiRequest::get(USER_SEARCH).query("q", query.trim()).query("limit", PEOPLE_LIMIT).query("scope", "unit")
}

/// Search the people directory (`GET /api/v1/users/search`).
pub async fn search_users(api: &ApiClient, query: &str) -> Result<Vec<Person>, ApiError> {
    let parsed: UsersResponse = api.send(search_users_request(query)).await?.json()?;
    Ok(parsed.users.into_iter().map(Person::from).collect())
}

/// The JSON body of a direct-conversation creation: the module returns the existing conversation of the pair when
/// there is one, so asking twice never makes two.
fn create_direct_body(target_user: &str) -> Value {
    json!({ "conv_type": "direct", "target_user": target_user })
}

/// The JSON body of a group creation: the name (trimmed, cut to [`GROUP_NAME_MAX`]) and the other members.
fn create_group_body(name: &str, member_ids: &[String]) -> Value {
    let name: String = name.trim().chars().take(GROUP_NAME_MAX).collect();
    json!({ "conv_type": "group", "name": name, "member_ids": member_ids })
}

/// Create (or find) the direct conversation with `target_user` (`POST /conversations`) and return its id.
pub async fn create_direct(api: &ApiClient, target_user: &str) -> Result<String, ApiError> {
    let req = ApiRequest::post(CONVERSATIONS).json(create_direct_body(target_user));
    let parsed: CreatedResponse = api.send(req).await?.json()?;
    Ok(parsed.conversation.id)
}

/// Create a group of `member_ids` (the creator is added by the module) named `name` and return its id.
pub async fn create_group(api: &ApiClient, name: &str, member_ids: &[String]) -> Result<String, ApiError> {
    let req = ApiRequest::post(CONVERSATIONS).json(create_group_body(name, member_ids));
    let parsed: CreatedResponse = api.send(req).await?.json()?;
    Ok(parsed.conversation.id)
}

// ── Acting on a message ───────────────────────────────────────────────────────────────────────────────────────────

/// The message endpoints, under the Chat module's base path.
const MESSAGES: &str = "/api/v1/chat/messages";

/// Percent-encode `s` for a URL path segment (everything but the unreserved characters, byte by byte): an emoji is
/// a path segment of the reaction removal.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The request that adds one's `emoji` reaction to a message (`POST /messages/{id}/reactions`).
fn add_reaction_request(message_id: &str, emoji: &str) -> ApiRequest {
    ApiRequest::post(format!("{MESSAGES}/{message_id}/reactions")).json(json!({ "emoji": emoji }))
}

/// The request that takes one's `emoji` reaction back (`DELETE /messages/{id}/reactions/{emoji}`).
fn remove_reaction_request(message_id: &str, emoji: &str) -> ApiRequest {
    ApiRequest::delete(format!("{MESSAGES}/{message_id}/reactions/{}", percent_encode(emoji)))
}

/// React to a message.
pub async fn add_reaction(api: &ApiClient, message_id: &str, emoji: &str) -> Result<(), ApiError> {
    api.send(add_reaction_request(message_id, emoji)).await?;
    Ok(())
}

/// Take a reaction back.
pub async fn remove_reaction(api: &ApiClient, message_id: &str, emoji: &str) -> Result<(), ApiError> {
    api.send(remove_reaction_request(message_id, emoji)).await?;
    Ok(())
}

/// The request that replaces the text of one's message (`PATCH /messages/{id}`): a new envelope and a new nonce.
fn edit_request(message_id: &str, text: &str, nonce: &str) -> ApiRequest {
    ApiRequest::patch(format!("{MESSAGES}/{message_id}")).json(json!({ "encrypted_data": encode_text_envelope(text), "nonce": nonce }))
}

/// Edit the text of one's own message and return the message as the module stored it.
pub async fn edit_text(api: &ApiClient, message_id: &str, text: &str) -> Result<Message, ApiError> {
    let parsed: SendResponse = api.send(edit_request(message_id, text, &new_nonce())).await?.json()?;
    Ok(Message::from(parsed.message))
}

/// Delete one's message for everyone (`DELETE /messages/{id}`): the module keeps a tombstone.
pub async fn delete_message(api: &ApiClient, message_id: &str) -> Result<(), ApiError> {
    api.send(ApiRequest::delete(format!("{MESSAGES}/{message_id}"))).await?;
    Ok(())
}

// ── Attachments ───────────────────────────────────────────────────────────────────────────────────────────────────

/// The attachment upload and download of the module (`POST /media/upload`, `GET /media/{id}`).
const MEDIA: &str = "/api/v1/chat/media";

/// The `message_type` of a message carrying `media`: the module's column only takes its historical set, so stickers
/// and GIFs go out as images (their real kind lives in the envelope), as the web client does.
pub fn message_type_of(media: &Media) -> &'static str {
    match media.kind.as_str() {
        "video" => "video",
        "audio" => "audio",
        "file" => "file",
        _ => "image",
    }
}

/// The `encrypted_data` of an attachment message: the caption and the blob's descriptor, key and IV included (they
/// travel in the envelope, as for the web client).
pub fn encode_media_envelope(media: &Media, caption: &str) -> String {
    let mut descriptor = json!({
        "media_id": media.media_id, "key": media.key, "iv": media.iv, "mime": media.mime, "name": media.name,
        "size": media.size, "kind": media.kind,
    });
    if let Some(map) = descriptor.as_object_mut() {
        if let Some(w) = media.width {
            map.insert("width".into(), json!(w));
        }
        if let Some(h) = media.height {
            map.insert("height".into(), json!(h));
        }
        if media.voice {
            map.insert("voice".into(), json!(true));
        }
    }
    base64url_encode(json!({ "text": caption, "media": descriptor }).to_string().as_bytes())
}

/// The JSON body of an attachment send: the envelope, the nonce, the type and the half of the descriptor the module
/// needs to authorise the download.
fn send_media_body(media: &Media, caption: &str, nonce: &str) -> Value {
    let mut meta = json!({ "media_id": media.media_id, "kind": media.kind, "size": media.size });
    if let Some(map) = meta.as_object_mut() {
        if let Some(w) = media.width {
            map.insert("width".into(), json!(w));
        }
        if let Some(h) = media.height {
            map.insert("height".into(), json!(h));
        }
    }
    json!({
        "encrypted_data": encode_media_envelope(media, caption),
        "nonce": nonce,
        "message_type": message_type_of(media),
        "media_meta": meta,
    })
}

/// The multipart body of an upload: one `file` part holding the (already encrypted) bytes. Returns the body and the
/// `Content-Type` header value that carries its boundary.
fn multipart_file(bytes: &[u8], boundary: &str) -> (Vec<u8>, String) {
    let mut body = Vec::with_capacity(bytes.len() + 256);
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

/// Upload an encrypted blob (`POST /media/upload`) and return the module's id for it.
pub async fn upload_blob(api: &ApiClient, encrypted: &[u8]) -> Result<String, ApiError> {
    let boundary = format!("kubuno{}", uuid::Uuid::new_v4().simple());
    let (body, content_type) = multipart_file(encrypted, &boundary);
    #[derive(Deserialize)]
    struct Uploaded {
        media_id: String,
    }
    let uploaded: Uploaded = api.send(ApiRequest::post(format!("{MEDIA}/upload")).bytes(body, content_type)).await?.json()?;
    Ok(uploaded.media_id)
}

/// Download an encrypted blob (`GET /media/{id}`).
pub async fn download_blob(api: &ApiClient, media_id: &str) -> Result<Vec<u8>, ApiError> {
    Ok(api.send(ApiRequest::get(format!("{MEDIA}/{media_id}"))).await?.body)
}

/// Send an attachment message (`POST /conversations/{id}/messages`): the nonce is the idempotency key as for a text.
pub async fn send_media(api: &ApiClient, id: &str, media: &Media, caption: &str, nonce: &str) -> Result<Message, ApiError> {
    let req = ApiRequest::post(format!("{CONVERSATIONS}/{id}/messages")).json(send_media_body(media, caption, nonce)).idempotency_key(nonce);
    let parsed: SendResponse = api.send(req).await?.json()?;
    Ok(Message::from(parsed.message))
}

// ── Presence ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// The presence endpoints (`GET /presence/{user}`, `PATCH /presence`).
const PRESENCE: &str = "/api/v1/chat/presence";

/// The status of `user_id` right now (`online`, `away`, `dnd` or `offline`).
pub async fn get_presence(api: &ApiClient, user_id: &str) -> Result<String, ApiError> {
    let value = api.send(ApiRequest::get(format!("{PRESENCE}/{user_id}"))).await?.json_value();
    Ok(value.pointer("/presence/status").and_then(Value::as_str).unwrap_or("offline").to_string())
}

/// Choose one's own status (`online`, `away` or `dnd`).
pub async fn set_presence(api: &ApiClient, status: &str) -> Result<(), ApiError> {
    api.send(ApiRequest::patch(PRESENCE).json(json!({ "status": status }))).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The web client's encoder (`chatStore.ts`, `b64urlEncode`), for building fixtures: base64url of the JSON text.
    fn envelope(json: &str) -> String {
        const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in json.as_bytes().chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for k in 0..=chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * k)) & 63) as usize]));
            }
        }
        out
    }

    #[test]
    fn base64_reads_both_alphabets_padded_or_not() {
        assert_eq!(base64_decode("aGVsbG8"), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), Some(b"hello world".to_vec()));
        // '>>>' and '???' differ only in the alphabet: '+'/'/' against '-'/'_'.
        assert_eq!(base64_decode("Pj4-"), Some(b">>>".to_vec()));
        assert_eq!(base64_decode("Pj4+"), Some(b">>>".to_vec()));
        assert_eq!(base64_decode("Pz8_"), Some(b"???".to_vec()));
        assert_eq!(base64_decode("Pz8/"), Some(b"???".to_vec()));
        assert_eq!(base64_decode(""), Some(Vec::new()));
        assert_eq!(base64_decode("not base64!"), None);
        // The fixture encoder agrees with the decoder, accents included (UTF-8).
        let json = r#"{"text":"Café à 9h ?"}"#;
        assert_eq!(base64_decode(&envelope(json)), Some(json.as_bytes().to_vec()));
    }

    #[test]
    fn a_text_envelope_opens_to_its_text() {
        let c = decode_envelope(&envelope(r#"{"text":"Salut ! Tu es dispo demain matin ?"}"#));
        assert_eq!(c.text.as_deref(), Some("Salut ! Tu es dispo demain matin ?"));
        assert!(c.media.is_none() && c.poll.is_none() && !c.has_card);
        assert_eq!(c.summary(), "Salut ! Tu es dispo demain matin ?");
        assert_eq!(c.body(), "Salut ! Tu es dispo demain matin ?");
    }

    #[test]
    fn the_envelope_the_web_client_writes_is_read_with_its_accents() {
        // chatStore.ts: btoa(unescape(encodeURIComponent(JSON.stringify({ text })))) with '+' '/' '=' made url-safe.
        let c = decode_envelope(&envelope(r#"{"text":"Café à 9h, très bien é"}"#));
        assert_eq!(c.text.as_deref(), Some("Café à 9h, très bien é"));
    }

    #[test]
    fn media_polls_and_cards_are_worded_in_french_without_emoji() {
        let photo = decode_envelope(&envelope(r#"{"text":"Vue du lac","media":{"media_id":"m1","kind":"image","name":"lac.jpg"}}"#));
        assert_eq!(photo.summary(), "Photo : Vue du lac");
        assert_eq!(photo.body(), "Photo\nVue du lac");
        let voice = decode_envelope(&envelope(r#"{"text":"","media":{"media_id":"m2","kind":"audio","voice":true}}"#));
        assert_eq!(voice.summary(), "Message vocal");
        assert_eq!(voice.body(), "Message vocal");
        let file = decode_envelope(&envelope(r#"{"text":"","media":{"media_id":"m3","kind":"file","name":"Budget 2026.xlsx"}}"#));
        assert_eq!(file.summary(), "Document : Budget 2026.xlsx");
        let unnamed = decode_envelope(&envelope(r#"{"media":{"media_id":"m4"}}"#));
        assert_eq!(unnamed.summary(), "Document");
        let video = decode_envelope(&envelope(r#"{"media":{"media_id":"m5","kind":"video"}}"#));
        assert_eq!(video.summary(), "Vidéo");
        let poll = decode_envelope(&envelope(r#"{"text":"On mange où ?","poll":{"question":"On mange où ?","options":["A","B"]}}"#));
        assert_eq!(poll.summary(), "Sondage : On mange où ?");
        assert_eq!(poll.body(), "Sondage : On mange où ?", "the question is not repeated as text");
        let card = decode_envelope(&envelope(r#"{"text":"voir","card":{"kind":"event"}}"#));
        assert_eq!(card.summary(), "Carte Kubuno");
        assert_eq!(card.body(), "Carte Kubuno\nvoir");
    }

    #[test]
    fn a_media_object_without_an_id_is_not_an_attachment() {
        let c = decode_envelope(&envelope(r#"{"text":"salut","media":{"kind":"image"}}"#));
        assert!(c.media.is_none());
        assert_eq!(c.summary(), "salut");
    }

    #[test]
    fn old_messages_are_plain_base64_text() {
        let c = decode_envelope("SGVsbG8gd29ybGQ");
        assert_eq!(c.text.as_deref(), Some("Hello world"));
        // A JSON value that is not an object is text too, not an envelope.
        assert_eq!(decode_envelope(&envelope("123")).text.as_deref(), Some("123"));
    }

    #[test]
    fn unreadable_envelopes_are_empty_and_say_so_in_a_bubble() {
        for bad in ["", "%%%", "   "] {
            let c = decode_envelope(bad);
            assert_eq!(c, Content::default(), "{bad:?}");
            assert_eq!(c.summary(), "");
            assert_eq!(c.body(), "Message non pris en charge");
        }
        // An object with nothing this app knows.
        assert_eq!(decode_envelope(&envelope(r#"{"reaction":"x"}"#)).body(), "Message non pris en charge");
    }

    #[test]
    fn the_conversation_list_response_becomes_rows() {
        // Shaped like the module's `ConversationSummary` (chat/server/src/models/conversation.rs).
        let json = format!(
            r#"{{ "conversations": [
              {{ "conversation": {{ "id": "c1", "conv_type": "direct", "name": null, "description": null, "avatar_path": null,
                                  "user_a_id": "u1", "user_b_id": "u2", "created_by": "u1", "created_at": "2026-10-01T08:00:00Z",
                                  "updated_at": "2026-10-19T09:42:10.123456Z", "is_meeting": false, "meeting_settings": {{}} }},
                 "unread_count": 3, "is_unread": true, "member_count": 2, "is_pinned": false, "is_archived": false,
                 "is_favorite": true, "muted_until": null,
                 "other_user": {{ "id": "u2", "display_name": "Alice Nguyen", "username": "alice", "avatar_url": null }},
                 "last_message": {{ "id": "m9", "sender_id": "u2", "message_type": "text",
                                   "encrypted_data": "{}", "created_at": "2026-10-19T09:42:00.5Z" }} }},
              {{ "conversation": {{ "id": "c2", "conv_type": "group", "name": "Équipe Design", "created_at": "2026-09-01T08:00:00Z",
                                  "updated_at": "2026-10-18T08:15:00Z" }},
                 "unread_count": 0, "is_unread": false, "member_count": 5, "is_pinned": true, "is_archived": false,
                 "is_favorite": false, "other_user": null, "last_message": null }},
              {{ "conversation": {{ "id": "c3", "conv_type": "direct", "created_at": "2026-09-01T08:00:00Z", "updated_at": "2026-10-10T08:00:00Z" }},
                 "other_user": {{ "id": "u3", "display_name": null, "username": "thomas" }},
                 "last_message": {{ "id": "m1", "sender_id": "u1", "message_type": "deleted", "encrypted_data": "", "created_at": "2026-10-10T08:00:00Z" }} }}
            ] }}"#,
            envelope(r#"{"text":"D'accord, on se voit demain à 9h devant le café"}"#)
        );
        let rows: Vec<Conversation> = serde_json::from_str::<ConversationsResponse>(&json).expect("json").conversations.into_iter().map(Conversation::from).collect();
        assert_eq!(rows.len(), 3);

        let alice = &rows[0];
        assert_eq!(alice.peer_id.as_deref(), Some("u2"), "a direct row knows its other person");
        assert_eq!((alice.id.as_str(), alice.title.as_str()), ("c1", "Alice Nguyen"), "a direct row is titled by the other party");
        assert!(!alice.is_group && alice.unread() && !alice.is_pinned);
        assert_eq!((alice.unread_count, alice.member_count), (3, 2));
        let last = alice.last.as_ref().expect("last message");
        assert_eq!((last.sender_id.as_str(), last.summary.as_str()), ("u2", "D'accord, on se voit demain à 9h devant le café"));
        assert_eq!(alice.activity_ms, parse_rfc3339_ms("2026-10-19T09:42:00.5Z").expect("stamp"), "the last message sets the activity");

        let team = &rows[1];
        assert_eq!(team.title, "Équipe Design");
        assert!(team.is_group && team.is_pinned && !team.unread());
        assert!(team.last.is_none());
        assert_eq!(team.activity_ms, parse_rfc3339_ms("2026-10-18T08:15:00Z").expect("stamp"), "no message: the conversation's own update time");

        let thomas = &rows[2];
        assert_eq!(thomas.title, "thomas", "no display name: the username");
        assert_eq!(thomas.last.as_ref().map(|l| l.summary.as_str()), Some(DELETED_TEXT));
    }

    #[test]
    fn a_nameless_group_is_still_titled() {
        let json = r#"{ "conversations": [ { "conversation": { "id": "c9", "conv_type": "channel", "name": "  ", "updated_at": "2026-10-01T00:00:00Z" } } ] }"#;
        let rows: Vec<Conversation> = serde_json::from_str::<ConversationsResponse>(json).expect("json").conversations.into_iter().map(Conversation::from).collect();
        assert_eq!(rows[0].title, "Conversation");
        assert!(rows[0].is_group);
    }

    #[test]
    fn members_are_named_by_display_name_then_username_then_id() {
        let json = r#"{ "conversation": { "id": "c1" }, "members": [
            { "user_id": "u1", "role": "owner", "joined_at": "2026-10-01T00:00:00Z", "display_name": "Alice Nguyen", "username": "alice", "avatar_url": null },
            { "user_id": "u2", "role": "member", "joined_at": "2026-10-01T00:00:00Z", "display_name": null, "username": "marc", "avatar_url": null },
            { "user_id": "0123456789abcdef", "role": "member" } ] }"#;
        let members: Vec<Member> = serde_json::from_str::<DetailResponse>(json).expect("json").members.into_iter().map(Member::from).collect();
        assert_eq!(members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Alice Nguyen", "marc", "01234567"]);
    }

    fn message_json(id: &str, sender: &str, at: &str, text: &str) -> String {
        format!(
            r#"{{ "id": "{id}", "conversation_id": "c1", "sender_id": "{sender}", "encrypted_data": "{}", "message_type": "text",
                 "media_meta": null, "reply_to_id": null, "status": "sent", "edited_at": null, "deleted_at": null, "nonce": "n{id}",
                 "sequence_num": 1, "created_at": "{at}", "is_pinned": false }}"#,
            envelope(&format!(r#"{{"text":"{text}"}}"#))
        )
    }

    #[test]
    fn a_message_page_is_reversed_to_oldest_first() {
        // The module sends the newest first.
        let json = format!(
            r#"{{ "messages": [ {}, {}, {} ], "reactions": [] }}"#,
            message_json("m3", "u2", "2026-10-19T09:42:00Z", "troisième"),
            message_json("m2", "u1", "2026-10-19T09:31:00Z", "deuxième"),
            message_json("m1", "u2", "2026-10-19T09:30:00Z", "premier")
        );
        let page = page_of(serde_json::from_str(&json).expect("json"));
        assert_eq!(page.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m2", "m3"]);
        assert_eq!(page.messages[0].body(), "premier");
        assert_eq!(page.messages[2].sender_id, "u2");
        assert!(page.messages[0].created_ms < page.messages[1].created_ms);
        assert!(!page.full, "three messages do not fill a page");
    }

    #[test]
    fn a_full_page_means_there_may_be_older_messages() {
        let one = message_json("m", "u1", "2026-10-19T09:30:00Z", "x");
        let json = format!(r#"{{ "messages": [ {} ] }}"#, vec![one; PAGE_SIZE].join(","));
        assert!(page_of(serde_json::from_str(&json).expect("json")).full);
        let json = format!(r#"{{ "messages": [ {} ] }}"#, vec![message_json("m", "u1", "2026-10-19T09:30:00Z", "x"); PAGE_SIZE - 1].join(","));
        assert!(!page_of(serde_json::from_str(&json).expect("json")).full);
    }

    #[test]
    fn base64url_encodes_unpadded_with_the_url_alphabet() {
        // RFC 4648 vectors (unpadded), one for each remainder of the input length.
        assert_eq!(base64url_encode(b""), "");
        assert_eq!(base64url_encode(b"f"), "Zg");
        assert_eq!(base64url_encode(b"fo"), "Zm8");
        assert_eq!(base64url_encode(b"foo"), "Zm9v");
        assert_eq!(base64url_encode(b"foob"), "Zm9vYg");
        assert_eq!(base64url_encode(b"fooba"), "Zm9vYmE");
        assert_eq!(base64url_encode(b"foobar"), "Zm9vYmFy");
        // '>>>' and '???' differ from the standard alphabet only by '+' '/' against '-' '_'.
        assert_eq!(base64url_encode(b">>>"), "Pj4-");
        assert_eq!(base64url_encode(b"???"), "Pz8_");
        // The independent fixture encoder above agrees on every length, and the decoder reads the result back.
        for len in 0..40 {
            let text: String = (0..len).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect();
            assert_eq!(base64url_encode(text.as_bytes()), envelope(&text), "length {len}");
            assert_eq!(base64_decode(&base64url_encode(text.as_bytes())), Some(text.into_bytes()));
        }
    }

    #[test]
    fn a_text_message_is_written_like_the_web_client_writes_it() {
        // `btoa(JSON.stringify({ text: "hi" }))`, made url-safe and unpadded.
        assert_eq!(encode_text_envelope("hi"), "eyJ0ZXh0IjoiaGkifQ");
        // What the web writes is read back by the same decoder every client uses, whatever the text holds.
        for text in ["Salut !", "Café à 9h, très bien é", "une \"citation\" et un \\ antislash", "ligne 1\nligne 2", "日本語 et émoji 👍"] {
            let c = decode_envelope(&encode_text_envelope(text));
            assert_eq!(c.text.as_deref(), Some(text), "{text:?}");
            assert!(c.media.is_none() && c.poll.is_none() && !c.has_card);
            assert_eq!(c.body(), text);
        }
        // It is an envelope (an object with only `text`): nothing else rides along.
        let raw = base64_decode(&encode_text_envelope("x")).expect("base64");
        assert_eq!(String::from_utf8(raw).expect("utf8"), r#"{"text":"x"}"#);
        // The encoding never uses the padding or the standard alphabet's symbols.
        assert!(!encode_text_envelope("???>>>~~~").contains(['=', '+', '/']));
    }

    #[test]
    fn a_nonce_is_unique_and_fits_the_modules_column() {
        let (a, b) = (new_nonce(), new_nonce());
        assert_ne!(a, b);
        assert!(a.len() <= 64 && !a.is_empty(), "the module keeps it in a VARCHAR(64)");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    }

    #[test]
    fn a_send_posts_the_envelope_and_the_nonce_to_the_conversation() {
        let req = send_request("c1", "Bonjour", "n-1", None);
        assert_eq!(req.method, kubuno_mobile_account::Method::POST);
        assert_eq!(req.path, "/api/v1/chat/conversations/c1/messages");
        assert!(req.authenticated && req.query.is_empty());
        assert_eq!(req.idempotency_key.as_deref(), Some("n-1"), "the nonce is the idempotency key, so a transient failure may be replayed");
        assert!(req.is_replayable());
        // The wire body, as the module's `SendMessageDto` reads it: the envelope and the nonce (no message_type).
        let body = send_body("Bonjour", "n-1", None);
        assert_eq!(body["nonce"], "n-1");
        assert_eq!(body["encrypted_data"], encode_text_envelope("Bonjour"));
        assert_eq!(body.as_object().map(Map::len), Some(2));
        assert_eq!(decode_envelope(body["encrypted_data"].as_str().expect("string")).text.as_deref(), Some("Bonjour"));
        // And the request really carries that body.
        let debug = format!("{:?}", req.body);
        assert!(debug.contains(&encode_text_envelope("Bonjour")) && debug.contains("n-1"), "{debug}");
    }

    #[test]
    fn marking_read_posts_the_newest_message_id() {
        let req = mark_read_request("c1", "0b9f3c1e-0000-4000-8000-000000000001");
        assert_eq!(req.method, kubuno_mobile_account::Method::POST);
        assert_eq!(req.path, "/api/v1/chat/conversations/c1/read");
        assert!(req.authenticated && req.query.is_empty());
        let debug = format!("{:?}", req.body);
        assert!(debug.contains("up_to_message_id") && debug.contains("0b9f3c1e-0000-4000-8000-000000000001"), "{debug}");
        assert!(req.idempotency_key.is_none());
    }

    #[test]
    fn a_conversation_with_no_message_is_read_by_clearing_its_unread_mark() {
        let req = clear_unread_mark_request("c1");
        assert_eq!(req.method, kubuno_mobile_account::Method::PATCH);
        assert_eq!(req.path, "/api/v1/chat/conversations/c1/member-settings");
        assert!(req.authenticated && req.query.is_empty() && req.idempotency_key.is_none());
        let debug = format!("{:?}", req.body);
        assert!(debug.contains("mark_unread") && debug.contains("false") && !debug.contains("true"), "{debug}");
    }

    #[test]
    fn the_send_response_becomes_the_message_the_module_stored() {
        // Shaped like the module's `{ "message": <row> }`, with the retry marker.
        let json = format!(
            r#"{{ "message": {{ "id": "m42", "conversation_id": "c1", "sender_id": "me", "encrypted_data": "{}", "message_type": "text",
                  "media_meta": null, "reply_to_id": null, "status": "sent", "edited_at": null, "deleted_at": null, "nonce": "n-1",
                  "sequence_num": 7, "created_at": "2026-10-20T08:15:30.25Z", "is_pinned": false }}, "duplicate": true }}"#,
            encode_text_envelope("Merci !")
        );
        let message = Message::from(serde_json::from_str::<SendResponse>(&json).expect("json").message);
        assert_eq!((message.id.as_str(), message.sender_id.as_str()), ("m42", "me"));
        assert_eq!(message.body(), "Merci !");
        assert_eq!(message.created_ms, parse_rfc3339_ms("2026-10-20T08:15:30.25Z").expect("stamp"));
        assert!(!message.deleted);
    }

    #[test]
    fn a_tombstone_reads_as_deleted_whatever_its_envelope() {
        let json = r#"{ "messages": [
            { "id": "m1", "sender_id": "u1", "encrypted_data": "", "message_type": "deleted", "created_at": "2026-10-19T09:30:00Z", "deleted_at": "2026-10-19T09:35:00Z" },
            { "id": "m2", "sender_id": "u1", "encrypted_data": "eyJ0ZXh0IjoieCJ9", "message_type": "text", "created_at": "2026-10-19T09:36:00Z", "deleted_at": "2026-10-19T09:37:00Z" } ] }"#;
        let page = page_of(serde_json::from_str(json).expect("json"));
        assert!(page.messages.iter().all(|m| m.deleted && m.body() == DELETED_TEXT));
        assert!(page.messages.iter().all(|m| m.content == Content::default()), "the original text is not kept");
    }

    // ── New conversations ─────────────────────────────────────────────────────────────────────────────────────────

    #[test]
    fn people_are_named_by_display_name_then_username() {
        let json = r#"{ "users": [ { "id": "u1", "username": "alice", "display_name": "Alice Nguyen", "avatar_url": null },
                                   { "id": "u2", "username": "marc", "display_name": " " }, { "id": "u3", "username": "zoe" } ] }"#;
        let people: Vec<Person> = serde_json::from_str::<UsersResponse>(json).expect("json").users.into_iter().map(Person::from).collect();
        assert_eq!(people.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Alice Nguyen", "marc", "zoe"]);
        assert_eq!(people[0].username, "alice");
    }

    #[test]
    fn the_directory_search_is_narrowed_to_the_unit() {
        let req = search_users_request("  ali ");
        assert_eq!(req.method, kubuno_mobile_account::Method::GET);
        assert_eq!(req.path, "/api/v1/users/search");
        assert!(req.authenticated);
        let query: Vec<(&str, &str)> = req.query.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(query, [("q", "ali"), ("limit", "50"), ("scope", "unit")]);
    }

    #[test]
    fn a_creation_body_carries_what_the_module_reads() {
        assert_eq!(create_direct_body("u2"), json!({ "conv_type": "direct", "target_user": "u2" }));
        let body = create_group_body("  Équipe Design  ", &["u2".to_string(), "u3".to_string()]);
        assert_eq!(body, json!({ "conv_type": "group", "name": "Équipe Design", "member_ids": ["u2", "u3"] }));
        let long = "x".repeat(GROUP_NAME_MAX + 20);
        assert_eq!(create_group_body(&long, &[])["name"].as_str().map(|n| n.chars().count()), Some(GROUP_NAME_MAX));
    }

    #[test]
    fn searching_and_creating_go_through_the_real_client() {
        use crate::testing::{block_on, serve, test_session};
        let _ui = crate::testing::ui_lock();
        let mock = serve(|req| match (req.method.as_str(), req.path()) {
            ("GET", "/api/v1/users/search") => (200, r#"{ "users": [ { "id": "u2", "username": "alice", "display_name": "Alice Nguyen" } ] }"#.into()),
            ("POST", "/api/v1/chat/conversations") if req.json()["conv_type"] == "group" => (200, r#"{ "conversation": { "id": "g1" } }"#.into()),
            ("POST", "/api/v1/chat/conversations") => (200, r#"{ "conversation": { "id": "c1" } }"#.into()),
            _ => (404, "{}".into()),
        });
        let api = test_session(&mock.base).api;
        let (found, direct, group) = block_on(async move {
            let found = search_users(&api, "ali").await;
            let direct = create_direct(&api, "u2").await;
            let group = create_group(&api, "Équipe", &["u2".to_string()]).await;
            (found, direct, group)
        });
        assert_eq!(found.expect("search").first().map(|p| p.name.as_str()), Some("Alice Nguyen"));
        assert_eq!(direct.expect("direct"), "c1");
        assert_eq!(group.expect("group"), "g1");
        let seen = mock.seen();
        assert_eq!(seen[0].query(), "q=ali&limit=50&scope=unit");
        assert!(seen.iter().all(|s| s.bearer && s.device_key));
        assert_eq!(seen[1].json()["target_user"], "u2");
        assert_eq!(seen[2].json()["member_ids"], json!(["u2"]));
    }

    // ── Acting on a message ───────────────────────────────────────────────────────────────────────────────────────

    #[test]
    fn an_emoji_is_percent_encoded_in_a_path() {
        assert_eq!(percent_encode("abc-._~9"), "abc-._~9");
        assert_eq!(percent_encode("👍"), "%F0%9F%91%8D");
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn a_reply_names_the_message_it_answers() {
        let body = send_body("Oui", "n-1", Some("m-7"));
        assert_eq!(body["reply_to_id"], "m-7");
        assert_eq!(send_body("Oui", "n-1", None).as_object().map(Map::len), Some(2));
    }

    #[test]
    fn reactions_edits_and_deletions_hit_the_module_routes() {
        let add = add_reaction_request("m1", "👍");
        assert_eq!((add.method.clone(), add.path.as_str()), (kubuno_mobile_account::Method::POST, "/api/v1/chat/messages/m1/reactions"));
        assert!(format!("{:?}", add.body).contains("emoji"));
        let remove = remove_reaction_request("m1", "❤️");
        assert_eq!(remove.method, kubuno_mobile_account::Method::DELETE);
        assert_eq!(remove.path, "/api/v1/chat/messages/m1/reactions/%E2%9D%A4%EF%B8%8F");
        let edit = edit_request("m1", "Corrigé", "n-9");
        assert_eq!((edit.method.clone(), edit.path.as_str()), (kubuno_mobile_account::Method::PATCH, "/api/v1/chat/messages/m1"));
        assert!(format!("{:?}", edit.body).contains(&encode_text_envelope("Corrigé")));
    }

    #[test]
    fn the_message_calls_go_through_the_real_client() {
        use crate::testing::{block_on, serve, test_session};
        let _ui = crate::testing::ui_lock();
        let stored = format!(
            r#"{{ "message": {{ "id": "m1", "conversation_id": "c1", "sender_id": "me", "encrypted_data": "{}", "message_type": "text",
                  "edited_at": "2026-10-20T08:20:00Z", "created_at": "2026-10-20T08:15:30Z" }} }}"#,
            encode_text_envelope("Corrigé")
        );
        let mock = serve(move |req| match (req.method.as_str(), req.path()) {
            ("PATCH", "/api/v1/chat/messages/m1") => (200, stored.clone()),
            ("POST", "/api/v1/chat/messages/m1/reactions") | ("DELETE", _) => (200, r#"{ "ok": true }"#.into()),
            ("POST", "/api/v1/chat/conversations/c1/messages") => (200, r#"{ "message": { "id": "m2", "sender_id": "me", "created_at": "2026-10-20T08:16:00Z" } }"#.into()),
            _ => (404, "{}".into()),
        });
        let api = test_session(&mock.base).api;
        let results = block_on(async move {
            let edited = edit_text(&api, "m1", "Corrigé").await;
            let added = add_reaction(&api, "m1", "👍").await;
            let removed = remove_reaction(&api, "m1", "👍").await;
            let deleted = delete_message(&api, "m1").await;
            let reply = send_text(&api, "c1", "Oui", "n-1", Some("m1")).await;
            (edited, added, removed, deleted, reply)
        });
        let edited = results.0.expect("edit");
        assert_eq!((edited.body().as_str(), edited.edited), ("Corrigé", true));
        assert!(results.1.is_ok() && results.2.is_ok() && results.3.is_ok());
        assert!(results.4.is_ok());
        let seen = mock.seen();
        assert_eq!(seen[2].target, "/api/v1/chat/messages/m1/reactions/%F0%9F%91%8D");
        assert_eq!(seen[3].method, "DELETE");
        assert_eq!(seen[4].json()["reply_to_id"], "m1");
        assert!(seen.iter().all(|s| s.bearer));
    }
}
