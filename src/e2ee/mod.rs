//! End-to-end encryption (chat-pinto-api `docs/E2EE_PLAN.md`), a port of the mobile app's
//! `lib/shared/e2ee` (`E2eeClient`, `E2eeSession`, `e2ee_protocol.dart`).
//!
//! This install registers as one E2EE device of the signed-in user: an Olm identity plus one-time
//! keys on the server (`POST /v1/chat/e2ee/devices`). Senders share their Megolm room key with every
//! device of a chat's members through Olm, into this device's inbox (`/v1/chat/e2ee/to-device`,
//! announced by the WS event `e2ee:to_device`). With the room key, `encrypted` messages
//! (`{"alg":"pinto.megolm.v1",...}`) open here and are stored as plain text.
//!
//! A message sent before this device registered stays locked: its room key never reached this
//! device. The phone forwards its keys to a new device of the same user when it next starts
//! (`E2eeClient.forwardHistory`), which opens those too.
//!
//! The device state is sealed (AES-256-GCM, `device::Device::save`) in
//! `<data dir>/e2ee/<user id>.json`; the 32-byte key sits next to it in `<user id>.key` (owner-only
//! on macOS / Linux). Unlike the phone there is no OS keystore here, so the file pair is only as safe
//! as the user account, like `session.json`.

pub mod api;
// Vendored whole: the parts only the phone uses (signing, forwarding history) stay unused here.
#[allow(dead_code)]
pub mod device;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vodozemac::{base64_decode, base64_encode};

pub use device::{Device, MegolmEnvelope, OlmEnvelope};

use crate::{
    api::{Api, ApiError},
    models::{Message, MessageType},
};

/// One-time keys kept on the server (`E2eeClient.otkTarget` / `otkLow`).
const OTK_TARGET: i64 = 50;
const OTK_LOW: i64 = 20;
/// Inbox pages read per drain (the server hands out 100 per page).
const INBOX_PAGES: usize = 20;

// ---- protocol (e2ee_protocol.dart, shared with pinto-web) -------------------

/// What goes inside the Megolm envelope of a text message.
pub fn pack_plain(text: &str) -> String {
    serde_json::json!({ "type": "text", "content": text }).to_string()
}

/// The text of a decrypted payload, or `None` when it is not a format this version reads.
pub fn unpack_plain(payload: &str) -> Option<String> {
    let v: Value = serde_json::from_str(payload).ok()?;
    if v.get("type")?.as_str()? != "text" {
        return None;
    }
    Some(v.get("content")?.as_str()?.to_string())
}

/// The Megolm envelope in a message's content, if it is one.
pub fn parse_envelope(content: &str) -> Option<MegolmEnvelope> {
    let t = content.trim();
    if !t.starts_with('{') {
        return None;
    }
    let env: MegolmEnvelope = serde_json::from_str(t).ok()?;
    env.alg.starts_with("pinto.megolm").then_some(env)
}

/// Whether a chat detail (`GET /v1/chats/{id}`) is end-to-end encrypted, and who else is in it
/// (`E2eeSession.room`): the server's `e2ee` flag, else "no member is a bot".
pub fn room_of(detail: &Value, me: &str) -> (bool, Vec<String>) {
    let participants: Vec<&Value> = detail
        .get("participants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|p| p.is_object())
        .collect();
    let e2ee = detail
        .get("e2ee")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            !participants
                .iter()
                .any(|p| p.get("is_bot").and_then(Value::as_bool) == Some(true))
        });
    let members = participants
        .iter()
        .filter(|p| p.get("is_deleted").and_then(Value::as_bool) != Some(true))
        .filter_map(|p| p.get("user_id").and_then(Value::as_str))
        .filter(|id| *id != me)
        .map(str::to_string)
        .collect();
    (e2ee, members)
}

// ---- keyring: one user's device on this install -----------------------------

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Api(ApiError),
    #[error("{0}")]
    Crypto(#[from] device::E2eeError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("E2EE is not set up on this device")]
    NotReady,
}

impl From<ApiError> for Error {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::Api(a) => a,
            other => ApiError {
                status: None,
                message: format!("เข้ารหัสข้อความไม่สำเร็จ ({other})"),
                code: None,
            },
        }
    }
}

