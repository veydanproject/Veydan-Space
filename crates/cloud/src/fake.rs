// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A fake of `/cloud/v1/`, `GET /vault/v1/usage`, the objects of
//! `/vault/v1/o` and the escrow of `/vault/v1/escrow/` on loopback (axum), the
//! seams around the client (`Http` over reqwest, a `Signer` of one fixed
//! identity, a box of the lock in memory, a lock to confirm with) and a
//! mock app that has them all: what the tests of the module run against.
//! It answers as the contract says (cloud-api.md 3-5, 9) and checks NIP-98
//! the way the server does: `u` character by character, `method`,
//! `payload`, `created_at` within 60 s of its clock (`auth_expired` with
//! `server_time` else), and the Schnorr signature of every event, the
//! identity's and T's alike.

// A refusal of the fake is the answer itself, returned as it is.
#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Manager;
use veydan_recovery::pow;
use veydan_shell::seams::{
    code, CloudError, CloudReach, Http, HttpRequest, HttpResponse, LockBox, LockConfirm,
    SeamFuture, Signer, StorageHost, TempKey, VaultHosts, WireEvent,
};
use zeroize::Zeroizing;

use crate::activate::Activation;
use crate::api::{CloudApi, HttpCloud};
use crate::delete::LockGate;
use crate::escrow::testing::rules;
use crate::nip98::hex;

/// The key the fake signs its challenges with.
const SERVER_KEY: &[u8] = b"the key of the fake server";

/// The one key of activation the fake knows.
pub const KEY: &str = "7K2M-ABCD-EFGH-JKMN-PQRS";

/// The receipt of a deletion.
pub const RECEIPT: &str = "7K2M-ABCD-EFGH";

/// The secret of the fixed identity: a key of secp256k1 like any other.
fn identity_key() -> TempKey {
    TempKey::new(Zeroizing::new([0x3f; 32]))
}

fn npub() -> String {
    crate::nip98::temp_pub(&identity_key()).unwrap_or_default()
}

#[derive(Default)]
struct Server {
    /// The hosts in front of this one server, as in production: two.
    bases: Vec<String>,
    d: u8,
    /// What `POST …/recovery/request` requires beyond the challenge's `d`.
    required: u8,
    /// The first request of recovery under a raised `required` was refused,
    /// whatever its solution: the client always meets the 428 once.
    raised: bool,
    account: Option<Value>,
    deleted: bool,
    spent: Vec<Vec<u8>>,
    solved: u64,
    refuse: Option<(String, u32)>,
    requests: u64,
    last_path: Option<String>,
    open: Option<Value>,
    /// The recovery config of the identity, `{k, n, generation, set_hash}`.
    config: Option<Value>,
    /// A request needs a config (`404 not_configured` else), as the server
    /// says; off by default so that the tests of the client need none.
    strict_config: bool,
    /// A vcloud before 0.4.2: no `set_hash` (5.1, 5.2), no `abandon` (5.5a).
    older: bool,
    /// So many `PUT …/recovery/config` find another device's write of the
    /// same generation made a moment before (two devices that read one
    /// floor and took one generation).
    raced: u32,
    /// So many `PUT …/recovery/config` are written and their answer lost
    /// (a gateway that failed after the server wrote).
    lost: u32,
    /// The `deal` of the config recorded (5.1, 0.4.2).
    deal: Option<String>,
    /// So many `PUT …/recovery/config` never reach the server (a gateway
    /// that timed out before it): nothing is written.
    dropped: u32,
    /// What the next `PUT …/recovery/config` meet, one each, before the
    /// counters above ([`Fake::script_config`]).
    config_script: VecDeque<ConfigStep>,
    /// `DELETE …/recovery/config` fails on the server (`500`).
    refuse_deletes: bool,
    /// So many answers to `DELETE …/recovery/config` are lost after it.
    lost_deletes: u32,
    /// The config is answered under another generation than written (a
    /// server that went wrong).
    answer_other_generation: bool,
    /// How many requests of recovery were made: each has an id of its own,
    /// as the server's (16 random bytes).
    requests_made: u8,
    /// So many `POST …/recovery/request` are made and their answer lost (a
    /// gateway that failed after the server opened the request).
    lost_requests: u32,
    unserved_requests: u32,
    lost_abandons: u32,
    nonce_r: u8,
    /// The fake's clock minus the real one, in seconds.
    skew: i64,
    /// `METHOD path?query` of every request, in order.
    log: Vec<String>,
    /// Sign-ins to the web cabinet by id: `{method, state, npub?, …}` (16.2).
    web_logins: HashMap<String, Value>,
    /// The code sign-in is frozen until then (16.2 `web_login_freezes`).
    web_freeze: Option<u64>,
    /// Live sessions of the cabinet of the identity, in order.
    web_sessions: Vec<Value>,
    /// Actions of the cabinet waiting for the app, by id: their state.
    web_actions: HashMap<String, String>,
    /// The escrows at this host by address, as `PUT /vault/v1/escrow/…`
    /// left them.
    escrows: HashMap<String, Vec<u8>>,
    /// Their addresses as they were first written (the «latest» of a
    /// write without the words, the order of `GET /vault/v1/usage?escrow=1`).
    escrow_order: Vec<String>,
    /// The escrows of the last count of the account, and when it was:
    /// the line `escrow` of `GET /vault/v1/usage` and its `reconciled_at`
    /// are of that count, as vstore's (sixth review, 10). None: never
    /// counted; the first `usage` counts, as vstore's `ensure_counters`.
    counted_escrow: Option<u64>,
    reconciled_at: u64,
    /// A `PUT` of an escrow is refused with this word, as vstore refuses
    /// one over the quota.
    escrow_refused: Option<String>,
    /// How many `PUT`s of an escrow were refused so.
    escrow_refusals: u64,
    /// What the host tells of the escrows of the account
    /// (`GET /vault/v1/usage?escrow=1`).
    escrow_told: Told,
    /// The objects of the sync vault of the account (`/vault/v1/o`,
    /// spec/vstore.md §5): their bytes and when they were written.
    objects: BTreeMap<String, (Vec<u8>, u64)>,
    /// The host is one of before 0.4.2: its listing tells no times.
    objects_undated: bool,
    /// Every request of an object is answered with this status.
    objects_fail: Option<u16>,
    /// `layout` of `GET /vault/v1/usage`; 0: an older host, not sent.
    layout: u32,
    /// `state` of `GET /vault/v1/usage`; none: `free`.
    usage_state: Option<String>,
    /// The ids of the events of NIP-98 taken, when the test asks the fake
    /// to spend each event once as vstore and vcloud do
    /// ([`Fake::spend_events_once`]); none: an event is taken again.
    used_events: Mutex<Option<HashSet<String>>>,
}

/// [`Server::escrow_told`].
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// Every record of the account, for every host of the bucket.
    #[default]
    Whole,
    /// Its own rows alone, and it has none of this account
    /// (`across_hosts: false`): the lists of the bucket are not whole yet.
    OwnRows,
    /// Nothing: a vstore before 0.4.2 answers without `escrow`.
    Nothing,
}

impl Server {
    /// Unix seconds by the fake's clock.
    fn clock(&self) -> u64 {
        u64::try_from(now() as i64 + self.skew).unwrap_or(0)
    }

    /// The count of the account, as vstore's reconciliation makes it.
    fn reconcile(&mut self) {
        self.counted_escrow = Some(self.escrows.len() as u64);
        self.reconciled_at = self.clock();
    }
}

/// The fake server, with the counters a test reads.
/// What one `PUT …/recovery/config` meets ([`Fake::script_config`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStep {
    /// Written, and the gateway in front of the host times out: the client
    /// asks the next host.
    Lost,
    /// Not written: the server refuses with this status and word.
    Refused(u16, &'static str),
    /// Written, and answered `401 auth_replay`: the request was carried
    /// twice (a route that changed under it), the first copy was served
    /// and the answer of the second came back.
    Replayed,
}

pub struct Fake {
    server: Arc<Mutex<Server>>,
    down: Arc<AtomicBool>,
}

