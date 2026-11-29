// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What is said to a push server and what it answers.
//!
//! The protocol belongs to the server (`services/push/spec/protocol.md`). These
//! types are the client's copy of it, and `tests/golden` is the client's
//! copy of the server's examples: the tests read them, so a drift between
//! the two shows up as a failed test and not on a user's phone.
//!
//! What the client reads is read loosely: a field or a value a newer server
//! adds must not break an older app.

use serde::{Deserialize, Serialize};

/// Which service carries pushes to the device, and the device's address there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum Channel {
    Fcm { token: String },
    /// An iPhone (`spec/protocol.md`, "Through APNs"): the device token as
    /// hex, and the environment of APNs that gave it. A token of one
    /// environment is no token at the other, so the server must know which
    /// host to send to.
    Apns {
        token: String,
        /// `production` or `sandbox`.
        environment: String,
        /// The PushKit (VoIP) token, hex, of the same environment: the
        /// server sends the invitations to a call to it as VoIP pushes,
        /// which the app must report to CallKit. Absent: calls ring by an
        /// alert to `token`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voip_token: Option<String>,
    },
    /// Through the gateway, at a private push server (`spec/protocol.md`,
    /// "The gateway"): the ticket the gateway issued for the token of this
    /// device, and the push key of the device every push is sealed to.
    Gateway {
        /// 64 hex characters.
        ticket: String,
        /// The push key of the device: x-only secp256k1, 64 hex
        /// characters, made for pushes alone.
        pubkey: String,
    },
}

impl Channel {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Fcm { .. } => "fcm",
            Self::Apns { .. } => "apns",
            Self::Gateway { .. } => "gateway",
        }
    }

    /// What the push service knows the device by: the token of FCM or of
    /// APNs, the ticket of a gateway.
    pub fn token(&self) -> &str {
        match self {
            Self::Fcm { token } | Self::Apns { token, .. } => token,
            Self::Gateway { ticket, .. } => ticket,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    pub dm: bool,
    pub groups: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { dm: true, groups: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayWatch {
    pub url: String,
    pub dm: bool,
    pub groups: bool,
}

/// A group to watch, and what tells its events from those of strangers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupWatch {
    /// 64 hex characters.
    pub id: String,
    /// Keys of the group's marks, one or two, 64 hex characters each: made
    /// from the group's keys, they open nothing. The server pushes an
    /// event of the group only when one of them made a mark on it.
    pub keys: Vec<String>,
}

/// Everything about the device, sent whole every time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePut {
    pub app_id: String,
    pub channel: Channel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    pub prefs: Prefs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_key: Option<String>,
    pub relays: Vec<RelayWatch>,
    /// The groups to watch.
    pub groups: Vec<GroupWatch>,
}

/// What the server does with a relay the device named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayStatus {
    Ok,
    Pending,
    NotAllowed,
    Invalid,
    Restricted,
    Unreachable,
    /// A word of a newer server.
    #[serde(other)]
    Unknown,
}

impl RelayStatus {
    /// Will pushes come for what arrives on this relay.
    pub fn watched(self) -> bool {
        matches!(self, Self::Ok | Self::Pending)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAnswer {
    pub url: String,
    pub status: RelayStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAnswer {
    pub device_id: String,
    pub expires_at: u64,
    #[serde(default)]
    pub relays: Vec<RelayAnswer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestAnswer {
    /// `delivered`, `dead_token`, `rejected`, `retry`.
    pub outcome: String,
    pub trace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
    #[serde(default)]
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ErrorDetail {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub server_time: Option<u64>,
}

/// What a server says about itself before anything is sent to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    pub version: String,
    #[serde(default)]
    pub apps: Vec<AppInfo>,
    #[serde(default)]
    pub relays: Option<RelayPolicy>,
    /// A private push server: the gateway it wakes devices through, and
    /// the key it seals pushes with. Absent on every other server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewayInfo>,
    /// A gateway: it issues tickets. Absent on a server that does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tickets: Option<TicketsInfo>,
}

/// `gateway` of `/v1/info`, on a private push server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayInfo {
    /// The gateway, where the device takes its tickets.
    pub url: String,
    /// The public half of the key this server seals pushes with, 64 hex
    /// characters: `sender` of every sealed push of this server.
    pub sender: String,
}

/// `tickets` of `/v1/info`, on a gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketsInfo {
    /// How long a ticket lives.
    pub days: u32,
    /// Live tickets a device holds at most; the oldest goes when one more
    /// is asked for.
    pub per_device: u32,
}

/// Body of `POST /v1/tickets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketAsk {
    /// A device the signer registered at the gateway with its token.
    pub device_id: String,
}

/// Answer of `POST /v1/tickets`: the ticket, said this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketIssued {
    /// 64 hex characters.
    pub ticket: String,
    /// Unix seconds.
    pub expires_at: u64,
}

