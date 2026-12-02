//! Domain types and normalizers, ported from `*.types.ts`,
//! `chats.store.ts::normalizeChat` and `message-normalizer.ts`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Label shown instead of an end-to-end encrypted message this device cannot
/// open (`crate::e2ee`): sent before it registered, or its room key has not
/// arrived yet.
pub const ENCRYPTED_LABEL: &str = "ข้อความที่เข้ารหัส";

/// A Megolm envelope from the mobile app's E2EE (`{"alg":"pinto.megolm.v1",...}`).
pub fn is_encrypted_envelope(content: &str) -> bool {
    let t = content.trim_start();
    t.starts_with("{\"alg\":\"pinto.megolm")
        || (t.starts_with('{')
            && serde_json::from_str::<Value>(t).is_ok_and(|v| {
                v.get("alg")
                    .and_then(Value::as_str)
                    .is_some_and(|a| a.starts_with("pinto.megolm"))
            }))
}

/// A reply to someone's Note from the phone:
/// `<!--note_reply:{noteId}:{noteUserId}:{urlencoded note text}-->{reply}`.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteReply {
    pub note_text: String,
    pub reply: String,
}

/// `NoteReplyData.parse` from the mobile app.
pub fn note_reply(content: &str) -> Option<NoteReply> {
    let start = content.find("<!--")?;
    let end = content[start..].find("-->")? + start;
    let inner = content[start + 4..end].trim();
    let rest = inner
        .strip_prefix("note_reply")?
        .trim_start()
        .strip_prefix(':')?;
    let mut parts = rest.splitn(3, ':');
    let (_note, _user, text) = (parts.next()?, parts.next()?, parts.next()?);
    let text = text.trim();
    let note_text = urlencoding::decode(text)
        .map(|t| t.into_owned())
        .unwrap_or_else(|_| text.to_string());
    let reply = format!("{}{}", &content[..start], &content[end + 3..])
        .trim()
        .to_string();
    Some(NoteReply { note_text, reply })
}

/// Chat-list and notification text for a message body.
pub fn preview_text(content: &str) -> String {
    if is_encrypted_envelope(content) {
        ENCRYPTED_LABEL.to_string()
    } else if let Some(n) = note_reply(content) {
        format!("ตอบกลับโน้ต: {}", n.reply)
    } else {
        content.to_string()
    }
}

/// One stored form for every timestamp: UTC with milliseconds and `Z`.
/// SQLite orders messages by comparing these strings, so a server time in
/// `+07:00` next to a local one in `Z` sorted out of place (a message just
/// sent landed above older ones). Unparseable input is kept as it is.
pub fn normalize_time(s: &str) -> String {
    let t = parse_time(s);
    if t == DateTime::<Utc>::UNIX_EPOCH && !s.starts_with("1970") {
        return s.to_string();
    }
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Parses the timestamps the API and SQLite hand back. Unparseable values
/// sort as the epoch rather than panicking.
pub fn parse_time(s: &str) -> DateTime<Utc> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return t.with_timezone(&Utc);
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return t.and_utc();
        }
    }
    DateTime::<Utc>::UNIX_EPOCH
}

// ---- JSON helpers -------------------------------------------------------

pub(crate) fn s(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn path(v: &Value, keys: &[&str]) -> Option<String> {
    let mut cur = v;
    for k in &keys[..keys.len() - 1] {
        cur = cur.get(*k)?;
    }
    s(cur, keys[keys.len() - 1])
}

fn b(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn i(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

// ---- Users --------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UserProfile {
    pub user_id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub profile_image: Option<String>,
    /// Official (verified) account, from user search.
    #[serde(default)]
    pub is_official: bool,
}

impl UserProfile {
    pub fn from_value(v: &Value) -> Option<Self> {
        let user_id = s(v, "user_id").or_else(|| s(v, "id"))?;
        let username = s(v, "username").unwrap_or_default();
        Some(Self {
            name: s(v, "name").unwrap_or_else(|| username.clone()),
            username,
            user_id,
            profile_image: s(v, "profile_image"),
            is_official: b(v, "is_official"),
        })
    }

    pub fn display_name(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else if !self.username.is_empty() {
            &self.username
        } else {
            "ผู้ใช้"
        }
    }
}

// ---- Chats --------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatType {
    Direct,
    Group,
}

impl ChatType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Group => "group",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s == "group" {
            Self::Group
        } else {
            Self::Direct
        }
    }
}