/// Bookkeeping saved next to the sealed device (the phone's `SecureE2eeStore` values).
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    device_id: String,
    sealed: String,
    #[serde(default)]
    inbox_since: i64,
    /// Per chat: the Curve25519 keys of devices that have this device's current room key.
    #[serde(default)]
    shared: HashMap<String, Vec<String>>,
}

pub struct Keyring {
    pub user_id: String,
    pub device_id: String,
    device: Device,
    key: [u8; 32],
    inbox_since: i64,
    shared: HashMap<String, Vec<String>>,
    dir: PathBuf,
}

impl Keyring {
    fn state_path(dir: &Path, user_id: &str) -> PathBuf {
        dir.join(format!("{}.json", safe_name(user_id)))
    }

    fn key_path(dir: &Path, user_id: &str) -> PathBuf {
        dir.join(format!("{}.key", safe_name(user_id)))
    }

    /// Opens the saved device of `user_id` under `dir`, or makes a new one (not yet uploaded).
    /// A state file that no longer opens (lost or wrong key) also gives a new device.
    pub fn open(dir: &Path, user_id: &str) -> Result<Self, Error> {
        std::fs::create_dir_all(dir)?;
        let key = read_key(&Self::key_path(dir, user_id));
        let saved: Option<Saved> = std::fs::read_to_string(Self::state_path(dir, user_id))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        if let (Some(key), Some(saved)) = (key, saved) {
            match Device::load(&saved.sealed, &key) {
                Ok(device) => {
                    return Ok(Self {
                        user_id: user_id.into(),
                        device_id: saved.device_id,
                        device,
                        key,
                        inbox_since: saved.inbox_since,
                        shared: saved.shared,
                        dir: dir.into(),
                    });
                }
                Err(e) => log::warn!("E2EE state did not open, starting a new device: {e}"),
            }
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| std::io::Error::other(e.to_string()))?;
        write_private(&Self::key_path(dir, user_id), base64_encode(key).as_bytes())?;
        let this = Self {
            user_id: user_id.into(),
            device_id: uuid::Uuid::new_v4().to_string(),
            device: Device::new(),
            key,
            inbox_since: 0,
            shared: HashMap::new(),
            dir: dir.into(),
        };
        this.save()?;
        Ok(this)
    }

    pub fn save(&self) -> Result<(), Error> {
        let saved = Saved {
            device_id: self.device_id.clone(),
            sealed: self.device.save(&self.key),
            inbox_since: self.inbox_since,
            shared: self.shared.clone(),
        };
        let json = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;
        write_private(&Self::state_path(&self.dir, &self.user_id), &json)?;
        Ok(())
    }

    /// The text of an encrypted message in `chat_id`; `None` when it is not an envelope, is not a
    /// text payload, or this device has no room key for it.
    pub fn decrypt(&mut self, chat_id: &str, content: &str) -> Option<String> {
        let env = parse_envelope(content)?;
        match self.device.decrypt(chat_id, &env) {
            Ok(plain) => unpack_plain(&plain),
            Err(e) => {
                log::debug!("E2EE message in {chat_id} stays locked: {e}");
                None
            }
        }
    }

    /// Takes one inbox body (an Olm envelope as JSON); returns how many room keys it gave.
    pub fn receive(&mut self, body: &str, sender_user_id: &str) -> usize {
        let Ok(env) = serde_json::from_str::<OlmEnvelope>(body) else {
            return 0;
        };
        // Forwarded history is taken only from my own devices.
        match self
            .device
            .receive_to_device(&env, sender_user_id == self.user_id)
        {
            Ok(n) => n,
            Err(e) => {
                // A key for another device, or damaged: dropped, as on the phone.
                log::debug!("E2EE inbox message dropped: {e}");
                0
            }
        }
    }

    /// The Megolm envelope (as JSON) for `text` with this device's current room key for the chat
    /// (`share_room_key` makes and shares it first).
    pub fn encrypt(&mut self, chat_id: &str, text: &str) -> Result<String, Error> {
        let env = self.device.encrypt(chat_id, &pack_plain(text))?;
        Ok(serde_json::to_string(&env).map_err(std::io::Error::other)?)
    }
}

/// File names from user ids, which come from the server.
fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn read_key(path: &Path) -> Option<[u8; 32]> {
    let text = std::fs::read_to_string(path).ok()?;
    base64_decode(text.trim()).ok()?.try_into().ok()
}

/// Writes through a temp file, readable by the owner only where the OS has modes.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