fn refuse(status: u16, word: &str, extra: Value) -> Response {
    let mut error = json!({ "code": word, "message": format!("the fake says {word}") });
    if let (Some(error), Some(extra)) = (error.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            error.insert(k.clone(), v.clone());
        }
    }
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        [("x-request-id", "9c")],
        Json(json!({ "error": error, "request_id": "9c" })),
    )
        .into_response()
}

fn ok(status: u16, body: Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    (status, Json(body)).into_response()
}

fn now() -> u64 {
    crate::api::now().unwrap_or(0)
}

/// The event of `Authorization`, checked against the request as the server
/// sees it; the signer when it holds.
fn signer_of(
    server: &Server,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<WireEvent, Response> {
    let header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| refuse(401, "auth_missing", json!({})))?;
    let encoded = header
        .strip_prefix("Nostr ")
        .ok_or_else(|| refuse(401, "auth_invalid", json!({})))?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| refuse(401, "auth_invalid", json!({})))?;
    let event: WireEvent =
        serde_json::from_slice(&bytes).map_err(|_| refuse(401, "auth_invalid", json!({})))?;
    let tag = |name: &str| {
        event
            .tags
            .iter()
            .find(|t| t.first().map(String::as_str) == Some(name))
            .and_then(|t| t.get(1).cloned())
    };
    // Each host checks its own URL: the one the request came to.
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or_default();
    let base = format!("http://{host}");
    if !server.bases.contains(&base) {
        // A host this server is not: the URL signed is not its own.
        return Err(refuse(401, "auth_url_mismatch", json!({})));
    }
    let url = format!("{base}{uri}");
    if event.kind != 27235 {
        return Err(refuse(401, "auth_invalid", json!({})));
    }
    if event.created_at.abs_diff(server.clock()) > 60 {
        return Err(refuse(
            401,
            "auth_expired",
            json!({ "server_time": server.clock() }),
        ));
    }
    if tag("u").as_deref() != Some(url.as_str()) {
        return Err(refuse(401, "auth_url_mismatch", json!({})));
    }
    let method_ok = tag("method").is_some_and(|m| m.eq_ignore_ascii_case(method.as_str()));
    let payload_ok = if body.is_empty() {
        tag("payload").is_none()
    } else {
        tag("payload").as_deref() == Some(hex(&Sha256::digest(body)).as_str())
    };
    if !method_ok || !payload_ok {
        return Err(refuse(401, "auth_invalid", json!({})));
    }
    {
        // The identity's or T's: the signature is checked as the server does.
        let id: [u8; 32] = Sha256::digest(
            json!([
                0,
                event.pubkey,
                event.created_at,
                event.kind,
                event.tags,
                event.content
            ])
            .to_string()
            .as_bytes(),
        )
        .into();
        let unhex = |s: &str| -> Vec<u8> {
            (0..s.len() / 2)
                .filter_map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
                .collect()
        };
        let secp = secp256k1::Secp256k1::verification_only();
        let key = secp256k1::XOnlyPublicKey::from_slice(&unhex(&event.pubkey));
        let sig = secp256k1::schnorr::Signature::from_slice(&unhex(&event.sig));
        let verified = match (key, sig) {
            (Ok(key), Ok(sig)) => secp.verify_schnorr(&sig, &id, &key).is_ok(),
            _ => false,
        };
        if hex(&id) != event.id || !verified {
            return Err(refuse(401, "auth_invalid", json!({})));
        }
    }
    // vstore and vcloud remember the id of every event they took and
    // refuse it again (`auth_replay`, vstore's `Nip98::use_once`).
    if let Some(used) = server.used_events.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        if !used.insert(event.id.clone()) {
            return Err(refuse(401, "auth_replay", json!({})));
        }
    }
    Ok(event)
}

/// Checks a solution as 3.2 does; the leading zeros of `h` when it holds.
fn check_pow(
    server: &mut Server,
    pow_value: &Value,
    purpose: pow::Purpose,
) -> Result<u32, Response> {
    let text = pow_value["challenge"].as_str().unwrap_or_default();
    let nonce = pow_value["nonce"]
        .as_u64()
        .ok_or_else(|| refuse(400, "bad_request", json!({})))?;
    let bytes = pow::from_base64url(text).map_err(|_| refuse(400, "pow_invalid", json!({})))?;
    let challenge = pow::Challenge::decode(&bytes, &[SERVER_KEY])
        .map_err(|_| refuse(400, "pow_invalid", json!({})))?;
    if challenge.purpose != purpose {
        return Err(refuse(400, "pow_invalid", json!({})));
    }
    if !challenge.is_fresh(now()) {
        return Err(refuse(400, "pow_expired", json!({})));
    }
    let h = pow::hash(&bytes, nonce).map_err(|_| refuse(400, "pow_invalid", json!({})))?;
    let zeros = pow::leading_zero_bits(&h);
    if zeros < u32::from(challenge.d) {
        return Err(refuse(400, "pow_wrong", json!({})));
    }
    if server.spent.contains(&bytes) {
        return Err(refuse(409, "pow_replayed", json!({})));
    }
    server.spent.push(bytes);
    server.solved += 1;
    Ok(zeros)
}

/// The effective limits of a plan, the same in an account (4.3) and in the
/// catalog (4.5): those of `free`, and a paid plan's own over them.
fn limits_of(plan: &str) -> Value {
    let mut limits = json!({
        "vault.files_bytes": 2147483648u64, "vault.text_bytes": 536870912u64,
        "vault.max_object_bytes": 67108864u64, "media.max_file_bytes": 20971520u64,
        "media.upload_per_day": 2147483648u64, "media.retention_days": 14,
    });
    if plan != "free" {
        limits["vault.files_bytes"] = json!(53687091200u64);
        limits["media.max_file_bytes"] = json!(1073741824u64);
    }
    limits
}

fn account_of(plan: &str) -> Value {
    let paid = plan != "free";
    json!({
        "npub": npub(), "state": if paid { "paid" } else { "free" }, "plan": plan,
        "until": if paid { json!(1793604345u64) } else { Value::Null }, "grace_until": null,
        "limits": limits_of(plan),
        "usage": { "as_of": 1791010000u64, "vault": { "files_bytes": 1234567, "text_bytes": 45678 },
                   "media": { "upload_today_bytes": 0, "storage_bytes": 7340032 } },
        "recovery": { "configured": false },
        "last_seen_at": now(), "server_time": now(),
        "retention": { "days": 14, "chosen": null, "plan_days": 14, "min": 3, "max": 14,
                       "steps": [3, 7, 14] },
    })
}

/// The account with the retention chosen as the server answers it: the
/// limit follows the effective days.
fn retained(mut account: Value, chosen: Option<u64>) -> Value {
    let days = chosen.unwrap_or(14);
    account["retention"]["chosen"] = json!(chosen);
    account["retention"]["days"] = json!(days);
    account["limits"]["media.retention_days"] = json!(days);
    account
}

/// An account as the fake answers it now: `server_time` by its clock.
fn timed(server: &Server, account: &Value) -> Value {
    let mut account = account.clone();
    account["server_time"] = json!(server.clock());
    // As the server: `recovery` is the config of the trusted people.
    account["recovery"] = match &server.config {
        Some(c) => json!({ "configured": true, "k": c["k"], "n": c["n"], "generation": c["generation"] }),
        None => json!({ "configured": false }),
    };
    account
}

