//! Olm + Megolm device, vendored as is from the mobile app's crate
//! `pinto-app/rust-lib/crates/pinto-e2ee/src/lib.rs` (vodozemac). Keep the two in
//! step: the wire format (envelopes, room keys, forwarded keys) is shared with the
//! phone and the web. Only this header differs.
//!
//! End-to-end encryption for Pinto chat (chat-pinto-api `docs/E2EE_PLAN.md`, LINE-style: every
//! person-to-person chat, many devices per user).
//!
//! Spike for plan step 1. Nothing here is custom crypto: it wraps vodozemac (Matrix, audited).
//! - Olm (1 to 1 between two devices) carries room keys from one device to another.
//! - Megolm (one sending session per device per chat) encrypts chat messages; every device of every
//!   member gets the session key through Olm.
//!
//! The API takes and returns strings (base64 / JSON) so the same code serves Flutter (flutter_rust_bridge)
//! and the web (WebAssembly). The server only ever sees public keys, Olm envelopes and Megolm envelopes.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use vodozemac::megolm::{
    ExportedSessionKey, GroupSession, GroupSessionPickle, InboundGroupSession,
    InboundGroupSessionPickle, MegolmMessage, SessionConfig as MegolmConfig, SessionKey,
};
use vodozemac::olm::{
    Account, AccountPickle, OlmMessage, SessionConfig as OlmConfig, SessionPickle,
};
use vodozemac::{Curve25519PublicKey, base64_decode, base64_encode};

pub const ALG_OLM: &str = "pinto.olm.v1";
pub const ALG_MEGOLM: &str = "pinto.megolm.v1";

#[derive(Debug, thiserror::Error)]
pub enum E2eeError {
    #[error("bad input: {0}")]
    Input(String),
    #[error("no session to decrypt this message")]
    NoSession,
    #[error("the message did not decrypt")]
    Decrypt,
    #[error("the room key is for another chat or another sender")]
    WrongKey,
    #[error("the saved state did not open (wrong key or damaged)")]
    Pickle,
}

type Result<T> = std::result::Result<T, E2eeError>;

fn input<E: std::fmt::Display>(e: E) -> E2eeError {
    E2eeError::Input(e.to_string())
}

/// Public keys a device uploads to the server (`POST /v1/e2ee/devices`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceKeys {
    pub curve25519: String,
    pub ed25519: String,
}

/// A one-time key a device uploads; the server hands each one out once (`/v1/e2ee/keys/claim`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OneTimeKey {
    pub key_id: String,
    pub key: String,
}

/// What the server forwards from one device to another (`/v1/e2ee/to-device`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OlmEnvelope {
    pub alg: String,
    pub sender_key: String,
    /// 0 = pre-key message (first message of a session), 1 = normal.
    pub msg_type: usize,
    pub body: String,
}

/// What the server stores as a chat message's content (message type `encrypted`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MegolmEnvelope {
    pub alg: String,
    pub sender_key: String,
    pub session_id: String,
    pub ciphertext: String,
}

/// The plaintext inside an Olm envelope that shares a room key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct RoomKey {
    chat_id: String,
    session_id: String,
    session_key: String,
}

/// One room key as forwarded to another device of the same user, so it reads what was sent before it
/// existed. `sender_key` is the original sender's, which decrypt checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardedKey {
    pub chat_id: String,
    pub sender_key: String,
    pub session_id: String,
    pub exported_key: String,
}

/// Olm plaintexts other than a bare room key carry a type.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ToDevice {
    ForwardedRoomKeys { keys: Vec<ForwardedKey> },
}

#[derive(Serialize, Deserialize)]
struct InboundEntry {
    chat_id: String,
    sender_key: String,
    session: InboundGroupSessionPickle,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    account: AccountPickle,
    olm: HashMap<String, Vec<SessionPickle>>,
    outbound: HashMap<String, GroupSessionPickle>,
    inbound: HashMap<String, InboundEntry>,
}

struct Inbound {
    chat_id: String,
    sender_key: String,
    session: InboundGroupSession,
}

/// One device (one phone, one browser, one desktop install) and every session it holds.
pub struct Device {
    account: Account,
    /// Olm sessions by the other device's Curve25519 key (a pair can have more than one).
    olm: HashMap<String, Vec<vodozemac::olm::Session>>,
    /// This device's sending session per chat.
    outbound: HashMap<String, GroupSession>,
    /// Receiving sessions by Megolm session id.
    inbound: HashMap<String, Inbound>,
}