// ---- the signed-in user's keyring, shared by the store and the normalizers -----

/// The UI thread only takes this briefly (decrypting a message); network calls never hold it.
static KEYRING: Mutex<Option<Keyring>> = Mutex::new(None);
/// One network flow (register, inbox, share a room key) at a time; never taken on the UI thread.
static FLOW: Mutex<()> = Mutex::new(());
/// Bumped on sign-out, so a `start` still running for the old session does not put its keys back.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Chats known to be end-to-end encrypted, with their other members (from chat details).
static ROOMS: Mutex<Option<HashMap<String, Room>>> = Mutex::new(None);

/// Whether a chat is end-to-end encrypted, and its other members.
type Room = (bool, Vec<String>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_keyring<T>(f: impl FnOnce(&mut Keyring) -> T) -> Option<T> {
    lock(&KEYRING).as_mut().map(f)
}

/// The text of an envelope in `chat_id` with the signed-in user's keys.
pub fn open_text(chat_id: &str, content: &str) -> Option<String> {
    parse_envelope(content)?;
    with_keyring(|k| k.decrypt(chat_id, content)).flatten()
}

/// Opens an encrypted message in place: plain text in `content`, `message_type` text, and
/// `e2ee: true` in its raw JSON (it still cannot be edited or forwarded). False when it stays locked.
pub fn open_message(m: &mut Message) -> bool {
    // Content check first: `encrypted()` parses the raw JSON, and this runs for every message.
    if m.chat_id.is_empty() || !crate::models::is_encrypted_envelope(m.text()) {
        return false;
    }
    let Some(text) = open_text(&m.chat_id, m.text()) else {
        return false;
    };
    mark_opened(m, text);
    true
}

/// Puts decrypted text into a message (split out for tests).
pub fn mark_opened(m: &mut Message, text: String) {
    m.content = Some(text.clone());
    m.message_type = MessageType::Text;
    m.patch_raw(|o| {
        o.insert("content".into(), Value::String(text));
        o.insert("message_type".into(), Value::String("text".into()));
        o.insert("e2ee".into(), Value::Bool(true));
    });
}

/// Signs `user_id` in: opens (or makes) this install's device, uploads its keys, tops up one-time
/// keys and reads the inbox. Blocking; run it in the background. Returns room keys taken.
pub fn start(api: &Api, user_id: &str) -> Result<usize, Error> {
    let generation = GENERATION.load(Ordering::SeqCst);
    let _flow = lock(&FLOW);
    let mut ring = match lock(&KEYRING).take() {
        Some(k) if k.user_id == user_id => k,
        _ => Keyring::open(&crate::env::data_dir().join("e2ee"), user_id)?,
    };
    let result = register(api, &mut ring);
    {
        let mut slot = lock(&KEYRING);
        if GENERATION.load(Ordering::SeqCst) != generation {
            return Err(Error::NotReady);
        }
        *slot = Some(ring);
    }
    result?;
    *lock(&ROOMS) = None;
    drain_locked(api)
}

fn register(api: &Api, ring: &mut Keyring) -> Result<(), Error> {
    let keys = ring.device.keys();
    let count = api.e2ee_upload_device(&ring.device_id, &keys, &[])?;
    if count < OTK_LOW {
        let otks = ring
            .device
            .generate_one_time_keys((OTK_TARGET - count) as usize);
        api.e2ee_upload_device(&ring.device_id, &keys, &otks)?;
        ring.device.mark_keys_published();
    }
    ring.save()
}

/// Signed out: forget the keys in memory (the files stay for the next sign-in).
/// Called on the UI thread, so it never waits for a network flow.
pub fn close() {
    let mut slot = lock(&KEYRING);
    GENERATION.fetch_add(1, Ordering::SeqCst);
    *slot = None;
    drop(slot);
    *lock(&ROOMS) = None;
}

/// Reads every room key waiting for this device (`e2ee:to_device`). Blocking.
pub fn drain(api: &Api) -> Result<usize, Error> {
    let _flow = lock(&FLOW);
    drain_locked(api)
}

fn drain_locked(api: &Api) -> Result<usize, Error> {
    let (device_id, mut since) =
        with_keyring(|k| (k.device_id.clone(), k.inbox_since)).ok_or(Error::NotReady)?;
    let mut taken = 0;
    for _ in 0..INBOX_PAGES {
        let (messages, next) = api.e2ee_inbox(&device_id, since)?;
        if messages.is_empty() {
            break;
        }
        since = next;
        let saved = with_keyring(|k| {
            for m in &messages {
                taken += k.receive(&m.body, &m.sender_user_id);
            }
            k.inbox_since = since;
            k.save()
        })
        .ok_or(Error::NotReady)?;
        saved?;
    }
    Ok(taken)
}

/// Remembers whether a chat is end-to-end encrypted, from its detail.
pub fn remember_room(chat_id: &str, detail: &Value) {
    let Some(me) = with_keyring(|k| k.user_id.clone()) else {
        return;
    };
    if detail.get("participants").is_none_or(|p| !p.is_array()) {
        return;
    }
    lock(&ROOMS)
        .get_or_insert_with(HashMap::new)
        .insert(chat_id.into(), room_of(detail, &me));
}

/// Sending encrypted is opt-in, as on the phone (`E2EE_ENABLED`): a phone build with E2EE off
/// cannot read what this device would encrypt. Reading is always on.
pub fn sending_enabled() -> bool {
    std::env::var("PINTO_E2EE_ENABLED")
        .or_else(|_| std::env::var("E2EE_ENABLED"))
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// The envelope to send for `text` in `chat_id`, or `None` to send it as plain text (sending is
/// off, or the chat has a bot). Shares the room key with every device of every member first.
/// Blocking; run it in the background. An error means the message must not go out as plain text.
pub fn seal(api: &Api, chat_id: &str, text: &str) -> Result<Option<String>, Error> {
    if !sending_enabled() {
        return Ok(None);
    }
    let me = with_keyring(|k| k.user_id.clone());
    let known = lock(&ROOMS).as_ref().and_then(|r| r.get(chat_id).cloned());
    let (e2ee, members) = match known {
        Some(r) => r,
        None => {
            let detail = api.chat_detail_raw(chat_id)?;
            remember_room(chat_id, &detail);
            room_of(&detail, me.as_deref().unwrap_or_default())
        }
    };
    if !e2ee {
        return Ok(None);
    }
    // An E2EE room without keys here: fail the send rather than leak plain text.
    let me = me.ok_or(Error::NotReady)?;
    let _flow = lock(&FLOW);
    share_room_key(api, chat_id, &me, &members)?;
    with_keyring(|k| {
        let env = k.encrypt(chat_id, text)?;
        k.save()?;
        Ok(Some(env))
    })
    .ok_or(Error::NotReady)?
}

/// `E2eeClient.encrypt` before the encryption itself: makes sure every device of the chat's
/// members (and my other devices) holds this device's current room key, rotating it when a device
/// that had it is gone.
fn share_room_key(api: &Api, chat_id: &str, me: &str, members: &[String]) -> Result<(), Error> {
    let my_device = with_keyring(|k| k.device_id.clone()).ok_or(Error::NotReady)?;
    let mut ids: Vec<String> = members.to_vec();
    if !ids.iter().any(|i| i == me) {
        ids.push(me.into());
    }
    let targets: Vec<api::RemoteDevice> = api
        .e2ee_device_keys(&ids)?
        .into_iter()
        .filter(|d| d.device_id != my_device)
        .collect();

    // Room key, and who still needs it.
    let (room_key, need) = with_keyring(|k| {
        let curves: Vec<&str> = targets.iter().map(|t| t.curve25519.as_str()).collect();
        let mut have = k.shared.get(chat_id).cloned().unwrap_or_default();
        let room_key = match k.device.current_room_key(chat_id) {
            Some(rk) if have.iter().all(|c| curves.contains(&c.as_str())) => rk,
            _ => {
                have.clear();
                k.device.rotate_room_key(chat_id)
            }
        };
        k.shared.insert(chat_id.into(), have.clone());
        let need: Vec<api::RemoteDevice> = targets
            .iter()
            .filter(|t| !have.contains(&t.curve25519))
            .cloned()
            .collect();
        (room_key, need)
    })
    .ok_or(Error::NotReady)?;
    if need.is_empty() {
        return Ok(());
    }

    // Olm envelopes for devices with a session; the rest need a claimed one-time key.
    let mut out: Vec<(api::RemoteDevice, String)> = Vec::new();
    let mut no_session: Vec<api::RemoteDevice> = Vec::new();
    with_keyring(|k| {
        for t in &need {
            match k.device.share_room_key(&t.curve25519, None, &room_key) {
                Ok(env) => out.push((t.clone(), to_json(&env))),
                Err(_) => no_session.push(t.clone()),
            }
        }
    });
    if !no_session.is_empty() {
        let refs: Vec<(String, String)> = no_session
            .iter()
            .map(|t| (t.user_id.clone(), t.device_id.clone()))
            .collect();
        let claimed = api.e2ee_claim(&refs)?;
        with_keyring(|k| {
            for c in claimed {
                let Some(t) = no_session
                    .iter()
                    .find(|t| t.user_id == c.user_id && t.device_id == c.device_id)
                else {
                    continue;
                };
                match k
                    .device
                    .share_room_key(&t.curve25519, Some(&c.key), &room_key)
                {
                    Ok(env) => out.push((t.clone(), to_json(&env))),
                    Err(e) => log::warn!("E2EE: no Olm session with {}: {e}", t.device_id),
                }
            }
        });
    }
    if out.is_empty() {
        return Ok(());
    }
    let messages: Vec<(String, String, String)> = out
        .iter()
        .map(|(t, body)| (t.user_id.clone(), t.device_id.clone(), body.clone()))
        .collect();
    // The Olm sessions just made must be saved even if the post fails.
    with_keyring(|k| k.save()).ok_or(Error::NotReady)??;
    api.e2ee_send_to_device(&my_device, &messages)?;
    with_keyring(|k| {
        let list = k.shared.entry(chat_id.into()).or_default();
        for (t, _) in &out {
            if !list.contains(&t.curve25519) {
                list.push(t.curve25519.clone());
            }
        }
        k.save()
    })
    .ok_or(Error::NotReady)??;
    Ok(())
}

fn to_json(env: &OlmEnvelope) -> String {
    serde_json::to_string(env).expect("json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Message;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pinto-e2ee-test-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The phone's side: its device, a one-time key claimed from mine, the room key sent to me.
    fn phone_shares_key_with(ring: &mut Keyring, chat_id: &str) -> Device {
        let mut phone = Device::new();
        let otk = ring.device.generate_one_time_keys(1).remove(0).key;
        ring.device.mark_keys_published();
        let room_key = phone.rotate_room_key(chat_id);
        let env = phone
            .share_room_key(&ring.device.keys().curve25519, Some(&otk), &room_key)
            .unwrap();
        assert_eq!(ring.receive(&to_json(&env), "phone-user"), 1);
        phone
    }

    #[test]
    fn envelope_parsing() {
        let env =
            r#"{"alg":"pinto.megolm.v1","sender_key":"abc","session_id":"s1","ciphertext":"AwgA"}"#;
        let e = parse_envelope(env).unwrap();
        assert_eq!(
            (e.sender_key.as_str(), e.session_id.as_str()),
            ("abc", "s1")
        );
        assert!(parse_envelope(&format!("  {env}\n")).is_some());
        assert!(
            parse_envelope(
                r#"{"alg":"pinto.olm.v1","sender_key":"a","session_id":"s","ciphertext":"c"}"#
            )
            .is_none()
        );
        assert!(parse_envelope(r#"{"alg":"pinto.megolm.v1"}"#).is_none());
        assert!(parse_envelope("hello").is_none());
        assert!(parse_envelope("").is_none());
    }

    #[test]
    fn plain_payload_round_trip() {
        assert_eq!(
            unpack_plain(&pack_plain("สวัสดี \"ok\"")).as_deref(),
            Some("สวัสดี \"ok\"")
        );
        assert_eq!(unpack_plain(r#"{"type":"image","content":"x"}"#), None);
        assert_eq!(unpack_plain("not json"), None);
    }

    #[test]
    fn phone_message_decrypts_after_its_room_key_arrives() {
        let dir = temp_dir("round-trip");
        let mut ring = Keyring::open(&dir, "me").unwrap();
        let chat = "chat-1";

        let mut phone = Device::new();
        let early = serde_json::to_string(&{
            phone.rotate_room_key(chat);
            phone.encrypt(chat, &pack_plain("before")).unwrap()
        })
        .unwrap();
        // No room key yet: stays locked.
        assert_eq!(ring.decrypt(chat, &early), None);

        let mut phone = phone_shares_key_with(&mut ring, chat);
        let env = phone.encrypt(chat, &pack_plain("สวัสดีจากมือถือ")).unwrap();
        let content = serde_json::to_string(&env).unwrap();
        assert!(content.starts_with(r#"{"alg":"pinto.megolm"#));
        assert_eq!(ring.decrypt(chat, &content).as_deref(), Some("สวัสดีจากมือถือ"));
        // The same key does not open the message in another chat.
        assert_eq!(ring.decrypt("chat-2", &content), None);

        // Saved and opened again (app restart): still reads it.
        ring.save().unwrap();
        let mut again = Keyring::open(&dir, "me").unwrap();
        assert_eq!(again.device_id, ring.device_id);
        assert_eq!(
            again.decrypt(chat, &content).as_deref(),
            Some("สวัสดีจากมือถือ")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn desktop_message_decrypts_on_the_phone() {
        let dir = temp_dir("send");
        let mut ring = Keyring::open(&dir, "me").unwrap();
        let chat = "chat-1";
        let mut phone = Device::new();
        let otk = phone.generate_one_time_keys(1).remove(0).key;
        phone.mark_keys_published();
        let room_key = ring.device.rotate_room_key(chat);
        let share = ring
            .device
            .share_room_key(&phone.keys().curve25519, Some(&otk), &room_key)
            .unwrap();
        phone.receive_room_key(&share).unwrap();
        let content = ring.encrypt(chat, "from desktop").unwrap();
        let env: MegolmEnvelope = serde_json::from_str(&content).unwrap();
        assert_eq!(
            unpack_plain(&phone.decrypt(chat, &env).unwrap()).as_deref(),
            Some("from desktop")
        );
        // And this device reads its own message (the server echo).
        assert_eq!(
            ring.decrypt(chat, &content).as_deref(),
            Some("from desktop")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn messages_and_previews_open_as_they_are_read() {
        let dir = temp_dir("global");
        let mut ring = Keyring::open(&dir, "me").unwrap();
        let mut phone = phone_shares_key_with(&mut ring, "c1");
        let content =
            serde_json::to_string(&phone.encrypt("c1", &pack_plain("ไปกินข้าวกัน")).unwrap()).unwrap();
        *lock(&KEYRING) = Some(ring);

        let m = Message::from_value(&json!({
            "message_id": "m1", "chat_id": "c1", "message_type": "encrypted", "content": content
        }));
        let chat = crate::models::Chat::from_value(&json!({
            "chat_id": "c1", "last_message": { "message_id": "m1", "content": content }
        }))
        .unwrap();
        // The same envelope in another chat stays locked.
        let other = Message::from_value(
            &json!({ "message_id": "m2", "chat_id": "c2", "content": content }),
        );
        *lock(&KEYRING) = None;

        assert_eq!(
            (m.text(), m.e2ee(), m.encrypted()),
            ("ไปกินข้าวกัน", true, false)
        );
        assert_eq!(chat.last_message_preview.as_deref(), Some("ไปกินข้าวกัน"));
        assert!(other.encrypted());
        assert_eq!(
            crate::models::preview_text(other.text()),
            crate::models::ENCRYPTED_LABEL
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn opened_message_is_plain_text_but_marked() {
        let env = r#"{"alg":"pinto.megolm.v1","sender_key":"a","session_id":"s","ciphertext":"c"}"#;
        let mut m = Message::from_value(&json!({
            "message_id": "m1", "chat_id": "c1", "message_type": "encrypted", "content": env
        }));
        assert!(m.encrypted());
        mark_opened(&mut m, "hello".into());
        assert!(!m.encrypted());
        assert!(m.e2ee());
        assert_eq!(m.text(), "hello");
        assert_eq!(m.raw()["content"], "hello");
    }

    #[test]
    fn room_rule_follows_the_phone() {
        let d = json!({ "participants": [
            { "user_id": "me" }, { "user_id": "u2" }, { "user_id": "u3", "is_deleted": true }
        ]});
        assert_eq!(room_of(&d, "me"), (true, vec!["u2".to_string()]));
        let bot =
            json!({ "participants": [{ "user_id": "me" }, { "user_id": "b", "is_bot": true }] });
        assert!(!room_of(&bot, "me").0);
        let flagged = json!({ "e2ee": false, "participants": [{ "user_id": "u2" }] });
        assert!(!room_of(&flagged, "me").0);
    }
}