async fn answer(
    axum::extract::State(server): axum::extract::State<Arc<Mutex<Server>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut s = server.lock().unwrap_or_else(|p| p.into_inner());
    s.requests += 1;
    s.last_path = Some(uri.to_string());
    s.log.push(format!("{method} {uri}"));
    let path = uri.path().to_string();
    let query = uri.query().unwrap_or_default().to_string();
    let json_body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let signed = |s: &Server| signer_of(s, &method, &uri, &headers, &body);
    match (method.as_str(), path.as_str()) {
        ("GET", "/cloud/v1/challenge") => {
            let purpose = match query.as_str() {
                "purpose=activate" => pow::Purpose::Activate,
                "purpose=recovery.request" => pow::Purpose::RecoveryRequest,
                _ => return refuse(400, "bad_request", json!({})),
            };
            s.nonce_r = s.nonce_r.wrapping_add(1);
            let challenge = pow::Challenge {
                ts: now(),
                d: s.d,
                purpose,
                r: [s.nonce_r; 8],
            };
            let text = pow::to_base64url(&challenge.encode(SERVER_KEY));
            ok(
                200,
                json!({ "challenge": text, "d": s.d, "purpose": purpose.as_str(), "expires_at": now() + 120 }),
            )
        }
        ("POST", "/cloud/v1/activate") => {
            if let Err(r) = signed(&s) {
                return r;
            }
            if let Some(account) = &s.account {
                return ok(200, timed(&s, account));
            }
            if json_body["pow"].is_null() {
                return refuse(400, "pow_invalid", json!({}));
            }
            if let Err(r) = check_pow(&mut s, &json_body["pow"], pow::Purpose::Activate) {
                return r;
            }
            if let Some((word, left)) = s.refuse.take() {
                if left > 1 {
                    s.refuse = Some((word.clone(), left - 1));
                }
                let status = if word == "pow_replayed" { 409 } else { 400 };
                return refuse(status, &word, json!({}));
            }
            let account = account_of("free");
            s.account = Some(account.clone());
            s.deleted = false;
            ok(201, timed(&s, &account))
        }
        ("GET", "/cloud/v1/account") => match signed(&s) {
            Err(r) => r,
            Ok(_) => match &s.account {
                Some(account) => {
                    // 4.3: `recovery` is the config of the identity.
                    let mut account = timed(&s, account);
                    if let Some(c) = &s.config {
                        account["recovery"] =
                            json!({ "configured": true, "k": c["k"], "n": c["n"], "generation": c["generation"] });
                        // 0.4.2: the `deal` recorded, absent when none.
                        if let Some(deal) = s.deal.as_ref().filter(|_| !s.older) {
                            account["recovery"]["deal"] = json!(deal);
                        }
                    }
                    ok(200, account)
                }
                None => refuse(404, "not_activated", json!({})),
            },
        },
        ("POST", "/cloud/v1/redeem") => {
            if let Err(r) = signed(&s) {
                return r;
            }
            if json_body["key"].as_str() != Some(KEY) {
                return refuse(404, "key_unknown", json!({}));
            }
            if s.account.is_none() {
                return refuse(404, "not_activated", json!({}));
            }
            let mut account = account_of("plus");
            account["subscription"] =
                json!({ "plan": "plus", "since": 1, "until": 1793604345u64, "source": "key:1" });
            s.account = Some(account.clone());
            ok(200, timed(&s, &account))
        }
        ("GET", "/cloud/v1/plans") => {
            // Stricter than the server, which does not read the header: the
            // client must not sign what nobody asks to be signed.
            if headers.contains_key("authorization") {
                return refuse(400, "bad_request", json!({}));
            }
            ok(
                200,
                json!({
                    "plans": [
                        { "id": "free", "name": "Free", "free": true, "period_days": 0, "sort": 0,
                          "limits": limits_of("free"), "prices": [] },
                        { "id": "plus", "name": "Plus", "free": false, "period_days": 30, "sort": 10,
                          "limits": limits_of("plus"),
                          "prices": [ { "currency": "USD", "amount_minor": 399, "period_days": 30 },
                                      { "currency": "USD", "amount_minor": 3990, "period_days": 365 } ] },
                    ],
                    "server_time": s.clock(),
                }),
            )
        }
        ("DELETE", "/cloud/v1/account") => {
            if let Err(r) = signed(&s) {
                return r;
            }
            if query != "confirm=DELETE" {
                return refuse(400, "confirm_required", json!({}));
            }
            if s.account.take().is_some() || s.deleted {
                s.deleted = true;
                return ok(
                    200,
                    json!({ "deleted_at": 1791012345u64, "receipt": RECEIPT }),
                );
            }
            refuse(404, "not_activated", json!({}))
        }
        ("PUT", "/cloud/v1/retention") | ("DELETE", "/cloud/v1/retention") => {
            if let Err(r) = signed(&s) {
                return r;
            }
            let Some(account) = s.account.clone() else {
                return refuse(404, "not_activated", json!({}));
            };
            let chosen = if method == Method::PUT {
                match json_body["days"].as_u64() {
                    Some(d) if d > 14 && [3, 7, 14, 30, 90].contains(&d) => {
                        return refuse(
                            403,
                            "plan_limit",
                            json!({ "limit": "media.retention_max_days", "max": 14 }),
                        )
                    }
                    Some(d) if [3, 7, 14].contains(&d) => Some(d),
                    _ => return refuse(400, "bad_request", json!({})),
                }
            } else {
                None
            };
            let account = retained(account, chosen);
            s.account = Some(account.clone());
            ok(200, timed(&s, &account))
        }
        ("PUT", "/cloud/v1/recovery/config") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                let (k, n) = (json_body["k"].as_u64(), json_body["n"].as_u64());
                if !matches!((k, n), (Some(k), Some(n)) if 2 <= k && k <= n && n <= 7) {
                    return refuse(400, "bad_request", json!({}));
                }
                let generation = json_body["generation"].as_u64().unwrap_or(0);
                let step = s.config_script.pop_front();
                if let Some(ConfigStep::Refused(status, word)) = step {
                    return refuse(status, word, json!({}));
                }
                if step == Some(ConfigStep::Lost) {
                    s.lost += 1;
                }
                if s.dropped > 0 {
                    s.dropped -= 1;
                    return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
                }
                if s.raced > 0 {
                    s.raced -= 1;
                    s.config = Some(json!({ "k": k, "n": n, "generation": generation, "updated_at": now(), "set_hash": null }));
                    s.deal = None;
                }
                let known = s.config.as_ref().and_then(|c| c["generation"].as_u64());
                // 5.1 (0.4.2): the same write again — its generation and
                // `deal` recorded — is answered with the config as it is.
                let deal = json_body.get("deal").and_then(Value::as_str).map(str::to_string).filter(|_| !s.older);
                if deal.as_deref().is_some_and(|d| d.len() != 64 || !d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))) {
                    return refuse(400, "bad_request", json!({}));
                }
                // 5.1: a statement of the set is kept only when the account
                // signed it and it is of the numbers and the hash written.
                let statement = match json_body.get("statement").filter(|v| !v.is_null() && !s.older) {
                    None => None,
                    Some(v) => {
                        let Ok(statement) = serde_json::from_value::<crate::statement::SetStatement>(v.clone()) else {
                            return refuse(400, "statement_invalid", json!({}));
                        };
                        let of_the_write = crate::statement::verify(&statement, &npub()).is_ok_and(|verified| {
                            Some(u64::from(verified.k)) == k
                                && Some(u64::from(verified.n)) == n
                                && u64::from(verified.generation) == generation
                                && json_body.get("set_hash").and_then(Value::as_str) == Some(crate::nip98::hex(&verified.set_hash).as_str())
                        });
                        if !of_the_write {
                            return refuse(400, "statement_invalid", json!({}));
                        }
                        Some(v.clone())
                    }
                };
                // The same write: its numbers and hash too (round 11, 3).
                let same = s.config.as_ref().is_some_and(|c| {
                    c["k"].as_u64() == k && c["n"].as_u64() == n && json_body.get("set_hash").unwrap_or(&Value::Null) == &c["set_hash"]
                });
                if deal.is_some() && deal == s.deal && known == Some(generation) && !same {
                    return refuse(409, "generation_stale", json!({ "generation": generation }));
                }
                if deal.is_some() && deal == s.deal && known == Some(generation) {
                    // The same write with a statement adds or replaces it;
                    // without one the statement kept stays.
                    if let (Some(statement), Some(c)) = (statement, s.config.as_mut()) {
                        c["statement"] = statement;
                    }
                    let config = s.config.clone().unwrap_or(Value::Null);
                    if s.lost > 0 {
                        s.lost -= 1;
                        return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
                    }
                    if step == Some(ConfigStep::Replayed) {
                        return refuse(401, "auth_replay", json!({}));
                    }
                    return ok(200, config);
                }
                // 5.1: below the record refused; with `expect_generation`,
                // any other record than the one read (0: none). A vcloud
                // before 0.4.2 ignores the field.
                let expected = json_body.get("expect_generation").and_then(Value::as_u64).filter(|_| !s.older);
                if known.is_some_and(|known| generation < known) || expected.is_some_and(|e| e != known.unwrap_or(0)) {
                    return refuse(409, "generation_stale", json!({ "generation": known.unwrap_or(0) }));
                }
                if s.older {
                    let config =
                        json!({ "k": k, "n": n, "generation": generation, "updated_at": now() });
                    s.config = Some(config.clone());
                    s.deal = None;
                    return ok(200, config);
                }
                // 5.1: absent keeps it under the same generation, clears it
                // under a greater one.
                let set_hash = match json_body.get("set_hash").filter(|h| !h.is_null()) {
                    Some(h) => match h.as_str() {
                        Some(h) if h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => json!(h),
                        _ => return refuse(400, "bad_request", json!({})),
                    },
                    None if known == Some(generation) => {
                        s.config.as_ref().map_or(Value::Null, |c| c["set_hash"].clone())
                    }
                    None => Value::Null,
                };
                // The statement goes the way of the hash: the one the write
                // carries, else the one recorded while the record it is of
                // stands (the generation, the numbers and the hash, and
                // the deal when the write names one).
                let stands = s.config.as_ref().filter(|c| {
                    known == Some(generation) && c["k"].as_u64() == k && c["n"].as_u64() == n && c["set_hash"] == set_hash
                        && (deal.is_none() || deal == s.deal)
                });
                let statement = statement.or_else(|| stands.and_then(|c| c.get("statement").cloned())).unwrap_or(Value::Null);
                let config = json!({ "k": k, "n": n, "generation": generation, "updated_at": now(), "set_hash": set_hash,
                                     "statement": statement });
                s.config = Some(config.clone());
                s.deal = deal;
                if s.lost > 0 {
                    // Written, and the gateway in front of this host timed
                    // out: the client asks the next host.
                    s.lost -= 1;
                    return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
                }
                if step == Some(ConfigStep::Replayed) {
                    return refuse(401, "auth_replay", json!({}));
                }
                if s.answer_other_generation {
                    let mut other = config;
                    other["generation"] = json!(generation + 1);
                    return ok(200, other);
                }
                ok(200, config)
            }
        },
        ("DELETE", "/cloud/v1/recovery/config") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                if s.refuse_deletes {
                    return refuse(500, "internal", json!({}));
                }
                // 0.4.2: `?expect_generation=N` deletes only that record.
                let expected = match query.strip_prefix("expect_generation=").filter(|_| !s.older) {
                    None => None,
                    Some(g) => match g.parse::<u32>() {
                        Ok(g) => Some(u64::from(g)),
                        Err(_) => return refuse(400, "bad_request", json!({})),
                    },
                };
                let known = s.config.as_ref().and_then(|c| c["generation"].as_u64());
                if let (Some(expected), Some(known)) = (expected, known) {
                    if expected != known {
                        return refuse(409, "generation_stale", json!({ "generation": known }));
                    }
                }
                s.config = None;
                s.deal = None;
                if let Some(open) = s.open.as_mut() {
                    if open["state"] == "open" {
                        open["state"] = json!("expired");
                        open["closed_at"] = json!(now());
                    }
                }
                if s.lost_deletes > 0 {
                    // Deleted, and the gateway in front of this host timed out.
                    s.lost_deletes -= 1;
                    return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
                }
                ok(200, json!({}))
            }
        },
        ("POST", "/cloud/v1/recovery/request") => {
            if s.unserved_requests > 0 {
                // A host whose gateway fails before the server hears of it.
                s.unserved_requests -= 1;
                return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
            }
            let event = match signed(&s) {
                Err(r) => return r,
                Ok(event) => event,
            };
            if json_body["temp_pub"].as_str() != Some(event.pubkey.as_str()) {
                return refuse(400, "temp_pub_mismatch", json!({}));
            }
            let zeros = match check_pow(&mut s, &json_body["pow"], pow::Purpose::RecoveryRequest) {
                Err(r) => return r,
                Ok(zeros) => zeros,
            };
            let raise = s.required > s.d && !s.raised;
            if raise || zeros < u32::from(s.required) {
                s.raised = true;
                let d = s.required;
                return refuse(428, "pow_insufficient", json!({ "d": d }));
            }
            if s.strict_config && s.config.is_none() {
                return refuse(404, "not_configured", json!({}));
            }
            if let Some(open) = s.open.as_ref().filter(|o| o["state"] == "open") {
                return refuse(
                    409,
                    "request_open",
                    json!({ "request_id": open["request_id"], "expires_at": open["expires_at"] }),
                );
            }
            let (k, n, set_hash, statement) = match &s.config {
                Some(c) => (c["k"].clone(), c["n"].clone(), c["set_hash"].clone(), c.get("statement").cloned().unwrap_or(Value::Null)),
                None => (json!(3), json!(5), Value::Null, Value::Null),
            };
            // An id of its own for every request, as the server's.
            let id = format!("{}{:02x}", "9c".repeat(15), 0x9cu8.wrapping_add(s.requests_made));
            s.requests_made = s.requests_made.wrapping_add(1);
            let request = json!({ "request_id": id, "npub": json_body["npub"], "temp_pub": event.pubkey, "state": "open",
                                  "created_at": now(), "expires_at": now() + 1800 });
            s.open = Some(request.clone());
            let mut made = json!({ "request_id": id, "k": k, "n": n, "created_at": now(), "expires_at": now() + 1800 });
            if !s.older {
                made["set_hash"] = set_hash;
                made["statement"] = statement;
            }
            if s.lost_requests > 0 {
                // Opened, and the gateway in front of this host timed out:
                // the client asks the next host with the proof it spent.
                s.lost_requests -= 1;
                return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
            }
            ok(201, made)
        }
        ("GET", "/cloud/v1/recovery/request") => {
            if headers.contains_key("authorization") {
                return refuse(400, "bad_request", json!({}));
            }
            match &s.open {
                Some(open)
                    if query == format!("npub={}", open["npub"].as_str().unwrap_or_default()) =>
                {
                    let mut shown = open.clone();
                    shown.as_object_mut().map(|o| o.remove("npub"));
                    ok(200, shown)
                }
                _ => refuse(404, "not_found", json!({})),
            }
        }
        ("POST", "/cloud/v1/recovery/cancel") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                // Lenient: a closed request answers `cancelled` too, where the
                // server would say `request_closed`; the tests of the client
                // cancel after a close.
                if let Some(open) = s.open.as_mut().filter(|o| o["state"] == "open") {
                    open["state"] = json!("cancelled");
                    open["closed_at"] = json!(now());
                }
                ok(
                    200,
                    json!({ "state": "cancelled", "frozen_until": now() + 7 * 86400 }),
                )
            }
        },
        ("POST", "/cloud/v1/recovery/close") => {
            let event = match signed(&s) {
                Err(r) => return r,
                Ok(event) => event,
            };
            // As the server: the request named, and only under its own T.
            let mine = s.open.as_ref().is_some_and(|o| {
                o["temp_pub"].as_str() == Some(event.pubkey.as_str()) && o["request_id"] == json_body["request_id"]
            });
            if !mine {
                return refuse(404, "not_found", json!({}));
            }
            if let Some(open) = s.open.as_mut() {
                match open["state"].as_str() {
                    Some("open") => {
                        open["state"] = json!("closed");
                        open["closed_at"] = json!(now());
                    }
                    Some("closed") => {}
                    _ => return refuse(409, "request_closed", json!({ "state": open["state"] })),
                }
            }
            ok(200, json!({ "state": "closed" }))
        }
        ("POST", "/cloud/v1/recovery/abandon") if !s.older => {
            let event = match signed(&s) {
                Err(r) => return r,
                Ok(event) => event,
            };
            // As the server: the request named, and only under its own T.
            let mine = s.open.as_ref().is_some_and(|o| {
                o["temp_pub"].as_str() == Some(event.pubkey.as_str()) && o["request_id"] == json_body["request_id"]
            });
            if !mine {
                return refuse(404, "not_found", json!({}));
            }
            if let Some(open) = s.open.as_mut() {
                match open["state"].as_str() {
                    Some("open") => {
                        open["state"] = json!("expired");
                        open["closed_at"] = json!(now());
                    }
                    Some("expired") => {}
                    _ => return refuse(409, "request_closed", json!({ "state": open["state"] })),
                }
            }
            if s.lost_abandons > 0 {
                // Given up, and the gateway in front of this host timed out.
                s.lost_abandons -= 1;
                return (StatusCode::GATEWAY_TIMEOUT, "gateway timeout").into_response();
            }
            ok(200, json!({ "state": "expired" }))
        }
        // The web cabinet (16.4): what the app does with it.
        ("GET", "/cloud/v1/web/login") => {
            if headers.contains_key("authorization") {
                return refuse(400, "bad_request", json!({}));
            }
            let id = query.strip_prefix("id=").unwrap_or_default();
            match s.web_logins.get(id) {
                Some(login) => {
                    let mut shown = login.clone();
                    shown.as_object_mut().map(|o| o.remove("npub"));
                    ok(200, shown)
                }
                None => refuse(404, "not_found", json!({})),
            }
        }
        ("POST", "/cloud/v1/web/approve") => {
            let event = match signed(&s) {
                Err(r) => return r,
                Ok(event) => event,
            };
            let id = json_body["id"].as_str().unwrap_or_default().to_string();
            let Some(login) = s.web_logins.get_mut(&id) else {
                return refuse(404, "not_found", json!({}));
            };
            if login["method"] != "qr" {
                return refuse(409, "method_mismatch", json!({}));
            }
            match login["state"].as_str() {
                Some("pending") => {
                    login["state"] = json!("approved");
                    login["npub"] = json!(event.pubkey);
                }
                Some("approved") if login["npub"] == json!(event.pubkey) => {}
                Some("expired") => return refuse(410, "login_expired", json!({})),
                _ => return refuse(409, "login_closed", json!({})),
            }
            ok(200, json!({ "state": "approved" }))
        }
        ("POST", "/cloud/v1/web/deny") => {
            let event = match signed(&s) {
                Err(r) => return r,
                Ok(event) => event,
            };
            let id = json_body["id"].as_str().unwrap_or_default().to_string();
            let until = s.clock() + 30 * 86400;
            let Some(login) = s.web_logins.get_mut(&id) else {
                return refuse(404, "not_found", json!({}));
            };
            let code = login["method"] == "code";
            if code && login["npub"] != json!(event.pubkey) {
                return refuse(404, "not_found", json!({}));
            }
            login["state"] = json!("denied");
            if code {
                s.web_freeze = Some(until);
                return ok(200, json!({ "state": "denied", "frozen_until": until }));
            }
            ok(200, json!({ "state": "denied" }))
        }
        ("POST", "/cloud/v1/web/confirm") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                let id = json_body["id"].as_str().unwrap_or_default().to_string();
                match s.web_actions.get_mut(&id) {
                    Some(state) if state == "pending" || state == "confirmed" => {
                        *state = "confirmed".into();
                        ok(200, json!({ "state": "confirmed" }))
                    }
                    Some(state) if state == "expired" => refuse(410, "action_expired", json!({})),
                    _ => refuse(404, "not_found", json!({})),
                }
            }
        },
        ("POST", "/cloud/v1/web/unfreeze") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                s.web_freeze = None;
                ok(200, json!({}))
            }
        },
        ("GET", "/cloud/v1/web/sessions") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                let mut body = json!({ "sessions": s.web_sessions });
                if let Some(until) = s.web_freeze {
                    body["freeze"] = json!({ "until": until });
                }
                ok(200, body)
            }
        },
        ("POST", "/cloud/v1/web/sessions/revoke") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                let before = s.web_sessions.len();
                if json_body["all"] == json!(true) {
                    s.web_sessions.clear();
                } else if let Some(id) = json_body["id"].as_str() {
                    s.web_sessions.retain(|w| w["id"] != id);
                } else {
                    return refuse(400, "bad_request", json!({}));
                }
                ok(200, json!({ "revoked": before - s.web_sessions.len() }))
            }
        },
        (method, p) if p.starts_with("/vault/v1/escrow/") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                let address = p.trim_start_matches("/vault/v1/escrow/").to_string();
                match method {
                    "PUT" if s.escrow_refused.is_some() => {
                        s.escrow_refusals += 1;
                        let word = s.escrow_refused.clone().unwrap_or_default();
                        refuse(403, &word, json!({}))
                    }
                    // As vstore 0.4.2 (`spec/vstore.md` §8), by the same
                    // rules as the fake behind the seam
                    // (`escrow::testing::rules`): the rule of the version
                    // and the words of a `PUT`. The fake is the bucket
                    // every host of it shares, so the rules hold through
                    // whichever host the request came.
                    "PUT" => {
                        let reads = headers.get("x-escrow-reads").and_then(|v| v.to_str().ok());
                        let s = &mut *s;
                        match rules::put(&mut s.escrows, &mut s.escrow_order, false, &address, &query, reads, &body) {
                            (status, "") => ok(status, json!({})),
                            (status, code) => refuse(status, code, json!({})),
                        }
                    }
                    "DELETE" => {
                        let reads = headers.get("x-escrow-reads").and_then(|v| v.to_str().ok());
                        match rules::delete(&mut s.escrows, &address, reads) {
                            (204, _) => StatusCode::NO_CONTENT.into_response(),
                            (status, code) => refuse(status, code, json!({})),
                        }
                    }
                    "GET" => match s.escrows.get(&address) {
                        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                        None => refuse(404, "not_found", json!({})),
                    },
                    "HEAD" => match s.escrows.get(&address) {
                        Some(bytes) => {
                            let etag = format!("\"{}\"", hex(&Sha256::digest(bytes)));
                            (StatusCode::OK, [("etag", etag)]).into_response()
                        }
                        None => StatusCode::NOT_FOUND.into_response(),
                    },
                    _ => refuse(405, "method_not_allowed", json!({})),
                }
            }
        },
        ("GET", "/vault/v1/usage") => match signed(&s) {
            Err(r) => r,
            Ok(_) => {
                if s.counted_escrow.is_none() {
                    s.reconcile();
                }
                let mut breakdown = vec![json!({ "prefix": "blobs/", "pool": "files", "bytes": 1500000000u64, "objects": 1700 })];
                // No line of zero, as the server.
                if let Some(objects) = s.counted_escrow.filter(|n| *n > 0) {
                    breakdown.push(json!({ "prefix": "escrow", "pool": "text", "bytes": 2588 * objects, "objects": objects }));
                }
                let mut usage = json!({
                        "as_of": s.clock(), "host": "eu-1", "plan": "free", "state": "free", "until": null,
                        "table_serial": 1842, "max_object_bytes": 67108864,
                        "pools": { "text": { "used": 1843200, "limit": 536870912, "objects": 412 },
                                   "files": { "used": 1932735283u64, "limit": 2147483648u64, "objects": 1803 } },
                        "breakdown": breakdown,
                        "reconciled_at": s.reconciled_at,
                    });
                if s.layout > 0 {
                    usage["layout"] = json!(s.layout);
                }
                if let Some(state) = s.usage_state.as_ref() {
                    usage["state"] = json!(state);
                }
                // What the account holds now, when asked (§6).
                if query == "escrow=1" {
                    let s = &mut *s;
                    match s.escrow_told {
                        Told::Whole => usage["escrow"] = rules::held(&s.escrows, &mut s.escrow_order),
                        Told::OwnRows => usage["escrow"] = json!({ "records": 0, "ids": [], "across_hosts": false }),
                        Told::Nothing => {}
                    }
                }
                ok(200, usage)
            }
        },
        (method, p) if p == "/vault/v1/o" || p.starts_with("/vault/v1/o/") => match signed(&s) {
            Err(r) => r,
            Ok(_) if s.objects_fail.is_some() => refuse(s.objects_fail.unwrap_or(500), "internal", json!({})),
            Ok(_) if p == "/vault/v1/o" => {
                let asked = |name: &str| {
                    query.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')).map(unescape)
                };
                let prefix = asked("prefix").unwrap_or_default();
                let after = asked("after");
                let found: Vec<(&String, u64)> = s
                    .objects
                    .iter()
                    .filter(|(key, _)| key.starts_with(&prefix) && after.as_ref().is_none_or(|a| *key > a))
                    .map(|(key, (_, at))| (key, *at))
                    .collect();
                let mut page = json!({ "keys": found.iter().map(|(key, _)| *key).collect::<Vec<_>>(), "next": null });
                if asked("modified").as_deref() == Some("1") && !s.objects_undated {
                    page["modified"] = json!(found.iter().map(|(_, at)| *at).collect::<Vec<_>>());
                }
                ok(200, page)
            }
            Ok(_) => {
                let key = unescape(p.trim_start_matches("/vault/v1/o/"));
                let etag = |bytes: &[u8]| format!("\"{}\"", hex(&Sha256::digest(bytes)));
                match method {
                    "GET" => match s.objects.get(&key) {
                        Some((bytes, _)) => (StatusCode::OK, [("etag", etag(bytes))], bytes.clone()).into_response(),
                        None => refuse(404, "not_found", json!({})),
                    },
                    "HEAD" => match s.objects.get(&key) {
                        Some((bytes, _)) => (StatusCode::OK, [("etag", etag(bytes))]).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    },
                    "PUT" if headers.get("if-none-match").is_some() && s.objects.contains_key(&key) => {
                        refuse(412, "precondition_failed", json!({}))
                    }
                    "PUT" => {
                        let at = s.clock();
                        s.objects.insert(key, (body.to_vec(), at));
                        ok(200, json!({ "etag": etag(&body), "bytes": body.len() }))
                    }
                    "DELETE" => {
                        s.objects.remove(&key);
                        StatusCode::NO_CONTENT.into_response()
                    }
                    _ => refuse(405, "method_not_allowed", json!({})),
                }
            }
        },
        _ => refuse(404, "not_found", json!({})),
    }
}