impl Default for Device {
    fn default() -> Self {
        Self::new()
    }
}

impl Device {
    pub fn new() -> Self {
        Self {
            account: Account::new(),
            olm: HashMap::new(),
            outbound: HashMap::new(),
            inbound: HashMap::new(),
        }
    }

    pub fn keys(&self) -> DeviceKeys {
        let k = self.account.identity_keys();
        DeviceKeys {
            curve25519: k.curve25519.to_base64(),
            ed25519: k.ed25519.to_base64(),
        }
    }

    /// Signs data with this device's Ed25519 key (to sign the uploaded keys).
    pub fn sign(&self, data: &str) -> String {
        self.account.sign(data).to_base64()
    }

    /// New one-time keys to upload. Call `mark_keys_published` after the upload succeeds.
    pub fn generate_one_time_keys(&mut self, count: usize) -> Vec<OneTimeKey> {
        self.account.generate_one_time_keys(count);
        let mut keys: Vec<OneTimeKey> = self
            .account
            .one_time_keys()
            .into_iter()
            .map(|(id, key)| OneTimeKey {
                key_id: id.to_base64(),
                key: key.to_base64(),
            })
            .collect();
        keys.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        keys
    }

    pub fn mark_keys_published(&mut self) {
        self.account.mark_keys_as_published();
    }

    /// Encrypts for another device. `one_time_key` is needed only when there is no session with it yet
    /// (claim one from the server for that device).
    pub fn olm_encrypt(
        &mut self,
        their_key: &str,
        one_time_key: Option<&str>,
        plaintext: &str,
    ) -> Result<OlmEnvelope> {
        let sessions = self.olm.entry(their_key.to_string()).or_default();
        if sessions.is_empty() {
            let otk = one_time_key
                .ok_or_else(|| E2eeError::Input("no session yet: claim a one-time key".into()))?;
            let identity = Curve25519PublicKey::from_base64(their_key).map_err(input)?;
            let otk = Curve25519PublicKey::from_base64(otk).map_err(input)?;
            let s = self
                .account
                .create_outbound_session(OlmConfig::version_1(), identity, otk)
                .map_err(input)?;
            sessions.push(s);
        }
        let msg = sessions[0].encrypt(plaintext).map_err(input)?;
        let (msg_type, body) = msg.to_parts();
        Ok(OlmEnvelope {
            alg: ALG_OLM.into(),
            sender_key: self.keys().curve25519,
            msg_type,
            body: base64_encode(body),
        })
    }

    pub fn olm_decrypt(&mut self, env: &OlmEnvelope) -> Result<String> {
        if env.alg != ALG_OLM {
            return Err(E2eeError::Input(format!(
                "not an Olm envelope: {}",
                env.alg
            )));
        }
        let bytes = base64_decode(&env.body).map_err(input)?;
        let msg = OlmMessage::from_parts(env.msg_type, &bytes).map_err(input)?;
        let sessions = self.olm.entry(env.sender_key.clone()).or_default();
        for s in sessions.iter_mut() {
            if let Ok(p) = s.decrypt(&msg) {
                return String::from_utf8(p).map_err(|_| E2eeError::Decrypt);
            }
        }
        let OlmMessage::PreKey(pre) = &msg else {
            return Err(E2eeError::NoSession);
        };
        let their = Curve25519PublicKey::from_base64(&env.sender_key).map_err(input)?;
        let made = self
            .account
            .create_inbound_session(OlmConfig::version_1(), their, pre)
            .map_err(|_| E2eeError::Decrypt)?;
        // newest first, so the next reply goes through the session the other side just made
        self.olm
            .entry(env.sender_key.clone())
            .or_default()
            .insert(0, made.session);
        String::from_utf8(made.plaintext).map_err(|_| E2eeError::Decrypt)
    }

    /// Starts a new sending session for a chat (on first send, and whenever a member leaves or a
    /// member's device is removed). Returns the room key to share with every device in the chat.
    pub fn rotate_room_key(&mut self, chat_id: &str) -> String {
        let s = GroupSession::new(MegolmConfig::version_1());
        self.outbound.insert(chat_id.to_string(), s);
        self.current_room_key(chat_id).expect("just made")
    }

