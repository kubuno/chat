import { api, useAuthStore } from '@kubuno/sdk'
import type { KubunoDataEnvelope } from './kubunoData'

// ── Types ─────────────────────────────────────────────────────────────────────

/// The instance policy the administrator set, as far as the browser needs to
/// know it: what to offer and what to leave out. Enforcement is server-side.
export interface ChatInstanceConfig {
  allow_file_sharing:   boolean
  max_media_mb:         number
  allow_link_previews:  boolean
  /** True on a public demo instance (no link preview, GIF search or TURN). */
  demo?:                boolean
  allow_public_spaces:  boolean
  space_creation:       'everyone' | 'admins'
  space_invite_policy:  'members' | 'managers'
  default_expiry_hours: number
  /** STUN/TURN servers set by the administrator, ready for RTCPeerConnection.
   *  A TURN credential in here is minted for the caller and short-lived. */
  ice_servers:          RTCIceServer[]
}

/**
 * True when a request was refused because the meeting has been ended. The core
 * client flattens errors to `{ code, message }` at the root, so the code is
 * read there first, with the axios shape kept as a fallback for any caller
 * that bypasses the interceptor.
 */
export function isMeetingEnded(e: unknown): boolean {
  return errorCode(e) === 'MEETING_ENDED'
}

/** True when the meeting is restricted but this person may ask to be let in. */
export function isKnockRequired(e: unknown): boolean {
  return errorCode(e) === 'KNOCK_REQUIRED'
}

function errorCode(e: unknown): string | undefined {
  const err = e as { code?: string; response?: { data?: { error?: string } } }
  return err?.code ?? err?.response?.data?.error
}

export interface Conversation {
  id:          string
  conv_type:   'direct' | 'group' | 'channel'
  name:        string | null
  description: string | null
  avatar_path: string | null
  user_a_id:   string | null
  user_b_id:   string | null
  created_by:  string | null
  created_at:  string
  updated_at:  string
  is_meeting?: boolean
  meeting_settings?: MeetingSettings
  /** Set while the room belongs to a form that has not been saved yet. */
  provisional_until?: string | null
  /** `<module>:<id>` of whatever owns this room's title, when something does. */
  linked_ref?: string | null
}

/** What a host decided about a meeting, ahead of it. Every field is enforced -
 *  the first two by the meeting page (the media is peer-to-peer), the last two
 *  by the server. See `MeetingSettingsDialog`. */
export interface MeetingSettings {
  host_management:    boolean
  allow_screen_share: boolean
  allow_reactions:    boolean
  allow_messages:     boolean
  host_joins_first:   boolean
  /** `open`: whoever holds the link walks in. `trusted`: only people the host
   *  put in the room - anyone else asks, when `allow_knocking` is on. */
  access_type:        'open' | 'trusted'
  allow_knocking:     boolean
  /** May a guest launch an in-meeting activity, or only the host? */
  allow_participant_activities: boolean
  /** May another module obtain the meeting's audio and video? */
  allow_media_capture:          boolean
  /** Start recording as soon as someone who may record is in the room. */
  auto_record:                  boolean
}

/** Someone waiting to be let into a restricted meeting. */
export interface MeetingKnock {
  user_id:      string
  requested_at: string
}

export interface OtherUser {
  id:           string
  display_name: string | null
  username:     string
  avatar_url:   string | null
}

export interface ConvMember {
  user_id:      string
  role:         string
  joined_at:    string
  display_name: string | null
  username:     string
  avatar_url:   string | null
}

export interface ConversationSummary {
  conversation:  Conversation
  unread_count:  number
  /** Anything past last_read_at - true as well when the user marked it unread by hand. */
  is_unread:     boolean
  member_count:  number
  is_pinned:     boolean
  is_archived:   boolean
  is_favorite:   boolean
  muted_until:   string | null
  other_user:    OtherUser | null
  /** Newest message the caller may see, for a per-row preview (same envelope as in the list). */
  last_message:  LastMessagePreview | null
}

export interface LastMessagePreview {
  id:             string
  sender_id:      string
  message_type:   string
  encrypted_data: string
  created_at:     string
}

export interface Message {
  id:              string
  conversation_id: string
  sender_id:       string
  encrypted_data:  string
  message_type:    string
  media_meta:      Record<string, unknown> | null
  reply_to_id:     string | null
  status:          'sent' | 'delivered' | 'read'
  edited_at:       string | null
  deleted_at:      string | null
  nonce:           string
  created_at:      string
  is_pinned?:      boolean
  pinned_at?:      string | null
}

export interface ReactionLite {
  message_id: string
  user_id:    string
  emoji:      string
}