/// A key or a value of a query as it was before `%XX`.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let byte = match (bytes[i], text.get(i + 1..i + 3).and_then(|pair| u8::from_str_radix(pair, 16).ok())) {
            (b'%', Some(byte)) => {
                i += 2;
                byte
            }
            (byte, _) => byte,
        };
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Fake {
    /// A fake whose challenges ask for `d` leading zero bits.
    pub async fn start(d: u8) -> Self {
        // Two hosts in front of one server, as in production: the client
        // moves to the next after a failure of the network or of a gateway.
        let mut listeners = Vec::new();
        for _ in 0..2 {
            listeners.push(tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind"));
        }
        let bases = listeners
            .iter()
            .map(|l| format!("http://{}", l.local_addr().expect("addr")))
            .collect();
        let server = Arc::new(Mutex::new(Server {
            bases,
            d,
            required: d,
            ..Server::default()
        }));
        for listener in listeners {
            let app = axum::Router::new()
                .fallback(answer)
                .with_state(server.clone());
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
        }
        Self {
            server,
            down: Arc::new(AtomicBool::new(false)),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Server) -> T) -> T {
        f(&mut self.server.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The identity the fake signer signs as.
    pub fn npub(&self) -> String {
        npub()
    }

    /// Solutions checked and accepted, of any purpose.
    pub fn solved(&self) -> u64 {
        self.with(|s| s.solved)
    }

    /// Requests that reached the server.
    pub fn requests(&self) -> u64 {
        self.with(|s| s.requests)
    }

    /// The path and query of the last request.
    pub fn last_path(&self) -> Option<String> {
        self.with(|s| s.last_path.clone())
    }

    /// `METHOD path?query` of every request so far, in order.
    pub fn log(&self) -> Vec<String> {
        self.with(|s| s.log.clone())
    }

    /// The fake's clock runs `secs` ahead of the device's (behind when negative).
    pub fn skew_clock(&self, secs: i64) {
        self.with(|s| s.skew = secs);
    }

    /// The identity has a free account from now on.
    pub fn add_account(&self) {
        self.with(|s| s.account = Some(account_of("free")));
    }

    /// The escrows of other devices at this host: `objects` of them
    /// (none: none), and the account counted since, so that `GET
    /// /vault/v1/usage` lists them.
    pub fn usage_escrow(&self, objects: Option<u64>) {
        self.with(|s| {
            s.escrows.retain(|address, _| !address.starts_with("elsewhere-"));
            for n in 0..objects.unwrap_or(0) {
                // The first byte is the version of the format: 1.
                s.escrows.insert(format!("elsewhere-{n}"), b"\x01sealed elsewhere".to_vec());
            }
            s.reconcile();
        });
    }

    /// The hourly count of the account, as vstore's reconciliation: the
    /// escrows put or deleted since are in `GET /vault/v1/usage` from now.
    pub fn reconcile(&self) {
        self.with(Server::reconcile);
    }

    /// What the host tells of the escrows of the account from now on.
    pub fn escrow_told(&self, told: Told) {
        self.with(|s| s.escrow_told = told);
    }

    /// Every `PUT` of an escrow is refused with `word` (none: taken).
    pub fn refuse_escrow(&self, word: Option<&str>) {
        self.with(|s| s.escrow_refused = word.map(str::to_string));
    }

    /// How many `PUT`s of an escrow [`Self::refuse_escrow`] refused.
    pub fn escrow_refusals(&self) -> u64 {
        self.with(|s| s.escrow_refusals)
    }

    /// An escrow goes from the host, as a deletion by another device.
    pub fn drop_escrows(&self) {
        self.with(|s| s.escrows.clear());
    }

    /// The addresses of the escrows at this host.
    pub fn escrows(&self) -> Vec<String> {
        self.with(|s| s.escrows.keys().cloned().collect())
    }

    /// The host counts a vault in a catalogue (`layout` of the usage).
    pub fn set_layout(&self, layout: u32) {
        self.with(|s| s.layout = layout);
    }

    /// The state of the account in the usage of the host (none: `free`).
    pub fn set_usage_state(&self, state: Option<&str>) {
        self.with(|s| s.usage_state = state.map(str::to_string));
    }

    /// The base of the storage of the vault at the first host:
    /// `sync_cloud_hosts` of a device.
    pub fn vault_base(&self) -> String {
        format!("{}/vault", self.with(|s| s.bases.first().cloned().unwrap_or_default()))
    }

    /// The objects of the sync vault of the account with their bytes.
    pub fn objects(&self) -> BTreeMap<String, Vec<u8>> {
        self.with(|s| s.objects.iter().map(|(key, (bytes, _))| (key.clone(), bytes.clone())).collect())
    }

    /// An object written now, as another device writes it.
    pub fn put_object(&self, key: &str, bytes: &[u8]) {
        self.with(|s| {
            let at = s.clock();
            s.objects.insert(key.to_string(), (bytes.to_vec(), at));
        });
    }

    /// An object goes, as another device removes it.
    pub fn remove_object(&self, key: &str) {
        self.with(|s| s.objects.remove(key));
    }

    /// Time passes: every object was written `secs` earlier than it says.
    pub fn age_objects(&self, secs: u64) {
        self.with(|s| s.objects.values_mut().for_each(|(_, at)| *at = at.saturating_sub(secs)));
    }

    /// The host is one of before 0.4.2: its listing tells no times.
    pub fn undated_objects(&self, undated: bool) {
        self.with(|s| s.objects_undated = undated);
    }

    /// Every request of an object is answered with `status` (none: served).
    pub fn fail_objects(&self, status: Option<u16>) {
        self.with(|s| s.objects_fail = status);
    }

    /// From now on every event of NIP-98 is taken once, as vstore and
    /// vcloud take it: the same event again is `401 auth_replay`.
    pub fn spend_events_once(&self) {
        self.with(|s| *s.used_events.lock().unwrap_or_else(|p| p.into_inner()) = Some(HashSet::new()));
    }

    /// `storage[]` with the fake as its one host, and the messenger's way
    /// to it: what an `HttpEscrowStore` sends its escrows by.
    pub fn vault_hosts(&self) -> Arc<dyn VaultHosts> {
        Arc::new(FakeHosts { base: self.with(|s| s.bases.first().cloned().unwrap_or_default()), http: self.http() })
    }

    /// No recovery config, as `DELETE /cloud/v1/recovery/config` leaves it.
    pub fn clear_config(&self) {
        self.with(|s| s.config = None);
    }

    /// The recovery config of the trusted people, as `PUT
    /// /cloud/v1/recovery/config` leaves it.
    pub fn set_config(&self, k: u8, n: u8, generation: u32) {
        self.with(|s| s.config = Some(json!({ "k": k, "n": n, "generation": generation })));
    }

    /// The deal recorded with the config (5.1), or none: a config written
    /// by an app from before the deal was sent.
    pub fn set_deal(&self, deal: Option<&str>) {
        self.with(|s| s.deal = deal.map(str::to_string));
    }

    /// The account answers under `npub`: for a test whose device signs as
    /// another identity than the fake's.
    pub fn name_account(&self, npub: &str) {
        self.with(|s| {
            if let Some(account) = s.account.as_mut() {
                account["npub"] = json!(npub);
            }
        });
    }

    /// The next `times` activations with a good solution are refused with `word`.
    pub fn refuse_next_activations(&self, word: &str, times: u32) {
        self.with(|s| s.refuse = Some((word.to_string(), times)));
    }

    /// A request of recovery needs `d` leading zero bits.
    pub fn require(&self, d: u8) {
        self.with(|s| s.required = d);
    }

    /// A request of recovery needs a config, as on the server (5.2).
    pub fn require_config(&self) {
        self.with(|s| s.strict_config = true);
    }

    /// The fake is a vcloud before 0.4.2: it neither keeps nor answers
    /// `set_hash`, and knows no `abandon` (`404`).
    pub fn older_server(&self) {
        self.with(|s| {
            s.older = true;
            if let Some(c) = s.config.as_mut().and_then(Value::as_object_mut) {
                c.remove("set_hash");
                c.remove("statement");
            }
        });
    }

    /// The fake is a vcloud of 0.4.2 again, the config as it was kept.
    pub fn upgrade(&self) {
        self.with(|s| s.older = false);
    }

    /// The recovery config the identity wrote, `{k, n, generation, set_hash}`.
    pub fn config(&self) -> Option<Value> {
        self.with(|s| s.config.clone())
    }

    /// The config as a build before 0.4.2 wrote it: no `deal` recorded.
    pub fn forget_deal(&self) {
        self.with(|s| s.deal = None);
    }

    /// The next `times` writes of the config each find another device's
    /// write of the same generation, made a moment before.
    pub fn race_config(&self, times: u32) {
        self.with(|s| s.raced = times);
    }

    /// The next `times` answers to writes of the config are lost after the
    /// write (a gateway timeout): the first write of a client, and its
    /// repeat on the next host.
    pub fn lose_config_answers(&self, times: u32) {
        self.with(|s| s.lost = times);
    }

    /// The next writes of the config meet `steps`, one each in order,
    /// before the counters of the fake.
    pub fn script_config(&self, steps: impl IntoIterator<Item = ConfigStep>) {
        self.with(|s| s.config_script = steps.into_iter().collect());
    }

    /// The next `times` writes of the config never reach the server (a
    /// gateway timeout before it): the first try of a client, and its
    /// repeat on the next host.
    pub fn drop_config_writes(&self, times: u32) {
        self.with(|s| s.dropped = times);
    }

    /// The next `times` answers to `DELETE …/recovery/config` are lost
    /// after it (a gateway timeout).
    pub fn lose_delete_answers(&self, times: u32) {
        self.with(|s| s.lost_deletes = times);
    }

    /// The config is answered under another generation than written, from
    /// now on.
    pub fn answer_another_generation(&self) {
        self.with(|s| s.answer_other_generation = true);
    }

    /// `DELETE …/recovery/config` fails on the server from now on, or not.
    pub fn refuse_config_deletes(&self, refuse: bool) {
        self.with(|s| s.refuse_deletes = refuse);
    }

    /// The threshold the server answers for the config, whatever the shares
    /// say (a config written by another device, a stale one).
    pub fn set_config_k(&self, k: u8) {
        self.with(|s| {
            if let Some(c) = s.config.as_mut() {
                c["k"] = json!(k);
            }
        });
    }

    /// The hash of the set the server answers, whatever the owner wrote (a
    /// reissue under way, a write that failed, a build before 0.4.2).
    pub fn set_config_hash(&self, hash: Option<&str>) {
        self.with(|s| {
            if let Some(c) = s.config.as_mut() {
                c["set_hash"] = hash.map_or(Value::Null, |h| json!(h));
            }
        });
    }

    /// The statement of the set the server keeps with the config (5.1).
    pub fn statement(&self) -> Option<Value> {
        self.with(|s| s.config.as_ref().and_then(|c| c.get("statement").filter(|v| !v.is_null()).cloned()))
    }

    /// The statement the server answers, whatever the owner wrote: a server
    /// that withholds it (`None`), serves an older one or one it changed.
    pub fn set_statement(&self, statement: Option<Value>) {
        self.with(|s| {
            if let Some(c) = s.config.as_mut() {
                c["statement"] = statement.unwrap_or(Value::Null);
            }
        });
    }

    /// So many `POST …/recovery/request` open the request and lose their
    /// answer.
    pub fn lose_request_answers(&self, times: u32) {
        self.with(|s| s.lost_requests = times);
    }

    /// So many `POST …/recovery/request` meet a gateway that fails before
    /// the server hears of them: with [`Self::lose_request_answers`] after
    /// it, the answer is lost on the last host the client has.
    pub fn leave_requests_unserved(&self, times: u32) {
        self.with(|s| s.unserved_requests = times);
    }

    /// So many `POST …/recovery/abandon` give the request up and lose
    /// their answer.
    pub fn lose_abandon_answers(&self, times: u32) {
        self.with(|s| s.lost_abandons = times);
    }

    /// The id of the request the fake holds, in any state.
    pub fn request_id(&self) -> Option<String> {
        self.with(|s| s.open.as_ref().and_then(|o| o["request_id"].as_str().map(str::to_string)))
    }

    /// The state of the one request the fake knows: `open`, `cancelled`,
    /// `closed`, `expired`.
    pub fn request_state(&self) -> Option<String> {
        self.with(|s| {
            s.open
                .as_ref()
                .and_then(|o| o["state"].as_str().map(str::to_string))
        })
    }

    /// The request expires now, as the task of the server does once a minute.
    pub fn expire_request(&self) {
        self.with(|s| {
            if let Some(open) = s.open.as_mut().filter(|o| o["state"] == "open") {
                open["state"] = json!("expired");
                open["closed_at"] = json!(now());
            }
        });
    }

    /// A sign-in to the web cabinet waits for approval: `qr` without an
    /// npub, `code` for the identity (16.2).
    pub fn add_web_login(&self, id: &str, method: &str) {
        let npub = if method == "code" {
            json!(npub())
        } else {
            Value::Null
        };
        self.with(|s| {
            let at = s.clock();
            s.web_logins.insert(
                id.to_string(),
                json!({ "id": id, "method": method, "state": "pending", "npub": npub, "country": "DE",
                        "ua_family": "chrome", "created_at": at, "expires_at": at + 120 }),
            );
        });
    }

    /// Who approved the sign-in `id`, as the server keeps it.
    pub fn web_login_npub(&self, id: &str) -> Option<String> {
        self.with(|s| {
            s.web_logins
                .get(id)
                .and_then(|l| l["npub"].as_str().map(str::to_string))
        })
    }

    /// A live session of the cabinet for the identity.
    pub fn add_web_session(&self, id: &str) {
        self.with(|s| {
            let at = s.clock();
            s.web_sessions.push(json!({ "id": id, "method": "qr", "created_at": at, "last_seen_at": at,
                                         "country": "DE", "ua_family": "firefox", "current": false }));
        });
    }

    /// An action of the cabinet waits for the app's confirmation.
    pub fn add_web_action(&self, id: &str) {
        self.with(|s| {
            s.web_actions.insert(id.to_string(), "pending".into());
        });
    }

    /// The network to the fake fails from now on.
    pub fn go_down(&self) {
        self.down.store(true, Ordering::SeqCst);
    }

    /// The fake answers again after [`Self::go_down`].
    pub fn come_back(&self) {
        self.down.store(false, Ordering::SeqCst);
    }

    /// The reach of the project's servers: the two hosts of the fake.
    pub fn reach(&self) -> CloudReach {
        CloudReach::Veydan {
            hosts: self.with(|s| s.bases.clone()),
        }
    }

    /// The seam `Http` to the fake.
    pub fn http(&self) -> Arc<dyn Http> {
        Arc::new(LoopHttp {
            reach: self.reach(),
            down: self.down.clone(),
            sent: Arc::new(AtomicU64::new(0)),
        })
    }

    /// The client over the fake.
    pub fn client(&self) -> HttpCloud {
        HttpCloud::new(self.http(), Arc::new(FixedSigner))
    }

    /// The client of a process that dies at a request: every `method` to a
    /// path with `path` in it reaches the fake and is served, and its
    /// answer is never read — the call does not return. The test drops it,
    /// as the death of the process drops everything after the request.
    pub fn client_dying_at(&self, method: &'static str, path: &'static str) -> HttpCloud {
        HttpCloud::new(Arc::new(DyingHttp { inner: self.http(), method, path }), Arc::new(FixedSigner))
    }

    /// A mock app with the seams of the messenger, the client, a box in
    /// memory, no lock set and the state of an activation.
    pub fn app(&self) -> tauri::App<tauri::test::MockRuntime> {
        self.app_locked(None)
    }

    /// [`Fake::app`] whose lock is set with `secret` (none: no lock).
    pub fn app_locked(&self, secret: Option<&str>) -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_app();
        veydan_shell::provide::<dyn Http, _, _>(app.handle(), self.http());
        veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(FixedSigner));
        let boxed: Arc<dyn LockBox> = Arc::new(MemoryBox::default());
        veydan_shell::provide::<dyn LockBox, _, _>(app.handle(), boxed);
        let gate: Arc<dyn LockGate> = Arc::new(FakeLock(secret.map(str::to_string)));
        veydan_shell::provide::<dyn LockGate, _, _>(app.handle(), gate);
        crate::offer(app.handle());
        app.manage(Activation::default());
        app
    }
}

/// A lock that confirms its one secret, or no lock at all.
pub struct FakeLock(pub Option<String>);

impl LockGate for FakeLock {
    fn confirm<'a>(&'a self, secret: Option<&'a str>) -> SeamFuture<'a, LockConfirm> {
        Box::pin(async move {
            Ok(match (&self.0, secret) {
                (None, _) => LockConfirm::NoLock,
                (Some(mine), Some(given)) if mine == given => LockConfirm::Confirmed,
                _ => LockConfirm::Wrong,
            })
        })
    }
}

/// `Http` over reqwest to loopback.
/// The hosts of the vault over the fake ([`Fake::vault_hosts`]).
struct FakeHosts {
    base: String,
    http: Arc<dyn Http>,
}

impl VaultHosts for FakeHosts {
    fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>> {
        let host = StorageHost { url: format!("{}/vault", self.base), regions: vec!["*".into()], priority: 0 };
        Box::pin(async move { Ok(vec![host]) })
    }

    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        self.http.send(request)
    }
}

