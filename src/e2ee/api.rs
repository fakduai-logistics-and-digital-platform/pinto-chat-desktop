//! E2EE endpoints on chat-pinto-api (`src/handlers/e2ee_handler.rs`), as the phone's `DioE2eeApi`.

use serde_json::{Value, json};

use super::device::{DeviceKeys, OneTimeKey};
use crate::api::{Api, ApiError, ApiResult, Body, Form};

/// One device of a user, from `GET /v1/chat/e2ee/keys`.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteDevice {
    pub user_id: String,
    pub device_id: String,
    pub curve25519: String,
}

/// A one-time key handed out by `POST /v1/chat/e2ee/keys/claim`.
#[derive(Clone, Debug)]
pub struct Claimed {
    pub user_id: String,
    pub device_id: String,
    pub key: String,
}

/// One message waiting in this device's inbox.
#[derive(Clone, Debug)]
pub struct InboxMessage {
    pub sender_user_id: String,
    pub body: String,
}

fn bad(what: &str) -> ApiError {
    ApiError {
        status: None,
        message: format!("E2EE: unexpected {what} response"),
        code: None,
    }
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

impl Api {
    /// Registers (or refreshes) this device; returns how many one-time keys the server holds.
    pub fn e2ee_upload_device(
        &self,
        device_id: &str,
        keys: &DeviceKeys,
        one_time_keys: &[OneTimeKey],
    ) -> ApiResult<i64> {
        let otks: Vec<Value> = one_time_keys
            .iter()
            .map(|k| json!({ "key_id": k.key_id, "key": k.key, "signature": "" }))
            .collect();
        let v = self.request(
            "POST",
            "/v1/chat/e2ee/devices",
            Body::Json(json!({
                "device_id": device_id,
                "curve25519": keys.curve25519,
                "ed25519": keys.ed25519,
                "signature": "",
                "one_time_keys": otks,
            })),
        )?;
        v.get("one_time_key_count")
            .and_then(Value::as_i64)
            .ok_or_else(|| bad("device upload"))
    }

    /// Every device of each user.
    pub fn e2ee_device_keys(&self, user_ids: &[String]) -> ApiResult<Vec<RemoteDevice>> {
        let query: Vec<String> = user_ids
            .iter()
            .map(|id| format!("user_ids={}", urlencoding::encode(id)))
            .collect();
        let v = self.request(
            "GET",
            &format!("/v1/chat/e2ee/keys?{}", query.join("&")),
            Body::Empty,
        )?;
        let users = v
            .get("users")
            .and_then(Value::as_object)
            .ok_or_else(|| bad("keys"))?;
        Ok(users
            .iter()
            .flat_map(|(user, list)| {
                list.as_array()
                    .into_iter()
                    .flatten()
                    .map(move |d| RemoteDevice {
                        user_id: user.clone(),
                        device_id: str_of(d, "device_id"),
                        curve25519: str_of(d, "curve25519"),
                    })
            })
            .filter(|d| !d.device_id.is_empty() && !d.curve25519.is_empty())
            .collect())
    }

    /// One one-time key per `(user_id, device_id)`; devices with none left are missing.
    pub fn e2ee_claim(&self, devices: &[(String, String)]) -> ApiResult<Vec<Claimed>> {
        let list: Vec<Value> = devices
            .iter()
            .map(|(u, d)| json!({ "user_id": u, "device_id": d }))
            .collect();
        let v = self.request(
            "POST",
            "/v1/chat/e2ee/keys/claim",
            Body::Json(json!({ "devices": list })),
        )?;
        Ok(v.get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|k| Claimed {
                user_id: str_of(k, "user_id"),
                device_id: str_of(k, "device_id"),
                key: str_of(k, "key"),
            })
            .collect())
    }

    /// Olm envelopes `(user_id, device_id, body)` for other devices' inboxes.
    pub fn e2ee_send_to_device(
        &self,
        sender_device_id: &str,
        messages: &[(String, String, String)],
    ) -> ApiResult<i64> {
        let list: Vec<Value> = messages
            .iter()
            .map(|(u, d, b)| json!({ "user_id": u, "device_id": d, "body": b }))
            .collect();
        let v = self.request(
            "POST",
            "/v1/chat/e2ee/to-device",
            Body::Json(json!({ "sender_device_id": sender_device_id, "messages": list })),
        )?;
        Ok(v.get("sent").and_then(Value::as_i64).unwrap_or(0))
    }

    /// Sends a Megolm envelope as an `encrypted` message (no mentions: the server cannot read it).
    pub fn send_encrypted(
        &self,
        chat_id: &str,
        envelope: &str,
        reply_to: Option<&str>,
        client_message_id: &str,
    ) -> ApiResult<Value> {
        let form = Form::new()
            .text("content", envelope)
            .text("message_type", "encrypted")
            .opt("reply_to", reply_to)
            .text("client_message_id", client_message_id)
            .finish();
        self.request("POST", &format!("/v1/chats/{chat_id}/messages"), form)
    }

    /// The device's waiting messages after `since` (those up to `since` are deleted), and the next
    /// `since`.
    pub fn e2ee_inbox(&self, device_id: &str, since: i64) -> ApiResult<(Vec<InboxMessage>, i64)> {
        let v = self.request(
            "GET",
            &format!(
                "/v1/chat/e2ee/to-device?device_id={}&since={since}",
                urlencoding::encode(device_id)
            ),
            Body::Empty,
        )?;
        let next = v
            .get("next_since")
            .and_then(Value::as_i64)
            .ok_or_else(|| bad("inbox"))?;
        let messages = v
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|m| InboxMessage {
                sender_user_id: str_of(m, "sender_user_id"),
                body: str_of(m, "body"),
            })
            .collect();
        Ok((messages, next))
    }
}