#[derive(Clone, Debug)]
pub struct Chat {
    pub chat_id: String,
    pub chat_type: ChatType,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub last_message_id: Option<String>,
    pub last_message_preview: Option<String>,
    pub last_message_at: Option<String>,
    pub unread_count: i64,
    pub is_pinned: bool,
    pub is_muted: bool,
    pub is_archived: bool,
    pub is_deleted: bool,
    pub created_at: Option<String>,
    pub updated_at: String,
    pub raw_json: String,
}

/// Group/chat participant parsed from `Chat.raw_json` or `GET /v1/chats/{chat_id}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatParticipant {
    pub user_id: String,
    pub name: String,
    pub username: String,
    pub avatar_url: Option<String>,
    pub role: String,
    pub is_official: bool,
}

impl Chat {
    /// `normalizeChat`: fills name, avatar and last-message fields from the
    /// nested shapes the API may return.
    pub fn from_value(v: &Value) -> Option<Self> {
        let chat_id = s(v, "chat_id").or_else(|| s(v, "id"))?;
        let participant = v
            .get("participants")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(Value::Null);

        let avatar_url = s(v, "avatar_url")
            .or_else(|| path(v, &["use_avatar", "avatar_url"]))
            .or_else(|| s(v, "avatar"))
            .or_else(|| path(&participant, &["use_avatar", "avatar_url"]))
            .or_else(|| s(&participant, "avatar"));
        let name = s(v, "name")
            .or_else(|| s(&participant, "name"))
            .or_else(|| s(&participant, "username"));
        let updated_at = s(v, "updated_at").unwrap_or_else(now_iso);

        Some(Self {
            chat_type: ChatType::parse(&s(v, "chat_type").unwrap_or_default()),
            name,
            avatar_url,
            last_message_id: s(v, "last_message_id")
                .or_else(|| path(v, &["last_message", "message_id"])),
            last_message_preview: s(v, "last_message_preview")
                .or_else(|| path(v, &["last_message", "content"]))
                .map(|p| crate::e2ee::open_text(&chat_id, &p).unwrap_or(p)),
            last_message_at: s(v, "last_message_at")
                .or_else(|| path(v, &["last_message", "created_at"]))
                .or_else(|| Some(updated_at.clone())),
            unread_count: i(v, "unread_count"),
            is_pinned: b(v, "is_pinned"),
            is_muted: b(v, "is_muted"),
            is_archived: b(v, "is_archived"),
            is_deleted: b(v, "is_deleted"),
            created_at: s(v, "created_at"),
            updated_at,
            raw_json: v.to_string(),
            chat_id,
        })
    }

    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or("ไม่ทราบชื่อ")
    }

    /// The other person in a one-to-one chat, from the stored participants.
    pub fn partner_id(&self, me: &str) -> Option<String> {
        if self.chat_type != ChatType::Direct {
            return None;
        }
        let v: Value = serde_json::from_str(&self.raw_json).ok()?;
        v.get("participants")?
            .as_array()?
            .iter()
            .filter_map(|p| s(p, "user_id"))
            .find(|id| id != me)
    }

    /// Whether the other participant in a direct chat is verified (`is_official`).
    pub fn partner_is_official(&self, me: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(&self.raw_json) else {
            return false;
        };
        if let Some(ps) = v.get("participants").and_then(Value::as_array)
            && let Some(p) = ps
                .iter()
                .find(|p| s(p, "user_id").as_deref() != Some(me))
                .or_else(|| ps.first())
        {
            return b(p, "is_official") || b(p, "is_verified");
        }
        b(&v, "is_official") || b(&v, "is_verified")
    }

    /// Whether the other participant in a direct chat is a bot (`is_bot`).
    pub fn partner_is_bot(&self, me: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(&self.raw_json) else {
            return false;
        };
        if self.chat_type != ChatType::Direct {
            return b(&v, "is_bot");
        }
        if let Some(ps) = v.get("participants").and_then(Value::as_array)
            && let Some(p) = ps
                .iter()
                .find(|p| s(p, "user_id").as_deref() != Some(me))
                .or_else(|| ps.first())
        {
            return b(p, "is_bot");
        }
        b(&v, "is_bot")
    }

    /// All participants in this chat, sorted owner -> admin -> member.
    pub fn participants(&self) -> Vec<ChatParticipant> {
        let Ok(v) = serde_json::from_str::<Value>(&self.raw_json) else {
            return Vec::new();
        };
        let Some(ps) = v.get("participants").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out: Vec<ChatParticipant> = ps
            .iter()
            .filter_map(|p| {
                let user_id = s(p, "user_id").or_else(|| s(p, "id"))?;
                let username = s(p, "username").unwrap_or_default();
                let name = s(p, "name").unwrap_or_else(|| {
                    if username.is_empty() {
                        user_id.clone()
                    } else {
                        username.clone()
                    }
                });
                let avatar_url = s(p, "avatar")
                    .or_else(|| s(p, "profile_image"))
                    .or_else(|| path(p, &["use_avatar", "avatar_url"]));
                let role = s(p, "role").unwrap_or_else(|| "member".into());
                let is_official = b(p, "is_official") || b(p, "is_verified");
                Some(ChatParticipant {
                    user_id,
                    name,
                    username,
                    avatar_url,
                    role,
                    is_official,
                })
            })
            .collect();
        out.sort_by_key(|p| match p.role.as_str() {
            "owner" => 0,
            "admin" => 1,
            _ => 2,
        });
        out
    }

    /// Whether this is a one-to-one chat with `user_id`, from the stored participants.
    pub fn is_direct_with(&self, user_id: &str) -> bool {
        self.chat_type == ChatType::Direct
            && serde_json::from_str::<Value>(&self.raw_json)
                .ok()
                .and_then(|v| v.get("participants")?.as_array().cloned())
                .is_some_and(|ps| {
                    ps.iter()
                        .any(|p| s(p, "user_id").as_deref() == Some(user_id))
                })
    }

    pub fn sort_time(&self) -> DateTime<Utc> {
        parse_time(self.last_message_at.as_deref().unwrap_or(&self.updated_at))
    }
}