/// [`Fake::client_dying_at`].
struct DyingHttp {
    inner: Arc<dyn Http>,
    method: &'static str,
    path: &'static str,
}

impl Http for DyingHttp {
    fn reach(&self) -> SeamFuture<'_, CloudReach> {
        self.inner.reach()
    }

    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        Box::pin(async move {
            let dies = request.method == self.method && request.url.contains(self.path);
            let answer = self.inner.send(request).await;
            if dies {
                std::future::pending::<()>().await;
            }
            answer
        })
    }
}

struct LoopHttp {
    reach: CloudReach,
    down: Arc<AtomicBool>,
    sent: Arc<AtomicU64>,
}

impl Http for LoopHttp {
    fn reach(&self) -> SeamFuture<'_, CloudReach> {
        let reach = self.reach.clone();
        Box::pin(async move { Ok(reach) })
    }

    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        Box::pin(async move {
            if self.down.load(Ordering::SeqCst) {
                return Err(CloudError::new(code::TRANSPORT, "the network is down"));
            }
            self.sent.fetch_add(1, Ordering::SeqCst);
            // No proxy and a deadline: the system proxy, which the features
            // of the workspace turn on, could hold a loopback request forever.
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?;
            let method = reqwest::Method::from_bytes(request.method.as_bytes())
                .map_err(|e| CloudError::new(code::BAD_REQUEST, e.to_string()))?;
            let mut builder = client.request(method, &request.url).body(request.body);
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder
                .send()
                .await
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(n, v)| Some((n.as_str().to_string(), v.to_str().ok()?.to_string())))
                .collect();
            let body = response
                .bytes()
                .await
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?
                .to_vec();
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

/// A `Signer` of the fixed identity: events of NIP-98 signed with its key
/// (Schnorr, as the messenger's signer signs), now or at a given time.
pub struct FixedSigner;

/// What the signer of the app signs (`nip98_event` of
/// `crates/messenger-app/src/cloud_seams.rs`): the one rule of the shell,
/// which that function asks too (`nip98_signs`). The fixed signer refuses
/// the rest as the app does, so that no test passes on an event the app
/// would not sign — the statement of a set of shares among them (row 122
/// of the plan: a statement signed for a word that is no address passed
/// every test here and would have failed every write of a config in the
/// app).
fn signs(method: &str, url: &str) -> Result<(), CloudError> {
    veydan_shell::seams::nip98_signs(method, url)
}

impl Signer for FixedSigner {
    fn pubkey(&self) -> SeamFuture<'_, String> {
        Box::pin(async { Ok(npub()) })
    }
    fn nip98<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload: Option<[u8; 32]>,
    ) -> SeamFuture<'a, WireEvent> {
        Box::pin(async move {
            signs(method, url)?;
            crate::nip98::event_by(&identity_key(), method, url, payload, now())
        })
    }
    fn nip98_at<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload: Option<[u8; 32]>,
        created_at: u64,
    ) -> SeamFuture<'a, WireEvent> {
        Box::pin(async move {
            signs(method, url)?;
            crate::nip98::event_by(&identity_key(), method, url, payload, created_at)
        })
    }
    fn nip44_encrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "fixed")) })
    }
    fn nip44_decrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "fixed")) })
    }
}