// Media descriptor carried inside a message's encrypted envelope (never seen
// by the server in clear - key/iv let the recipient decrypt the uploaded blob).
export interface MediaPayload {
  media_id:  string
  key:       string   // base64url AES-GCM key
  iv:        string   // base64url IV
  mime:      string
  name:      string
  size:      number
  // 'sticker' and 'gif' are rendered bare (no bubble) but travel as regular
  // encrypted media; the server-side message_type stays 'image' for them.
  kind:      'image' | 'video' | 'audio' | 'file' | 'sticker' | 'gif'
  width?:    number
  height?:   number
  duration?: number   // seconds (audio/video)
  voice?:    boolean  // true → voice message (recorded clip)
  waveform?: number[] // normalized peaks [0..1] for voice rendering
}

// A GIF as returned by the server-side GIPHY proxy (the API key never reaches
// the browser; `url` is fetched back through /chat/gifs/fetch before sending).
export interface GifResult {
  id:      string
  title:   string
  preview: string
  url:     string
  width:   number
  height:  number
}

export interface PollPayload { question: string; options: string[] }

// Decoded message (after client-side decryption)
export interface DecodedMessage extends Message {
  plaintext: string | null         // null if decryption failed or not available
  media?:    MediaPayload | null    // present for media messages
  poll?:     PollPayload | null     // present for poll messages
  card?:     KubunoDataEnvelope | null  // cross-module data card (pasted JSON envelope)
  reactions?: { emoji: string; user_id: string }[]  // aggregated client-side
}

export interface PreKeyBundle {
  user_id:             string
  identity_key_pub:    string
  fingerprint:         string
  signed_prekey_id:    number
  signed_prekey_pub:   string
  signed_prekey_sig:   string
  one_time_prekey_id:  number | null
  one_time_prekey_pub: string | null
  opk_count:           number
}

export interface KeyStatus {
  opk_count:     number
  needs_refill:  boolean
  min_threshold: number
}

// ── Conversations ─────────────────────────────────────────────────────────────