// ---- Messages -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageType {
    Text,
    Image,
    File,
    System,
}

impl MessageType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::File => "file",
            Self::System => "system",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "image" => Self::Image,
            "file" => Self::File,
            "system" => Self::System,
            _ => Self::Text,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    Queued,
    Sending,
    Sent,
    Delivered,
    Read,
    Failed,
}

impl MessageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::Read => "read",
            Self::Failed => "failed",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "sending" => Self::Sending,
            "delivered" => Self::Delivered,
            "read" => Self::Read,
            "failed" => Self::Failed,
            _ => Self::Sent,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Message {
    pub message_id: String,
    pub chat_id: String,
    pub sender_id: Option<String>,
    pub content: Option<String>,
    pub message_type: MessageType,
    pub reply_to: Option<String>,
    pub media_url: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>,
    pub mime_type: Option<String>,
    pub status: MessageStatus,
    pub is_read: bool,
    /// Our idempotency key; the API calls it `client_message_id`.
    pub client_temp_id: Option<String>,
    /// Server ordering within a chat; gaps are filled with `/messages/repair`.
    pub sequence_id: Option<i64>,
    pub is_edited: bool,
    pub raw_json: Option<String>,
    pub sent_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default)]
pub struct Sender {
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

impl Message {
    /// `normalizeMessage` from the TS client.
    /// Accepts the `ChatMessage` shape from the API spec (nested `sender` and
    /// `media`, `client_message_id`, `sequence_id`, `read_by`) and the older flat one.
    pub fn from_value(raw: &Value) -> Self {
        let now = now_iso();
        let media = raw.get("media").cloned().unwrap_or(Value::Null);
        let sender_id = s(raw, "sender_id").or_else(|| path(raw, &["sender", "user_id"]));
        // Read once anyone other than the sender appears in `read_by`.
        let read_by_other = raw
            .get("read_by")
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|r| s(r, "user_id") != sender_id));
        let mut m = Self {
            message_id: s(raw, "message_id")
                .or_else(|| s(raw, "id"))
                .unwrap_or_else(new_id),
            chat_id: s(raw, "chat_id").unwrap_or_default(),
            sender_id: sender_id.clone(),
            content: s(raw, "content"),
            message_type: MessageType::parse(&s(raw, "message_type").unwrap_or_default()),
            reply_to: s(raw, "reply_to"),
            media_url: s(&media, "url").or_else(|| s(raw, "media_url")),
            file_name: s(&media, "name").or_else(|| s(raw, "file_name")),
            file_size: media
                .get("size")
                .or_else(|| raw.get("file_size"))
                .and_then(Value::as_i64),
            mime_type: s(&media, "mime_type").or_else(|| s(raw, "mime_type")),
            status: if read_by_other {
                MessageStatus::Read
            } else {
                MessageStatus::Sent
            },
            is_read: b(raw, "is_read") || read_by_other,
            client_temp_id: s(raw, "client_message_id").or_else(|| s(raw, "client_temp_id")),
            sequence_id: raw.get("sequence_id").and_then(Value::as_i64),
            is_edited: b(raw, "is_edited"),
            raw_json: Some(raw.to_string()),
            sent_at: s(raw, "sent_at"),
            created_at: s(raw, "created_at")
                .map(|t| normalize_time(&t))
                .unwrap_or_else(|| now.clone()),
            updated_at: now,
        };
        // An `encrypted` message opens here when this device holds its room key.
        crate::e2ee::open_message(&mut m);
        m
    }

    /// `createTempMessage`: the optimistic row shown while a send is in flight.
    pub fn temp(
        chat_id: &str,
        sender_id: &str,
        content: &str,
        kind: MessageType,
        reply_to: Option<String>,
    ) -> Self {
        let id = new_id();
        let now = now_iso();
        Self {
            message_id: id.clone(),
            chat_id: chat_id.to_string(),
            sender_id: Some(sender_id.to_string()),
            content: Some(content.to_string()),
            message_type: kind,
            reply_to,
            media_url: None,
            file_name: None,
            file_size: None,
            mime_type: None,
            status: MessageStatus::Sending,
            is_read: false,
            client_temp_id: Some(id),
            sequence_id: None,
            is_edited: false,
            raw_json: None,
            sent_at: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// Sender name and avatar, read from whichever field the backend used.
    pub fn sender(&self) -> Sender {
        let Some(raw) = self
            .raw_json
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
        else {
            return Sender::default();
        };
        let sender = raw.get("sender").cloned().unwrap_or(Value::Null);
        Sender {
            name: s(&sender, "name")
                .or_else(|| s(&sender, "display_name"))
                .or_else(|| s(&sender, "full_name"))
                .or_else(|| s(&raw, "sender_name")),
            avatar_url: s(&sender, "avatar_url")
                .or_else(|| s(&sender, "avatar"))
                .or_else(|| s(&sender, "profile_image"))
                .or_else(|| s(&raw, "sender_avatar_url"))
                .or_else(|| s(&raw, "sender_avatar"))
                .or_else(|| s(&raw, "sender_profile_image")),
        }
    }

    /// Unsent by its sender (`is_deleted` from the server): content is cleared.
    pub fn unsent(&self) -> bool {
        b(&self.raw(), "is_deleted")
    }

    /// The server JSON this row came from, or `{}` for local rows.
    pub fn raw(&self) -> Value {
        self.raw_json
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default()))
    }

    /// Changes fields in `raw_json`, which carries what has no column of its own
    /// (reactions, `read_by`, `forwarded_from`, `is_deleted`).
    pub fn patch_raw(&mut self, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        let mut v = self.raw();
        if let Some(obj) = v.as_object_mut() {
            f(obj);
        }
        self.raw_json = Some(v.to_string());
        self.updated_at = now_iso();
    }

    /// Unsend from the server: content goes, the bubble says it was unsent.
    pub fn mark_unsent(&mut self) {
        self.content = None;
        self.media_url = None;
        self.patch_raw(|o| {
            o.insert("is_deleted".into(), Value::Bool(true));
            o.insert("content".into(), Value::String(String::new()));
        });
    }

    pub fn apply_edit(&mut self, content: &str) {
        self.content = Some(content.to_string());
        self.is_edited = true;
        self.patch_raw(|o| {
            o.insert("content".into(), Value::String(content.to_string()));
            o.insert("is_edited".into(), Value::Bool(true));
        });
    }

    /// Reactions grouped by emoji in first-seen order: `(emoji, user ids)`.
    pub fn reactions(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        let raw = self.raw();
        for r in raw
            .get("reactions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(emoji), Some(user)) = (s(r, "emoji"), s(r, "user_id")) else {
                continue;
            };
            match out.iter_mut().find(|(e, _)| *e == emoji) {
                Some((_, users)) => users.push(user),
                None => out.push((emoji, vec![user])),
            }
        }
        out
    }

    pub fn set_reactions(&mut self, reactions: Value) {
        self.patch_raw(|o| {
            o.insert("reactions".into(), reactions);
        });
    }

    /// Readers other than the sender, from `read_by`.
    pub fn read_by_others(&self) -> Vec<String> {
        let raw = self.raw();
        let mut out: Vec<String> = Vec::new();
        for r in raw
            .get("read_by")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(u) = s(r, "user_id")
                && Some(&u) != self.sender_id.as_ref()
                && !out.contains(&u)
            {
                out.push(u);
            }
        }
        out
    }

    /// Adds `user_id` to `read_by`; false when already there.
    pub fn add_reader(&mut self, user_id: &str, at: &str) -> bool {
        if self.read_by_others().iter().any(|u| u == user_id) {
            return false;
        }
        self.patch_raw(|o| {
            let list = o
                .entry("read_by")
                .or_insert_with(|| Value::Array(Vec::new()));
            if !list.is_array() {
                *list = Value::Array(Vec::new());
            }
            if let Some(a) = list.as_array_mut() {
                a.push(serde_json::json!({ "user_id": user_id, "read_at": at }));
            }
        });
        self.is_read = true;
        self.status = MessageStatus::Read;
        true
    }

    /// Forwarded from another chat (`forwarded_from` is set).
    pub fn forwarded(&self) -> bool {
        self.raw()
            .get("forwarded_from")
            .is_some_and(|f| f.is_object() && !f.as_object().is_some_and(|o| o.is_empty()))
    }

    /// End-to-end encrypted (`message_type: encrypted` or a Megolm envelope).
    pub fn encrypted(&self) -> bool {
        is_encrypted_envelope(self.text())
            || self.raw().get("message_type").and_then(Value::as_str) == Some("encrypted")
    }

    /// Was end-to-end encrypted and opened on this device (`e2ee::open_message`).
    /// The server only holds the envelope, so it cannot be edited or forwarded.
    pub fn e2ee(&self) -> bool {
        b(&self.raw(), "e2ee")
    }

    /// Where an image message's picture is. GIFs from the phone carry no
    /// `media`: the GIF's URL is the content.
    pub fn image_url(&self) -> Option<String> {
        if self.message_type != MessageType::Image {
            return None;
        }
        self.media_url.clone().or_else(|| {
            let t = self.text().trim();
            (t.starts_with("https://") && !t.contains(char::is_whitespace)).then(|| t.to_string())
        })
    }

    /// `media.width` / `media.height` when the server sends them.
    pub fn media_dims(&self) -> Option<(u32, u32)> {
        let raw = self.raw();
        let media = raw.get("media")?;
        let n = |k: &str| media.get(k)?.as_u64().filter(|v| *v > 0).map(|v| v as u32);
        Some((n("width")?, n("height")?))
    }

    /// Text worth showing under media. The apps fill `content` with a stock
    /// label ("ส่งรูปภาพ") or, for GIFs, the image URL itself; neither is a caption.
    pub fn caption(&self) -> &str {
        if self.encrypted() {
            return "";
        }
        if let Some(i) = self.text().find("-->")
            && self.text().contains("<!--note_reply")
        {
            return self.text()[i + 3..].trim();
        }
        let t = self.text().trim();
        if self.message_type == MessageType::Text {
            return self.text();
        }
        let stock = ["ส่งรูปภาพ", "ส่งวิดีโอ", "ส่งไฟล์"];
        if stock.contains(&t) || self.image_url().as_deref() == Some(t) {
            ""
        } else {
            self.text()
        }
    }

    pub fn text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