/// A box of the lock in memory, which a test may close.
#[derive(Default)]
pub struct MemoryBox {
    values: Mutex<HashMap<String, Vec<u8>>>,
    closed: AtomicBool,
}

impl MemoryBox {
    /// The lock closes: reads and writes say `locked`.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// A copy of what is kept now, as another box.
    pub fn snapshot(&self) -> Self {
        let values = self.values.lock().unwrap_or_else(|p| p.into_inner()).clone();
        Self { values: Mutex::new(values), closed: AtomicBool::new(false) }
    }

    /// What is kept now, by key: to see that a refusal wrote nothing.
    pub fn kept(&self) -> BTreeMap<String, Vec<u8>> {
        self.values.lock().unwrap_or_else(|p| p.into_inner()).clone().into_iter().collect()
    }

    /// Everything kept goes, as a device that lost its data.
    pub fn clear(&self) {
        self.values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    fn open(&self) -> Result<(), CloudError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(CloudError::new(code::LOCKED, "closed"));
        }
        Ok(())
    }
}

impl LockBox for MemoryBox {
    fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
        Box::pin(async move {
            self.open()?;
            let values = self.values.lock().unwrap_or_else(|p| p.into_inner());
            Ok(values.get(key).cloned().map(Zeroizing::new))
        })
    }
    fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.open()?;
            self.values
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key.to_string(), value.to_vec());
            Ok(())
        })
    }
    fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.values
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(key);
            Ok(())
        })
    }
}

/// The client asks the account through the fake: the plumbing holds.
#[tokio::test]
async fn the_fake_answers_the_client() {
    let fake = Fake::start(2).await;
    let api = fake.client();
    assert_eq!(
        api.account().await.map_err(|e| e.code),
        Err("not_activated".to_string())
    );
    fake.add_account();
    assert_eq!(api.account().await.map(|a| a.plan), Ok("free".to_string()));
    assert_eq!(fake.requests(), 2);
}