    /// The room key of the current sending session (to share with a member or device added later:
    /// it opens only messages from now on).
    pub fn current_room_key(&mut self, chat_id: &str) -> Option<String> {
        let s = self.outbound.get(chat_id)?;
        let key = RoomKey {
            chat_id: chat_id.into(),
            session_id: s.session_id(),
            session_key: s.session_key().to_base64(),
        };
        // this device reads its own messages too
        let sender = self.keys().curve25519;
        let inbound = InboundGroupSession::new(&s.session_key(), MegolmConfig::version_1());
        self.inbound
            .entry(key.session_id.clone())
            .or_insert(Inbound {
                chat_id: chat_id.into(),
                sender_key: sender,
                session: inbound,
            });
        Some(serde_json::to_string(&key).expect("json"))
    }

    /// Shares a room key with one device of a member (or one of my own other devices).
    pub fn share_room_key(
        &mut self,
        their_key: &str,
        one_time_key: Option<&str>,
        room_key: &str,
    ) -> Result<OlmEnvelope> {
        self.olm_encrypt(their_key, one_time_key, room_key)
    }

    /// Takes a room key that came through Olm. The key is bound to the device that sent it.
    pub fn receive_room_key(&mut self, env: &OlmEnvelope) -> Result<()> {
        self.receive_to_device(env, false).map(|_| ())
    }

    /// Takes anything that came through Olm: a room key, or room keys forwarded by another device of
    /// the same user. Forwarded keys are refused unless `from_own_device` (the server says the sender
    /// is this user). Returns how many room keys were taken.
    pub fn receive_to_device(&mut self, env: &OlmEnvelope, from_own_device: bool) -> Result<usize> {
        let plain = self.olm_decrypt(env)?;
        if let Ok(ToDevice::ForwardedRoomKeys { keys }) = serde_json::from_str::<ToDevice>(&plain) {
            if !from_own_device {
                return Err(E2eeError::Input(
                    "forwarded room keys are taken only from my own devices".into(),
                ));
            }
            let mut taken = 0;
            for k in keys {
                let Ok(ek) = ExportedSessionKey::from_base64(&k.exported_key) else {
                    continue;
                };
                let session = InboundGroupSession::import(&ek, MegolmConfig::version_1());
                if session.session_id() != k.session_id || self.inbound.contains_key(&k.session_id)
                {
                    continue;
                }
                self.inbound.insert(
                    k.session_id,
                    Inbound {
                        chat_id: k.chat_id,
                        sender_key: k.sender_key,
                        session,
                    },
                );
                taken += 1;
            }
            return Ok(taken);
        }
        let key: RoomKey = serde_json::from_str(&plain).map_err(input)?;
        let sk = SessionKey::from_base64(&key.session_key).map_err(input)?;
        let session = InboundGroupSession::new(&sk, MegolmConfig::version_1());
        if session.session_id() != key.session_id {
            return Err(E2eeError::WrongKey);
        }
        self.inbound.insert(
            key.session_id,
            Inbound {
                chat_id: key.chat_id,
                sender_key: env.sender_key.clone(),
                session,
            },
        );
        Ok(1)
    }

    /// Every room key this device can read with (its own and the ones it received), to forward to a
    /// new device of the same user.
    pub fn export_room_keys(&self) -> Vec<ForwardedKey> {
        let mut keys: Vec<ForwardedKey> = self
            .inbound
            .iter()
            .map(|(sid, inb)| ForwardedKey {
                chat_id: inb.chat_id.clone(),
                sender_key: inb.sender_key.clone(),
                session_id: sid.clone(),
                exported_key: inb.session.export_at_first_known_index().to_base64(),
            })
            .collect();
        keys.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        keys
    }

    /// An Olm envelope carrying `keys` to one of my other devices (keep each batch under the server's
    /// 16 KB body limit: about 15 keys).
    pub fn forward_room_keys(
        &mut self,
        their_key: &str,
        one_time_key: Option<&str>,
        keys: &[ForwardedKey],
    ) -> Result<OlmEnvelope> {
        let plain = serde_json::to_string(&ToDevice::ForwardedRoomKeys {
            keys: keys.to_vec(),
        })
        .map_err(input)?;
        self.olm_encrypt(their_key, one_time_key, &plain)
    }