#[derive(Clone, Debug)]
pub struct OutboxItem {
    pub id: String,
    pub chat_id: String,
    pub client_temp_id: String,
    pub content: Option<String>,
    pub message_type: MessageType,
    pub reply_to: Option<String>,
    pub retry_count: i64,
    pub created_at: String,
}

/// What the reply bar and the bubble's quote show.
#[derive(Clone, Debug)]
pub struct ReplyTarget {
    pub message_id: String,
    pub sender_name: String,
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readers_exclude_the_sender_and_dedupe() {
        let mut m = Message::from_value(&json!({
            "message_id": "m", "chat_id": "c", "sender_id": "me",
            "read_by": [{"user_id": "me"}, {"user_id": "a"}]
        }));
        assert_eq!(m.read_by_others(), vec!["a"]);
        assert!(!m.add_reader("a", "t"));
        assert!(m.add_reader("b", "t"));
        assert_eq!(m.read_by_others().len(), 2);
        assert_eq!(m.status, MessageStatus::Read);
    }

    #[test]
    fn note_replies_split_into_note_and_reply() {
        let c = "<!--note_reply:50295c1c-9bc1:771aff8d-35d0:%E0%B8%81%E0%B8%94%E0%B9%80-->❤️";
        let n = note_reply(c).unwrap();
        assert_eq!(n.note_text, "กดเ");
        assert_eq!(n.reply, "❤️");
        assert_eq!(preview_text(c), "ตอบกลับโน้ต: ❤️");
        let m = Message::from_value(&json!({"message_id": "m", "chat_id": "c", "content": c}));
        assert_eq!(m.caption(), "❤️");
        assert!(note_reply("plain text").is_none());
    }