/// Answer of `GET /v1/tickets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketList {
    #[serde(default)]
    pub tickets: Vec<TicketView>,
}

/// One live ticket of the signer, as the gateway shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketView {
    /// The first 8 hex of the ticket, and `…`.
    pub ticket: String,
    pub device_id: String,
    pub issued_at: u64,
    pub expires_at: u64,
    /// `null` when never woken.
    #[serde(default)]
    pub last_wake_at: Option<u64>,
}

impl TicketView {
    /// The hex the gateway shows of the ticket, without the `…`.
    pub fn prefix(&self) -> &str {
        self.ticket.trim_end_matches('…')
    }
}

/// Body of `POST /v1/gateway/wake`, from a private push server: the client
/// never sends it, and reads it in its tests only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub ticket: String,
    pub blob: String,
    pub sender: String,
    /// High priority at the push service: the push of a call only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: String,
    #[serde(default)]
    pub providers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayPolicy {
    pub policy: String,
    #[serde(default)]
    pub allowed: Vec<String>,
}

impl Info {
    /// Does the server push to this app through this service.
    pub fn serves(&self, app_id: &str, provider: &str) -> bool {
        self.apps
            .iter()
            .any(|a| a.id == app_id && a.providers.iter().any(|p| p == provider))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const TOKEN: &str = "8d3f4c2a1b0e9f8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b3a2f1e0d9c8b7a6f5e4d";
    const VOIP: &str = "3c9e7a1f5b2d8c4e6a0f9b3d7e1c5a8f2b6d0e4c9a7f3b1d5e8c2a6f0b4d9e7c";

    /// The registration of an iPhone as the server writes it in `golden`
    /// (`spec/protocol.md`, "Through APNs"): both tokens.
    fn apns_example() -> Value {
        let path = format!("{}/tests/golden/device_put_apns.json", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn an_iphone_registers_as_the_protocol_writes() {
        let example = apns_example();
        let mut put: DevicePut = serde_json::from_value(example.clone()).unwrap();
        assert_eq!(
            put.channel,
            Channel::Apns { token: TOKEN.into(), environment: "production".into(), voip_token: Some(VOIP.into()) }
        );
        assert_eq!(serde_json::to_value(&put).unwrap(), example, "sent word for word");

        for environment in ["production", "sandbox"] {
            for voip_token in [Some(VOIP.to_string()), None] {
                put.channel =
                    Channel::Apns { token: TOKEN.into(), environment: environment.into(), voip_token: voip_token.clone() };
                let sent = serde_json::to_value(&put).unwrap();
                let mut expected = example.clone();
                expected["channel"]["environment"] = json!(environment);
                if voip_token.is_none() {
                    // Left out, not `null`: a server before 0.8.0 reads the
                    // channel as it always did.
                    expected["channel"].as_object_mut().unwrap().remove("voip_token");
                }
                assert_eq!(sent, expected);
                let back: DevicePut = serde_json::from_value(sent).unwrap();
                assert_eq!(back, put);
                assert_eq!((back.channel.provider(), back.channel.token()), ("apns", TOKEN));
            }
        }
    }

    #[test]
    fn an_apns_channel_without_its_environment_is_not_read() {
        // The server would refuse it: a token is of one host or the other.
        let channel = json!({ "provider": "apns", "token": TOKEN });
        assert!(serde_json::from_value::<Channel>(channel).is_err());
    }
}