export const chatApi = {
  listConversations: () =>
    api.get<{ conversations: ConversationSummary[] }>('/chat/conversations').then(r => r.data.conversations),

  createDirect: (targetUserId: string) =>
    api.post<{ conversation: Conversation }>('/chat/conversations', {
      conv_type: 'direct',
      target_user: targetUserId,
    }).then(r => r.data.conversation),

  createGroup: (name: string, memberIds: string[]) =>
    api.post<{ conversation: Conversation }>('/chat/conversations', {
      conv_type: 'group',
      name,
      member_ids: memberIds,
    }).then(r => r.data.conversation),

  // A space is a public channel: discoverable in /channels/browse, open join.
  createSpace: (name: string, memberIds: string[] = []) =>
    api.post<{ conversation: Conversation }>('/chat/conversations', {
      conv_type: 'channel',
      name,
      member_ids: memberIds,
    }).then(r => r.data.conversation),

  // Meeting room = open-join group conversation (scheduled video meetings).
  //
  // `provisional` asks for a room that belongs to a form still being written:
  // it stays out of everyone's meeting list and goes away on its own unless the
  // form says it was saved. See the three calls below.
  createMeeting: (name: string, memberIds: string[] = [], provisional = false) =>
    api.post<{ conversation: Conversation }>('/chat/conversations', {
      conv_type: 'group', name, member_ids: memberIds, is_meeting: true,
      ...(provisional ? { provisional: true } : {}),
    }).then(r => r.data.conversation),

  /** The form holding this draft room is still open - push its deadline back. */
  keepProvisional: (convId: string) =>
    api.post(`/chat/conversations/${convId}/provisional/keep`).then(() => undefined),

  /** The form was saved: the room stops being a draft and becomes a real one. */
  confirmProvisional: (convId: string) =>
    api.post(`/chat/conversations/${convId}/provisional/confirm`).then(() => undefined),

  /** The call was taken off the form, or the form was thrown away. */
  dropProvisional: (convId: string) =>
    api.delete<{ deleted: boolean }>(`/chat/conversations/${convId}/provisional`)
      .then(r => r.data.deleted),

  updateMeetingSettings: (convId: string, settings: MeetingSettings) =>
    api.patch<{ meeting_settings: MeetingSettings }>(`/chat/conversations/${convId}/meeting-settings`, settings)
      .then(r => r.data.meeting_settings),

  /** "Let me in." Idempotent: asking twice is asking once. */
  knock: (convId: string) =>
    api.post<{ status: string }>(`/chat/conversations/${convId}/knock`).then(r => r.data.status),

  /** Who is waiting (host), or - with `me` - where my own request stands. */
  listKnocks: (convId: string) =>
    api.get<{ knocks: MeetingKnock[] }>(`/chat/conversations/${convId}/knocks`).then(r => r.data.knocks),

  /** Where my own request stands, and whether I may still ask at all. */
  myKnock: (convId: string) =>
    api.get<{ status: string | null; exhausted: boolean }>(`/chat/conversations/${convId}/knocks?me=true`)
      .then(r => r.data),

  decideKnock: (convId: string, userId: string, admit: boolean) =>
    api.post<{ ok: boolean }>(`/chat/conversations/${convId}/knocks/${userId}`, { admit }).then(r => r.data),

  joinMeeting: (convId: string) =>
    api.post<{ ok: boolean }>(`/chat/conversations/${convId}/join`).then(r => r.data),

  getConversation: (id: string) =>
    api.get<{ conversation: Conversation; members: ConvMember[] }>(
      `/chat/conversations/${id}`
    ).then(r => r.data),

  updateConversation: (id: string, data: { name?: string; description?: string }) =>
    api.patch<{ conversation: Conversation }>(`/chat/conversations/${id}`, data).then(r => r.data.conversation),

  leaveConversation: (id: string) =>
    api.post(`/chat/conversations/${id}/leave`),

  updateMemberSettings: (id: string, settings: {
    pin?:         boolean
    archive?:     boolean
    favorite?:    boolean
    mute_until?:  string   // ISO date
    unmute?:      boolean
    mark_unread?: boolean
  }) => api.patch(`/chat/conversations/${id}/member-settings`, settings),

  clearMessages: (id: string) =>
    api.post(`/chat/conversations/${id}/clear`),

  addMembers: (id: string, userIds: string[]) =>
    api.post(`/chat/conversations/${id}/members`, { user_ids: userIds }),

  removeMember: (convId: string, userId: string) =>
    api.delete(`/chat/conversations/${convId}/members/${userId}`),

  // ── Messages ────────────────────────────────────────────────────────────────

  listMessages: (convId: string, limit?: number, before?: string) =>
    api.get<{ messages: Message[]; reactions?: ReactionLite[] }>(`/chat/conversations/${convId}/messages`, {
      params: { limit, before },
    }).then(r => r.data),

  getPinned: (convId: string) =>
    api.get<{ messages: Message[] }>(`/chat/conversations/${convId}/pinned`).then(r => r.data.messages),

  pinMessage: (msgId: string) =>
    api.post<{ message: Message }>(`/chat/messages/${msgId}/pin`).then(r => r.data.message),

  votePoll: (msgId: string, optionIndex: number) =>
    api.post<{ counts: Record<string, number>; my_vote: number }>(`/chat/messages/${msgId}/vote`, { option_index: optionIndex }).then(r => r.data),

  getPoll: (msgId: string) =>
    api.get<{ counts: Record<string, number>; my_vote: number | null }>(`/chat/messages/${msgId}/poll`).then(r => r.data),

  // Instance policy, as the server lets the browser see it. Used only to hide
  // what the server would refuse anyway - every flag is enforced server-side.
  getConfig: () =>
    api.get<ChatInstanceConfig>('/chat/config').then(r => r.data),

  unfurl: (url: string) =>
    api.get<{ url: string; title: string | null; description: string | null; image: string | null; site_name?: string | null }>(
      '/chat/unfurl', { params: { url } }
    ).then(r => r.data),

  // GIF search - proxied by the module (GIPHY key stays server-side). `enabled`
  // is false when no key is configured, in which case the GIF tab is hidden.
  // Public spaces (channels) discovery - powers the "browse spaces" page.
  browseChannels: (q = '', joined = false) =>
    api.get<{ channels: { id: string; name: string | null; description: string | null; created_at: string; member_count: number; is_member: boolean }[] }>(
      '/chat/channels/browse', { params: { q, joined } }
    ).then(r => r.data.channels),

  gifStatus: () =>
    api.get<{ enabled: boolean; provider: string }>('/chat/gifs/status').then(r => r.data),

  searchGifs: (q: string, limit = 24, offset = 0, lang?: string) =>
    api.get<{ gifs: GifResult[] }>('/chat/gifs/search', { params: { q, limit, offset, lang } })
      .then(r => r.data.gifs),

  // Pull the GIF bytes back through the module so they can be encrypted and
  // uploaded like any other media (the recipient never contacts GIPHY).
  fetchGif: (url: string) =>
    api.get<Blob>('/chat/gifs/fetch', { params: { url }, responseType: 'blob' }).then(r => r.data),

  // Ends a meeting for everyone: the room is closed on the server, so a client
  // that missed the direct signal still leaves and nobody walks back in.
  endMeeting: (convId: string) =>
    api.post<{ ok: boolean }>(`/chat/conversations/${convId}/end-meeting`).then(r => r.data),

  // How the audio and video of a call were rated, asked once it is left.
  rateCall: (convId: string, rating: number) =>
    api.post(`/chat/conversations/${convId}/call-rating`, { rating }),

  getReadState: (convId: string) =>
    api.get<{ members: { user_id: string; last_read_message_id: string | null; last_read_at: string }[] }>(
      `/chat/conversations/${convId}/read-state`
    ).then(r => r.data.members),

  sendMessage: (convId: string, payload: {
    encrypted_data:  string
    nonce:           string
    message_type?:   string
    media_meta?:     Record<string, unknown>
    reply_to_id?:    string
    ephemeral_key?:  string
    sender_ik_pub?:  string
    ratchet_header?: string
    used_opk_id?:    string
    scheduled_at?:    string   // ISO - future send
    expires_in_secs?: number   // ephemeral TTL
  }) =>
    api.post<{ message: Message }>(`/chat/conversations/${convId}/messages`, payload)
      .then(r => r.data.message),

  editMessage: (msgId: string, encrypted_data: string, nonce: string) =>
    api.patch<{ message: Message }>(`/chat/messages/${msgId}`, { encrypted_data, nonce })
      .then(r => r.data.message),

  deleteMessage: (msgId: string) =>
    api.delete(`/chat/messages/${msgId}`),

  markRead: (convId: string, upToMessageId: string) =>
    api.post(`/chat/conversations/${convId}/read`, { up_to_message_id: upToMessageId }),

  addReaction: (msgId: string, emoji: string) =>
    api.post(`/chat/messages/${msgId}/reactions`, { emoji }),

  removeReaction: (msgId: string, emoji: string) =>
    api.delete(`/chat/messages/${msgId}/reactions/${encodeURIComponent(emoji)}`),

  // ── Keys ────────────────────────────────────────────────────────────────────

  registerKeys: (payload: {
    identity_key_pub: string
    fingerprint:      string
    signed_prekey:    { id: number; public_key: string; signature: string }
    one_time_prekeys: { id: number; public_key: string }[]
  }) => api.post('/chat/keys/register', payload),

  getPreKeyBundle: (userId: string) =>
    api.get<PreKeyBundle>(`/chat/keys/${userId}`).then(r => r.data),

  uploadOneTimePrekeys: (keys: { id: number; public_key: string }[]) =>
    api.post<{ inserted: number; remaining: number }>('/chat/keys/one-time', {
      one_time_prekeys: keys,
    }).then(r => r.data),

  getKeyStatus: () =>
    api.get<KeyStatus>('/chat/keys/status').then(r => r.data),

  // ── Présence ────────────────────────────────────────────────────────────────

  getPresence: (userId: string) =>
    api.get<{ presence: { status: string; custom_status: string | null; manual_status: string | null; last_seen_at: string } }>(
      `/chat/presence/${userId}`
    ).then(r => r.data.presence),

  updatePresence: (status: string, customStatus?: string) =>
    api.patch('/chat/presence', { status, custom_status: customStatus }),

  // ── Médias ──────────────────────────────────────────────────────────────────

  uploadMedia: (file: File) => {
    const form = new FormData()
    form.append('file', file)
    return api.post<{ media_id: string; content_type: string }>('/chat/media/upload', form, {
      headers: { 'Content-Type': 'multipart/form-data' },
    }).then(r => r.data)
  },

  // Fetch the encrypted blob with auth (axios attaches the bearer); the caller
  // decrypts it client-side. A plain <img src> can't be used because the proxy
  // needs the Authorization header.
  downloadMedia: (mediaId: string) =>
    api.get<ArrayBuffer>(`/chat/media/${mediaId}`, { responseType: 'arraybuffer' }).then(r => r.data),

  getMediaUrl: (mediaId: string) => `/api/v1/chat/media/${mediaId}`,
}

/**
 * Drop a draft room from a page that is on its way out.
 *
 * Not the usual client: on `pagehide` the browser cancels requests still in
 * flight, and this one has to outlive the page - which is what `keepalive` is
 * for. A same-origin keepalive fetch can carry headers, so the bearer is read
 * synchronously from the auth store (no cookie is involved any more); with no
 * token there is nothing to authenticate with and the call is skipped.
 *
 * Best effort, and deliberately so: a page can also be killed, lose the network
 * or crash, and none of those send anything. The room's own deadline is what
 * actually guarantees it goes away - this only makes it immediate in the common
 * case of a reload or a closed tab.
 */
export function dropProvisionalOnUnload(convId: string): void {
  const token = useAuthStore.getState().accessToken
  if (!token) return
  try {
    void fetch(`/api/v1/chat/conversations/${convId}/provisional`, {
      method:      'DELETE',
      headers:     { Authorization: `Bearer ${token}` },
      credentials: 'same-origin',
      keepalive:   true,
    }).catch(() => { /* the sweep is the backstop */ })
  } catch { /* idem */ }
}