    #[test]
    fn times_sort_as_strings_after_normalizing() {
        let server = normalize_time("2026-12-02T12:03:47+07:00");
        let local = normalize_time("2026-12-02T05:22:25.398Z");
        assert_eq!(server, "2026-12-02T05:03:47.000Z");
        assert!(local > server, "the later message must sort later");
        assert_eq!(normalize_time("not a time"), "not a time");
    }

    #[test]
    fn encrypted_envelopes_are_hidden() {
        let env = r#"{"alg":"pinto.megolm.v1","sender_key":"k","ciphertext":"x"}"#;
        assert!(is_encrypted_envelope(env));
        assert!(is_encrypted_envelope(r#"{ "alg": "pinto.megolm.v1" }"#));
        assert!(!is_encrypted_envelope(r#"{"a":1}"#));
        assert_eq!(preview_text(env), ENCRYPTED_LABEL);
        let m = Message::from_value(&json!({"message_id": "m", "chat_id": "c", "content": env}));
        assert!(m.encrypted());
        assert_eq!(m.caption(), "");
    }

    #[test]
    fn stock_media_labels_are_not_captions() {
        let img = Message::from_value(&json!({
            "message_id": "m", "chat_id": "c", "message_type": "image",
            "content": "ส่งรูปภาพ", "media": {"url": "u", "width": 640, "height": 480}
        }));
        assert_eq!(img.caption(), "");
        assert_eq!(img.media_dims(), Some((640, 480)));
        let gif = Message::from_value(&json!({
            "message_id": "g", "chat_id": "c", "message_type": "image",
            "content": "https://media0.giphy.com/media/x/giphy.gif?cid=1"
        }));
        assert_eq!(gif.caption(), "");
        assert_eq!(
            gif.image_url().as_deref(),
            Some("https://media0.giphy.com/media/x/giphy.gif?cid=1")
        );
        let captioned = Message::from_value(&json!({
            "message_id": "k", "chat_id": "c", "message_type": "image", "content": "ดูนี่"
        }));
        assert_eq!(captioned.caption(), "ดูนี่");
    }

    #[test]
    fn edit_unsend_and_reactions_live_in_raw() {
        let mut m = Message::temp("c", "me", "hi", MessageType::Text, None);
        m.apply_edit("hello");
        assert!(m.is_edited && m.text() == "hello");
        m.set_reactions(json!([{"user_id": "a", "emoji": "👍"}, {"user_id": "b", "emoji": "👍"}]));
        assert_eq!(
            m.reactions(),
            vec![("👍".to_string(), vec!["a".into(), "b".into()])]
        );
        assert!(!m.forwarded());
        m.mark_unsent();
        assert!(m.unsent() && m.text().is_empty());
    }

    fn make_chat(chat_type: ChatType, raw_json: &str) -> Chat {
        Chat {
            chat_id: "c1".into(),
            chat_type,
            name: None,
            avatar_url: None,
            last_message_id: None,
            last_message_preview: None,
            last_message_at: None,
            unread_count: 0,
            is_pinned: false,
            is_muted: false,
            is_archived: false,
            is_deleted: false,
            created_at: None,
            updated_at: String::new(),
            raw_json: raw_json.into(),
        }
    }

    #[test]
    fn partner_is_bot_detects_direct_bot_only() {
        let direct_bot = make_chat(
            ChatType::Direct,
            r#"{"participants":[{"user_id":"me","is_bot":false},{"user_id":"b1","is_bot":true}]}"#,
        );
        assert!(direct_bot.partner_is_bot("me"));

        let direct_human = make_chat(
            ChatType::Direct,
            r#"{"participants":[{"user_id":"me","is_bot":false},{"user_id":"u2","is_bot":false}]}"#,
        );
        assert!(!direct_human.partner_is_bot("me"));

        let group_with_bot = make_chat(
            ChatType::Group,
            r#"{"participants":[{"user_id":"b1","is_bot":true},{"user_id":"me","is_bot":false}]}"#,
        );
        assert!(!group_with_bot.partner_is_bot("me"));
    }
}