    pub fn encrypt(&mut self, chat_id: &str, plaintext: &str) -> Result<MegolmEnvelope> {
        let s = self
            .outbound
            .get_mut(chat_id)
            .ok_or_else(|| E2eeError::Input("no room key yet: call rotate_room_key".into()))?;
        let msg = s.encrypt(plaintext);
        Ok(MegolmEnvelope {
            alg: ALG_MEGOLM.into(),
            sender_key: self.account.identity_keys().curve25519.to_base64(),
            session_id: s.session_id(),
            ciphertext: msg.to_base64(),
        })
    }

    /// Decrypts a chat message. The chat id is the one the server says the message is in; a message
    /// moved to another chat, or claiming another sender, is refused.
    pub fn decrypt(&mut self, chat_id: &str, env: &MegolmEnvelope) -> Result<String> {
        if env.alg != ALG_MEGOLM {
            return Err(E2eeError::Input(format!(
                "not a Megolm envelope: {}",
                env.alg
            )));
        }
        let inb = self
            .inbound
            .get_mut(&env.session_id)
            .ok_or(E2eeError::NoSession)?;
        if inb.chat_id != chat_id || inb.sender_key != env.sender_key {
            return Err(E2eeError::WrongKey);
        }
        let msg = MegolmMessage::from_base64(&env.ciphertext).map_err(input)?;
        let out = inb.session.decrypt(&msg).map_err(|_| E2eeError::Decrypt)?;
        String::from_utf8(out.plaintext).map_err(|_| E2eeError::Decrypt)
    }

    /// Saves everything, encrypted with a 32-byte key that stays in the OS keystore
    /// (Keychain / Keystore on the app, a non-extractable WebCrypto key on the web).
    pub fn save(&self, key: &[u8; 32]) -> String {
        let saved = Saved {
            account: self.account.pickle(),
            olm: self
                .olm
                .iter()
                .map(|(k, v)| (k.clone(), v.iter().map(|s| s.pickle()).collect()))
                .collect(),
            outbound: self
                .outbound
                .iter()
                .map(|(k, s)| (k.clone(), s.pickle()))
                .collect(),
            inbound: self
                .inbound
                .iter()
                .map(|(k, i)| {
                    (
                        k.clone(),
                        InboundEntry {
                            chat_id: i.chat_id.clone(),
                            sender_key: i.sender_key.clone(),
                            session: i.session.pickle(),
                        },
                    )
                })
                .collect(),
        };
        let json = serde_json::to_vec(&saved).expect("json");
        seal(key, &json)
    }

    pub fn load(saved: &str, key: &[u8; 32]) -> Result<Self> {
        let json = open(key, saved)?;
        let s: Saved = serde_json::from_slice(&json).map_err(|_| E2eeError::Pickle)?;
        Ok(Self {
            account: Account::from_pickle(s.account),
            olm: s
                .olm
                .into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.into_iter()
                            .map(vodozemac::olm::Session::from_pickle)
                            .collect(),
                    )
                })
                .collect(),
            outbound: s
                .outbound
                .into_iter()
                .map(|(k, p)| (k, GroupSession::from_pickle(p)))
                .collect(),
            inbound: s
                .inbound
                .into_iter()
                .map(|(k, e)| {
                    (
                        k,
                        Inbound {
                            chat_id: e.chat_id,
                            sender_key: e.sender_key,
                            session: InboundGroupSession::from_pickle(e.session),
                        },
                    )
                })
                .collect(),
        })
    }
}

/// AES-256-GCM with a random nonce: base64(nonce || ciphertext).
fn seal(key: &[u8; 32], plain: &[u8]) -> String {
    use aes_gcm::aead::{Aead, KeyInit};
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).expect("32 bytes");
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).expect("random");
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(aes_gcm::Nonce::from_slice(&nonce), plain)
            .expect("encrypt"),
    );
    base64_encode(out)
}

fn open(key: &[u8; 32], sealed: &str) -> Result<Vec<u8>> {
    use aes_gcm::aead::{Aead, KeyInit};
    let raw = base64_decode(sealed).map_err(|_| E2eeError::Pickle)?;
    if raw.len() < 12 + 16 {
        return Err(E2eeError::Pickle);
    }
    let (nonce, ct) = raw.split_at(12);
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).expect("32 bytes");
    cipher
        .decrypt(aes_gcm::Nonce::from_slice(nonce), ct)
        .map_err(|_| E2eeError::Pickle)
}
