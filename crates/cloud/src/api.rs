// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `CloudApi`: the client of Veydan Cloud the module offers through the
//! shell (services/cloud/spec/cloud-api.md §12) — to its own screens, to
//! the backend `cloud` of sync and to the modules that come later. One
//! place parses the errors and keeps the host and the server's clock, and
//! the screens are tested against a fake one.
//!
//! The types are the bodies of the contract: `/cloud/v1/` (sections 3-5)
//! and `GET /vault/v1/usage` (spec/vstore.md §6). Unknown fields are
//! ignored (2.1).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use veydan_shell::seams::{
    code, CloudError, CloudReach, Http, HttpRequest, HttpResponse, SeamFuture, Signer, TempKey,
    WireEvent,
};
use veydan_sync::storage::Storage;

use crate::nip98;

/// What a proof of work is for (3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    #[serde(rename = "activate")]
    Activate,
    #[serde(rename = "recovery.request")]
    RecoveryRequest,
}

/// `GET /cloud/v1/challenge` (3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub challenge: String,
    pub d: u8,
    pub purpose: Purpose,
    pub expires_at: u64,
}

/// A solved challenge, as a request carries it (3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pow {
    pub challenge: String,
    pub nonce: u64,
}

/// The state of an account in the answers (2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    Free,
    Paid,
    Grace,
    Suspended,
}

/// `GET /cloud/v1/account` (4.3), also the answer of 4.1 and 4.2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub npub: String,
    pub state: AccountState,
    pub plan: String,
    pub until: Option<u64>,
    pub grace_until: Option<u64>,
    /// A plan bought while another runs, from the day that one ends (4.3).
    #[serde(default)]
    pub next: Option<NextPlan>,
    /// The effective limits of the plan, by their keys (`vault.files_bytes`, …).
    #[serde(default)]
    pub limits: BTreeMap<String, u64>,
    pub usage: Option<AccountUsage>,
    pub recovery: Option<RecoveryInfo>,
    pub last_seen_at: Option<u64>,
    pub server_time: Option<u64>,
    /// Only in the answer of `POST /cloud/v1/redeem` (4.2).
    pub subscription: Option<Subscription>,
    /// How long the media of chats is kept and what the account may choose;
    /// an older server sends none.
    #[serde(default)]
    pub retention: Option<Retention>,
}

/// The retention of the media of chats of an account (`retention` of the
/// account): the effective days, the choice, the plan's default and the
/// steps on offer between `min` and `max`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Retention {
    #[serde(default)]
    pub days: u64,
    /// The account's own choice; none while the plan's default applies.
    #[serde(default)]
    pub chosen: Option<u64>,
    #[serde(default)]
    pub plan_days: u64,
    #[serde(default)]
    pub min: u64,
    #[serde(default)]
    pub max: u64,
    #[serde(default)]
    pub steps: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    pub as_of: Option<u64>,
    pub vault: Option<VaultUsage>,
    pub media: Option<MediaUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultUsage {
    pub files_bytes: u64,
    pub text_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaUsage {
    pub upload_today_bytes: u64,
    pub storage_bytes: u64,
}

/// The numbers of the recovery config (4.3, 5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryInfo {
    pub configured: bool,
    pub k: Option<u8>,
    pub n: Option<u8>,
    pub generation: Option<u32>,
    /// The deal recorded with the config (0.4.2, 5.1): by it a device knows
    /// its own write whose answer was lost. None from an older vcloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deal: Option<String>,
}

/// The plan that starts when the current one ends (4.3 `next`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextPlan {
    pub plan: String,
    pub since: u64,
    pub until: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub plan: String,
    pub since: u64,
    pub until: Option<u64>,
    pub source: String,
}

/// `DELETE /cloud/v1/account?confirm=DELETE` (4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deleted {
    pub deleted_at: u64,
    pub receipt: String,
}

/// `GET /cloud/v1/plans` (4.5): the plans on offer, in the order the
/// server gives them (the owner's `sort`, then the id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plans {
    pub plans: Vec<PlanOffer>,
    pub server_time: Option<u64>,
}

/// One plan of the catalog (4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOffer {
    /// The word [`Account::plan`] carries for an account on this plan.
    pub id: String,
    pub name: String,
    /// The plan an account starts on.
    pub free: bool,
    /// 0 for a plan without a term.
    pub period_days: u32,
    pub sort: i64,
    /// The effective limits, by the keys and in the numbers of
    /// [`Account::limits`] of an account on this plan.
    #[serde(default)]
    pub limits: BTreeMap<String, u64>,
    /// By currency, then by period; none for a plan that is not sold.
    #[serde(default)]
    pub prices: Vec<PlanPrice>,
}

/// One price of a plan (4.5), in the minor units of its currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPrice {
    pub currency: String,
    pub amount_minor: i64,
    pub period_days: u32,
}

/// `PUT /cloud/v1/recovery/config` (5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryConfig {
    pub k: u8,
    pub n: u8,
    pub generation: u32,
    pub updated_at: u64,
    /// Hex SHA-256 of the commit of the set in force (5.1, vcloud 0.4.2);
    /// `None` from an older vcloud or when none was written.
    #[serde(default)]
    pub set_hash: Option<String>,
    /// The statement of the set vcloud keeps with the config (5.1,
    /// [`crate::statement`]); `None` from a vcloud that keeps none, when
    /// none was written, or when what it answers is of no form this build
    /// reads.
    #[serde(default, deserialize_with = "statement_or_none")]
    pub statement: Option<crate::statement::SetStatement>,
}

/// The statement in an answer of vcloud, or none when the field is of
/// another form than a text and an event: what vcloud serves there is not
/// trusted, and a field this build does not read never keeps the answer —
/// the config written, the request made — from being read.
fn statement_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<crate::statement::SetStatement>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// A request of recovery: the answer of `POST …/recovery/request` (5.2,
/// with `k` and `n`) or of `GET …/recovery/request` (5.3, with `temp_pub`
/// and `state`, and `closed_at` once it is `closed`, `cancelled` or
/// `expired`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryRequest {
    pub request_id: String,
    pub temp_pub: Option<String>,
    pub state: Option<String>,
    pub k: Option<u8>,
    pub n: Option<u8>,
    pub created_at: u64,
    pub expires_at: u64,
    /// When the request stopped being `open` (5.3); the trusted person
    /// sees it for 24 hours after.
    pub closed_at: Option<u64>,
    /// The hash of the set in force the owner wrote (5.2, vcloud 0.4.2):
    /// the asker keeps only the answers of that set. `None` from an older
    /// vcloud or an owner who has not written it yet.
    #[serde(default)]
    pub set_hash: Option<String>,
    /// The statement of the set the owner signed (5.2,
    /// [`crate::statement`]), as vcloud keeps it: not believed until its
    /// signature is checked against the account asked for. `None` from a
    /// vcloud that keeps none, an owner who wrote none, an answer read
    /// by `GET` (5.3), or a field of no form this build reads.
    #[serde(default, deserialize_with = "statement_or_none")]
    pub statement: Option<crate::statement::SetStatement>,
}

/// `POST /cloud/v1/recovery/cancel` (5.4): `cancelled`, or `expired` when
/// the request ran out before the owner said no.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cancelled {
    pub state: String,
    pub frozen_until: Option<u64>,
}

/// `POST /cloud/v1/recovery/close` (5.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub state: String,
}

/// `GET /vault/v1/usage` of one host (spec/vstore.md §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub as_of: u64,
    pub host: String,
    pub plan: String,
    pub state: AccountState,
    pub until: Option<u64>,
    pub table_serial: u64,
    pub max_object_bytes: u64,
    /// `text` and `files` (§9).
    pub pools: BTreeMap<String, Pool>,
    #[serde(default)]
    pub breakdown: Vec<UsageLine>,
    pub reconciled_at: Option<u64>,
    /// The media of chats of the key as this host counts them (§6); an
    /// older host does not send it.
    #[serde(default)]
    pub media: Option<UsageMedia>,
    /// The shared storage of the plan, `storage.total_bytes`: text, files
    /// and media together (§6, §9); an older host does not send it.
    #[serde(default)]
    pub total: Option<UsageTotal>,
    /// 2: the host counts a vault in a catalogue by the segment after it
    /// (§4, §9, decision 20), so a re-creation of the vault may start; an
    /// older host does not send it (0).
    #[serde(default)]
    pub layout: u32,
}

/// `media` of `GET /vault/v1/usage`: the bytes of the key's media of chats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageMedia {
    pub used: u64,
    /// `media.storage_bytes` of the plan; none: no limit of its own.
    #[serde(default)]
    pub limit: Option<u64>,
    /// False: the host has no index of media and counts only what went
    /// through it.
    #[serde(default)]
    pub known: bool,
    #[serde(default)]
    pub reconciled_at: Option<u64>,
}

/// `total` of `GET /vault/v1/usage`: text + files + media.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotal {
    pub used: u64,
    /// `storage.total_bytes` of the plan; none: no shared storage.
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pool {
    pub used: u64,
    pub limit: u64,
    pub objects: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLine {
    pub prefix: String,
    pub pool: String,
    pub bytes: u64,
    pub objects: u64,
}

/// `GET /cloud/v1/web/login?id=` (16.4): a sign-in to the web cabinet as
/// the screen of approval shows it before anything is pressed; never the
/// npub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebLogin {
    pub id: String,
    /// `qr` or `code`.
    pub method: String,
    /// `pending`, `approved`, `denied`, `expired`, `used`.
    pub state: String,
    /// Two capital letters, or empty when the cabinet did not know.
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub ua_family: String,
    pub created_at: u64,
    pub expires_at: u64,
}

/// The answer of `POST /cloud/v1/web/approve|deny|confirm` (16.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebState {
    pub state: String,
    /// `deny` of a sign-in by code: the code sign-in is frozen until then.
    #[serde(default)]
    pub frozen_until: Option<u64>,
}

/// One live session of the web cabinet (16.3 `sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSession {
    pub id: String,
    /// `qr` or `code`.
    pub method: String,
    pub created_at: u64,
    pub last_seen_at: u64,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub ua_family: String,
    /// The session that asks: always false for the app, which has none.
    #[serde(default)]
    pub current: bool,
}

/// The freeze of the code sign-in (16.2 `web_login_freezes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFreeze {
    pub until: u64,
}

/// `GET /cloud/v1/web/sessions` (16.4). `freeze` only from a server that
/// reports it (the contract names it in `me` of 16.3); without it the app
/// offers no button to lift it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSessions {
    pub sessions: Vec<WebSession>,
    #[serde(default)]
    pub freeze: Option<WebFreeze>,
}

/// `POST /cloud/v1/web/sessions/revoke` (16.4): how many sessions ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebRevoked {
    pub revoked: u64,
}

/// The client of Veydan Cloud (cloud-api.md §12). Requests of the identity
/// are signed through the messenger's `Signer`, those of a procedure by its
/// key T; the hosts come from the manifest, one per session.
pub trait CloudApi: Send + Sync {
    /// `GET /cloud/v1/account` (4.3).
    fn account(&self) -> SeamFuture<'_, Account>;
    /// `POST /cloud/v1/activate` (4.1).
    fn activate(&self, pow: Option<Pow>) -> SeamFuture<'_, Account>;
    /// `POST /cloud/v1/redeem` (4.2).
    fn redeem<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Account>;
    /// `DELETE /cloud/v1/account?confirm=DELETE` (4.4).
    fn delete(&self) -> SeamFuture<'_, Deleted>;
    /// `GET /cloud/v1/plans`, not signed (4.5): an identity without an
    /// account reads the catalog too.
    fn plans(&self) -> SeamFuture<'_, Plans>;
    /// `PUT /cloud/v1/recovery/config` (5.1), with the hash of the set in
    /// force when it is known, and `expect`: the generation of vcloud's
    /// record read as the floor of this deal (0: none) — written only over
    /// that record, `generation_stale` otherwise (vcloud 0.4.2, round 9 of
    /// the review, 3). `deal`: the hash of the deal written, so that the
    /// same write sent again to the next host after a lost answer is
    /// answered as written (round 10, 1). `set`: the text of the statement
    /// of the set ([`crate::statement::Stated::text`]), which the client
    /// signs with the identity and sends beside the numbers.
    #[allow(clippy::too_many_arguments)]
    fn recovery_config_put(
        &self,
        k: u8,
        n: u8,
        generation: u32,
        set_hash: Option<String>,
        expect: Option<u32>,
        deal: Option<String>,
        set: Option<String>,
    ) -> SeamFuture<'_, RecoveryConfig>;
    /// `DELETE /cloud/v1/recovery/config` (5.1); with `expect`, only the
    /// record of that generation (`generation_stale` otherwise, 0.4.2).
    fn recovery_config_delete(&self, expect: Option<u32>) -> SeamFuture<'_, ()>;
    /// `POST /cloud/v1/recovery/request`, signed by T (5.2); on
    /// `pow_insufficient` it takes a new challenge, works to `error.d` and
    /// tries once more (3.4).
    fn recovery_request<'a>(
        &'a self,
        npub: &'a str,
        t: &'a TempKey,
        pow: Pow,
    ) -> SeamFuture<'a, RecoveryRequest>;
    /// `GET /cloud/v1/recovery/request`, not signed by the identity (5.3).
    fn recovery_request_get<'a>(&'a self, npub: &'a str)
        -> SeamFuture<'a, Option<RecoveryRequest>>;
    /// `POST /cloud/v1/recovery/cancel` (5.4).
    fn recovery_cancel<'a>(&'a self, request_id: &'a str) -> SeamFuture<'a, Cancelled>;
    /// `POST /cloud/v1/recovery/close`, signed by T (5.5).
    fn recovery_close<'a>(&'a self, request_id: &'a str, t: &'a TempKey) -> SeamFuture<'a, Closed>;
    /// `POST /cloud/v1/recovery/abandon`, signed by T (5.5a, vcloud 0.4.2):
    /// a request that cannot go on expires at once, with no card.
    fn recovery_abandon<'a>(&'a self, request_id: &'a str, t: &'a TempKey) -> SeamFuture<'a, Closed>;
    /// `GET /cloud/v1/challenge` (3.1); a new one for every `pow_insufficient`.
    fn challenge(&self, purpose: Purpose) -> SeamFuture<'_, Challenge>;
    /// The backend `CloudStorage` (spec/vstore.md §14) under `prefix`, on the
    /// host of `storage[]` chosen for the session.
    fn storage<'a>(&'a self, prefix: &'a str) -> SeamFuture<'a, Arc<dyn Storage>>;
    /// `GET /vault/v1/usage` of the same host (spec/vstore.md §6).
    fn usage(&self) -> SeamFuture<'_, Usage>;
    /// `GET /cloud/v1/web/login?id=`, not signed (16.4).
    fn web_login<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebLogin>;
    /// `POST /cloud/v1/web/approve` (16.4).
    fn web_approve<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState>;
    /// `POST /cloud/v1/web/deny` (16.4).
    fn web_deny<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState>;
    /// `POST /cloud/v1/web/confirm` (16.4).
    fn web_confirm<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState>;
    /// `POST /cloud/v1/web/unfreeze` (16.4).
    fn web_unfreeze(&self) -> SeamFuture<'_, ()>;
    /// `GET /cloud/v1/web/sessions` (16.4).
    fn web_sessions(&self) -> SeamFuture<'_, WebSessions>;
    /// `POST /cloud/v1/web/sessions/revoke` (16.4): one session, or all
    /// of them for `None`.
    fn web_sessions_revoke<'a>(&'a self, id: Option<&'a str>) -> SeamFuture<'a, WebRevoked>;
    /// `PUT /cloud/v1/delegates` (§17.2): a key of a channel's staff counted as mine.
    fn delegate_put<'a>(&'a self, delegate: &'a veydan_shell::seams::DelegatePut) -> SeamFuture<'a, ()>;
    /// `DELETE /cloud/v1/delegates?pubkey=` (§17.2): revoked, its files stay mine.
    fn delegate_revoke<'a>(&'a self, pubkey: &'a str) -> SeamFuture<'a, ()>;
    /// `PUT /cloud/v1/retention { days }`: the account keeps the media of
    /// its chats that long; `plan_limit` above the cap of the plan.
    fn retention_set(&self, days: u64) -> SeamFuture<'_, Account>;
    /// `DELETE /cloud/v1/retention`: back to the days of the plan.
    fn retention_reset(&self) -> SeamFuture<'_, Account>;
}

/// The client of a product whose messenger offers no way to the hosts of
/// the project: every call fails with `no_host`.
pub struct Unconfigured;

fn no_host<'a, T: Send + 'a>() -> SeamFuture<'a, T> {
    Box::pin(async {
        Err(CloudError::new(
            code::NO_HOST,
            "no host of Veydan Cloud is known on this device",
        ))
    })
}

impl CloudApi for Unconfigured {
    fn account(&self) -> SeamFuture<'_, Account> {
        no_host()
    }
    fn activate(&self, _pow: Option<Pow>) -> SeamFuture<'_, Account> {
        no_host()
    }
    fn redeem<'a>(&'a self, _key: &'a str) -> SeamFuture<'a, Account> {
        no_host()
    }
    fn delete(&self) -> SeamFuture<'_, Deleted> {
        no_host()
    }
    fn plans(&self) -> SeamFuture<'_, Plans> {
        no_host()
    }
    fn recovery_config_put(
        &self,
        _k: u8,
        _n: u8,
        _generation: u32,
        _set_hash: Option<String>,
        _expect: Option<u32>,
        _deal: Option<String>,
        _set: Option<String>,
    ) -> SeamFuture<'_, RecoveryConfig> {
        no_host()
    }
    fn recovery_config_delete(&self, _expect: Option<u32>) -> SeamFuture<'_, ()> {
        no_host()
    }
    fn recovery_request<'a>(
        &'a self,
        _npub: &'a str,
        _t: &'a TempKey,
        _pow: Pow,
    ) -> SeamFuture<'a, RecoveryRequest> {
        no_host()
    }
    fn recovery_request_get<'a>(
        &'a self,
        _npub: &'a str,
    ) -> SeamFuture<'a, Option<RecoveryRequest>> {
        no_host()
    }
    fn recovery_cancel<'a>(&'a self, _request_id: &'a str) -> SeamFuture<'a, Cancelled> {
        no_host()
    }
    fn recovery_close<'a>(
        &'a self,
        _request_id: &'a str,
        _t: &'a TempKey,
    ) -> SeamFuture<'a, Closed> {
        no_host()
    }
    fn recovery_abandon<'a>(
        &'a self,
        _request_id: &'a str,
        _t: &'a TempKey,
    ) -> SeamFuture<'a, Closed> {
        no_host()
    }
    fn challenge(&self, _purpose: Purpose) -> SeamFuture<'_, Challenge> {
        no_host()
    }
    fn storage<'a>(&'a self, _prefix: &'a str) -> SeamFuture<'a, Arc<dyn Storage>> {
        no_host()
    }
    fn usage(&self) -> SeamFuture<'_, Usage> {
        no_host()
    }
    fn web_login<'a>(&'a self, _id: &'a str) -> SeamFuture<'a, WebLogin> {
        no_host()
    }
    fn web_approve<'a>(&'a self, _id: &'a str) -> SeamFuture<'a, WebState> {
        no_host()
    }
    fn web_deny<'a>(&'a self, _id: &'a str) -> SeamFuture<'a, WebState> {
        no_host()
    }
    fn web_confirm<'a>(&'a self, _id: &'a str) -> SeamFuture<'a, WebState> {
        no_host()
    }
    fn web_unfreeze(&self) -> SeamFuture<'_, ()> {
        no_host()
    }
    fn web_sessions(&self) -> SeamFuture<'_, WebSessions> {
        no_host()
    }
    fn web_sessions_revoke<'a>(&'a self, _id: Option<&'a str>) -> SeamFuture<'a, WebRevoked> {
        no_host()
    }
    fn delegate_put<'a>(&'a self, _delegate: &'a veydan_shell::seams::DelegatePut) -> SeamFuture<'a, ()> {
        no_host()
    }
    fn delegate_revoke<'a>(&'a self, _pubkey: &'a str) -> SeamFuture<'a, ()> {
        no_host()
    }
    fn retention_set(&self, _days: u64) -> SeamFuture<'_, Account> {
        no_host()
    }
    fn retention_reset(&self) -> SeamFuture<'_, Account> {
        no_host()
    }
}

/// What a refusal of a server carries besides its word (section 9): the
/// difficulty of `pow_insufficient`, the clock of `auth_expired`, the wait
/// of `rate_limited`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub error: CloudError,
    /// `error.d` of `428 pow_insufficient`.
    pub d: Option<u8>,
    /// `error.server_time` of `401 auth_expired`.
    pub server_time: Option<u64>,
    /// The header `Retry-After` of `429` and `503`, in seconds.
    pub retry_after: Option<u64>,
}

impl From<CloudError> for Refusal {
    fn from(error: CloudError) -> Self {
        Self {
            error,
            d: None,
            server_time: None,
            retry_after: None,
        }
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorFields,
    request_id: Option<String>,
}

#[derive(Deserialize)]
struct ErrorFields {
    code: String,
    #[serde(default)]
    message: String,
    d: Option<u8>,
    server_time: Option<u64>,
    /// `plan_limit`: the limit that refused and its cap.
    limit: Option<String>,
    max: Option<u64>,
}

/// Unix seconds of this device.
pub(crate) fn now() -> Result<u64, CloudError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| CloudError::new(code::CRYPTO, "the clock of the device is before 1970"))
}

/// The refusal in an answer that is not a success (2.2): the body of the
/// contract when there is one, else a word from the status alone.
pub fn refusal_of(answer: &HttpResponse) -> Refusal {
    let retry_after = answer
        .header("retry-after")
        .and_then(|v| v.trim().parse().ok());
    let header_id = answer.header("x-request-id").map(str::to_string);
    let Ok(body) = serde_json::from_slice::<ErrorBody>(&answer.body) else {
        let word = match answer.status {
            401 => "auth_invalid",
            404 => "not_found",
            413 => "payload_too_large",
            429 => "rate_limited",
            _ => "internal",
        };
        let mut error = CloudError::new(word, format!("the server answered {}", answer.status));
        error.request_id = header_id;
        return Refusal {
            retry_after,
            ..Refusal::from(error)
        };
    };
    let mut message = body.error.message;
    if let (Some(server), Ok(here)) = (body.error.server_time, now()) {
        if body.error.code == "auth_expired" {
            let skew = here as i64 - server as i64;
            message = format!("the clock of this device differs from the server's by {skew} s");
        }
    }
    if let (true, Some(limit)) = (body.error.code == "plan_limit", &body.error.limit) {
        message = match body.error.max {
            Some(max) => format!("{message} ({limit}: {max})"),
            None => format!("{message} ({limit})"),
        };
    }
    let mut error = CloudError::new(&body.error.code, message);
    error.request_id = body.request_id.or(header_id);
    Refusal {
        error,
        d: body.error.d,
        server_time: body.error.server_time,
        retry_after,
    }
}

/// A gateway that answered for a host whose service did not (nginx 502,
/// 503, 504 with a page of its own): the host failed, as a network does.
fn gateway_failed(answer: &HttpResponse) -> bool {
    matches!(answer.status, 502..=504) && serde_json::from_slice::<ErrorBody>(&answer.body).is_err()
}

/// Who signs a request (2.3).
#[derive(Clone, Copy)]
enum Auth<'a> {
    /// The identity, through the messenger's `Signer`.
    Identity,
    /// The temporary key of a procedure.
    Temp(&'a TempKey),
    /// Nobody: `challenge`, `plans` and `GET …/recovery/request`.
    Anonymous,
}

fn not_hex64(text: &str) -> bool {
    text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `id` is an id of the web cabinet (a sign-in, an action, a
/// session): 16 hex in lower case (16.2). It goes into a query, so nothing
/// else is sent.
pub fn is_web_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn web_id(id: &str) -> Result<(), CloudError> {
    if is_web_id(id) {
        Ok(())
    } else {
        Err(CloudError::new(
            code::BAD_REQUEST,
            "the id is 16 hex in lower case",
        ))
    }
}

/// The server's clock in an answer of success (4.3 `server_time`).
#[derive(Deserialize)]
struct ServerTime {
    server_time: Option<u64>,
}

/// The client of Veydan Cloud over the seams of the messenger: its way to
/// the hosts of the project (`Http`) and its key (`Signer`). One host per
/// session, the first that answers; another only after a failure of the
/// network (cloud-api.md §12). It keeps the offset of the server's clock
/// (`server_time` of 4.3 and of `auth_expired`, 2.2) and signs at the
/// server's time, so a device whose clock is off still gets in.
pub struct HttpCloud {
    http: Arc<dyn Http>,
    signer: Arc<dyn Signer>,
    session: Mutex<Option<String>>,
    /// The server's clock minus this device's, in seconds.
    offset: Mutex<i64>,
}

impl HttpCloud {
    /// A client over the seams the messenger offers. Also the way for a
    /// test or an e2e run to point the module at any `/cloud/`: an `Http`
    /// whose `reach` names `http://127.0.0.1:<port>`, as the fake's does.
    pub fn new(http: Arc<dyn Http>, signer: Arc<dyn Signer>) -> Self {
        Self {
            http,
            signer,
            session: Mutex::new(None),
            offset: Mutex::new(0),
        }
    }

    /// The offset of the server's clock learnt so far, in seconds.
    pub fn clock_offset(&self) -> i64 {
        *self
            .offset
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Learns the server's clock from a `server_time` it sent.
    fn learn_clock(&self, server_time: u64) {
        let Ok(here) = now() else {
            return;
        };
        let offset = i64::try_from(server_time).unwrap_or(i64::MAX)
            - i64::try_from(here).unwrap_or(i64::MAX);
        *self
            .offset
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = offset;
    }

    /// Unix seconds by the server's clock, as far as it is known.
    fn server_now(&self) -> Result<u64, CloudError> {
        let here = i64::try_from(now()?).unwrap_or(i64::MAX);
        Ok(u64::try_from(here.saturating_add(self.clock_offset())).unwrap_or(0))
    }

    /// The event of the identity at the server's time: `nip98` while the
    /// clocks agree, `nip98_at` once an offset is known (a signer that
    /// cannot sign at a given time signs now).
    async fn identity_event(
        &self,
        method: &str,
        url: &str,
        payload: Option<[u8; 32]>,
    ) -> Result<WireEvent, CloudError> {
        if self.clock_offset() == 0 {
            return self.signer.nip98(method, url, payload).await;
        }
        let at = self.server_now()?;
        match self.signer.nip98_at(method, url, payload, at).await {
            Err(e) if e.is(code::NOT_SUPPORTED) => self.signer.nip98(method, url, payload).await,
            done => done,
        }
    }

    fn session(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn keep(&self, host: &str) {
        *self
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(host.to_string());
    }

    /// The hosts to try, the one of the session first.
    async fn hosts(&self) -> Result<Vec<String>, CloudError> {
        let mut hosts = match self.http.reach().await? {
            CloudReach::Veydan { hosts } if !hosts.is_empty() => hosts,
            CloudReach::Veydan { .. } => {
                return Err(CloudError::new(
                    code::NO_HOST,
                    "the manifest names no host of Veydan Cloud",
                ))
            }
            CloudReach::Own => {
                return Err(CloudError::new(
                    code::NO_HOST,
                    "the servers in use are the user's own: Veydan Cloud is not asked",
                ))
            }
            // A clean install recovering (the rendezvous of the trusted people,
            // the close of a restore) reaches the project before the choice.
            CloudReach::Unchosen { hosts } if !hosts.is_empty() => hosts,
            CloudReach::Unchosen { .. } => {
                return Err(CloudError::new(code::NO_HOST, "no servers are chosen yet"))
            }
        };
        if let Some(kept) = self.session() {
            if let Some(i) = hosts.iter().position(|h| *h == kept) {
                let host = hosts.remove(i);
                hosts.insert(0, host);
            }
        }
        Ok(hosts)
    }

    /// One request of the contract; the body of a success, or the refusal.
    /// A signed request refused with `auth_expired` and the server's clock
    /// is signed again at that clock and sent once more (2.2: the client
    /// checks the clock before it complains).
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
        auth: Auth<'_>,
    ) -> Result<Vec<u8>, Refusal> {
        let body = match body {
            Some(value) => serde_json::to_vec(&value)
                .map_err(|e| CloudError::new(code::BAD_REQUEST, e.to_string()))?,
            None => Vec::new(),
        };
        match self.send_once(method, path, &body, auth).await {
            Err(Refusal {
                error,
                server_time: Some(server_time),
                ..
            }) if error.is("auth_expired") && !matches!(auth, Auth::Anonymous) => {
                self.learn_clock(server_time);
                self.send_once(method, path, &body, auth).await
            }
            done => done,
        }
    }

    /// [`HttpCloud::request`] once, over the hosts of the session.
    async fn send_once(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        auth: Auth<'_>,
    ) -> Result<Vec<u8>, Refusal> {
        let payload = nip98::payload_hash(body);
        let mut failed: Option<CloudError> = None;
        for host in self.hosts().await? {
            let url = format!("{host}{path}");
            let mut headers = vec![("accept".to_string(), "application/json".to_string())];
            if !body.is_empty() {
                headers.push(("content-type".into(), "application/json".into()));
            }
            let event = match auth {
                Auth::Identity => Some(self.identity_event(method, &url, payload).await?),
                Auth::Temp(t) => Some(nip98::event_by(
                    t,
                    method,
                    &url,
                    payload,
                    self.server_now()?,
                )?),
                Auth::Anonymous => None,
            };
            if let Some(event) = event {
                headers.push(("authorization".into(), nip98::authorization(&event)?));
            }
            let sent = self
                .http
                .send(HttpRequest {
                    method: method.to_string(),
                    url,
                    headers,
                    body: body.to_vec(),
                })
                .await;
            let answer = match sent {
                Err(e) if e.is(code::TRANSPORT) => {
                    failed = Some(e);
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok(answer) if gateway_failed(&answer) => {
                    failed = Some(CloudError::new(
                        code::TRANSPORT,
                        format!("the gateway of {host} answered {}", answer.status),
                    ));
                    continue;
                }
                Ok(answer) => answer,
            };
            self.keep(&host);
            if (200..300).contains(&answer.status) {
                if let Ok(ServerTime {
                    server_time: Some(server_time),
                }) = serde_json::from_slice(&answer.body)
                {
                    self.learn_clock(server_time);
                }
                return Ok(answer.body);
            }
            return Err(refusal_of(&answer));
        }
        let why = failed.map_or_else(|| "no host to ask".to_string(), |e| e.message);
        Err(CloudError::new(
            code::NO_HOST,
            format!("no host of Veydan Cloud answered: {why}"),
        )
        .into())
    }

    /// [`HttpCloud::request`] read as `T`.
    async fn ask<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
        auth: Auth<'_>,
    ) -> Result<T, Refusal> {
        let bytes = self.request(method, path, body, auth).await?;
        serde_json::from_slice(&bytes).map_err(|e| {
            Refusal::from(CloudError::new(
                "internal",
                format!("the answer of the server does not read: {e}"),
            ))
        })
    }

    /// `POST …/recovery/request` once, the refusal whole.
    async fn request_once(
        &self,
        npub: &str,
        t: &TempKey,
        pow: &Pow,
    ) -> Result<RecoveryRequest, Refusal> {
        let body = serde_json::json!({ "npub": npub, "temp_pub": nip98::temp_pub(t)?, "pow": pow });
        self.ask(
            "POST",
            "/cloud/v1/recovery/request",
            Some(body),
            Auth::Temp(t),
        )
        .await
    }

    /// [`Self::request_once`], and on `pow_insufficient` a new challenge
    /// worked to the difficulty asked, once (3.4).
    async fn request_worked(&self, npub: &str, t: &TempKey, pow: &Pow) -> Result<RecoveryRequest, Refusal> {
        match self.request_once(npub, t, pow).await {
            Err(Refusal {
                error, d: Some(d), ..
            }) if error.is("pow_insufficient") => {
                let challenge = self.challenge(Purpose::RecoveryRequest).await?;
                let pow = crate::activate::solve(&challenge, d, |_| {}, None).await?;
                self.request_once(npub, t, &pow).await
            }
            other => other,
        }
    }

    /// `pow_replayed` on a request that was sent once: the send reached a
    /// host, the server burnt the proof (and may have opened the request)
    /// and the answer was lost; the next host then got the same proof. T
    /// is still in hand here, and nowhere else: the request it opened —
    /// the one `GET …/recovery/request` shows under this very T, still
    /// `open` — is given up under T (5.5a), a new proof is worked and the
    /// request made again, once. Without this the caller dropped T, the
    /// request nobody could abandon stood for its thirty minutes and every
    /// new try met `request_open`. A vcloud that knows no `abandon` leaves
    /// the request open: it is taken as it stands (its `k`, `n` and the
    /// hash of the set were in the answer that was lost). An `abandon`
    /// that failed says nothing of the request — its answer may be the
    /// one lost this time — so the request is read again: still open
    /// under this T, it is taken; given up after all, a new proof and the
    /// request again, as after an `abandon` that answered. No request of
    /// this T there (the proof was burnt and nothing opened): a new proof
    /// and the request again. What cannot be read or made: the refusal
    /// that came.
    async fn request_after_replay(
        &self,
        npub: &str,
        t: &TempKey,
        replayed: CloudError,
    ) -> Result<RecoveryRequest, CloudError> {
        let t_pub = nip98::temp_pub(t)?;
        let of_t = |r: &RecoveryRequest| {
            r.temp_pub.as_deref() == Some(t_pub.as_str()) && r.state.as_deref().unwrap_or("open") == "open"
        };
        let standing = match self.recovery_request_get(npub).await {
            Ok(found) => found.filter(of_t),
            Err(_) => return Err(replayed),
        };
        if let Some(open) = standing {
            if self.recovery_abandon(&open.request_id, t).await.is_err() {
                match self.recovery_request_get(npub).await {
                    Ok(Some(still)) if still.request_id == open.request_id && of_t(&still) => return Ok(still),
                    Ok(_) => {}
                    Err(_) => return Err(replayed),
                }
            }
        }
        let Ok(challenge) = self.challenge(Purpose::RecoveryRequest).await else {
            return Err(replayed);
        };
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await?;
        plain(self.request_worked(npub, t, &pow).await)
    }
}

fn plain<T>(result: Result<T, Refusal>) -> Result<T, CloudError> {
    result.map_err(|r| r.error)
}

impl CloudApi for HttpCloud {
    fn account(&self) -> SeamFuture<'_, Account> {
        Box::pin(async move {
            plain(
                self.ask("GET", "/cloud/v1/account", None, Auth::Identity)
                    .await,
            )
        })
    }

    fn activate(&self, pow: Option<Pow>) -> SeamFuture<'_, Account> {
        Box::pin(async move {
            let body = match pow {
                Some(pow) => serde_json::json!({ "pow": pow }),
                None => serde_json::json!({}),
            };
            plain(
                self.ask("POST", "/cloud/v1/activate", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn redeem<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Account> {
        Box::pin(async move {
            let body = serde_json::json!({ "key": key });
            plain(
                self.ask("POST", "/cloud/v1/redeem", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn delete(&self) -> SeamFuture<'_, Deleted> {
        Box::pin(async move {
            plain(
                self.ask(
                    "DELETE",
                    "/cloud/v1/account?confirm=DELETE",
                    None,
                    Auth::Identity,
                )
                .await,
            )
        })
    }

    fn plans(&self) -> SeamFuture<'_, Plans> {
        Box::pin(async move {
            plain(
                self.ask("GET", "/cloud/v1/plans", None, Auth::Anonymous)
                    .await,
            )
        })
    }

    fn recovery_config_put(
        &self,
        k: u8,
        n: u8,
        generation: u32,
        set_hash: Option<String>,
        expect: Option<u32>,
        deal: Option<String>,
        set: Option<String>,
    ) -> SeamFuture<'_, RecoveryConfig> {
        Box::pin(async move {
            if !(2 <= k && k <= n && n <= 7) {
                return Err(CloudError::new(code::BAD_REQUEST, "2 ≤ k ≤ n ≤ 7"));
            }
            let mut body = serde_json::json!({ "k": k, "n": n, "generation": generation });
            if let Some(hash) = set_hash {
                if not_hex64(&hash) {
                    return Err(CloudError::new(code::BAD_REQUEST, "set_hash is 64 hex in lower case"));
                }
                body["set_hash"] = serde_json::Value::String(hash);
            }
            if let Some(expect) = expect {
                body["expect_generation"] = serde_json::Value::from(expect);
            }
            if let Some(deal) = deal {
                if not_hex64(&deal) {
                    return Err(CloudError::new(code::BAD_REQUEST, "deal is 64 hex in lower case"));
                }
                body["deal"] = serde_json::Value::String(deal);
            }
            if let Some(text) = set {
                // Signed by the identity that signs the request, for
                // nothing but a statement (`statement::SET_URL`). A
                // statement that could not be signed never keeps the set
                // from being written: the config goes without it, and the
                // answer without one tells the caller so.
                match crate::statement::sign(self.signer.as_ref(), text).await.and_then(|statement| {
                    serde_json::to_value(statement).map_err(|e| CloudError::new(code::CRYPTO, e.to_string()))
                }) {
                    Ok(statement) => body["statement"] = statement,
                    Err(e) => eprintln!("cloud: the statement of the set was not signed, the config is written without it: {e}"),
                }
            }
            plain(
                self.ask(
                    "PUT",
                    "/cloud/v1/recovery/config",
                    Some(body),
                    Auth::Identity,
                )
                .await,
            )
        })
    }

    fn recovery_config_delete(&self, expect: Option<u32>) -> SeamFuture<'_, ()> {
        Box::pin(async move {
            let path = match expect {
                Some(g) => format!("/cloud/v1/recovery/config?expect_generation={g}"),
                None => "/cloud/v1/recovery/config".to_string(),
            };
            let done = self.request("DELETE", &path, None, Auth::Identity).await;
            plain(done).map(|_| ())
        })
    }

    fn recovery_request<'a>(
        &'a self,
        npub: &'a str,
        t: &'a TempKey,
        pow: Pow,
    ) -> SeamFuture<'a, RecoveryRequest> {
        Box::pin(async move {
            if not_hex64(npub) {
                return Err(CloudError::new(
                    code::BAD_REQUEST,
                    "npub is 64 hex in lower case",
                ));
            }
            match self.request_worked(npub, t, &pow).await {
                // The proof was spent by an earlier send of this very
                // request (row 153 of the plan).
                Err(r) if r.error.is("pow_replayed") => self.request_after_replay(npub, t, r.error).await,
                other => plain(other),
            }
        })
    }

    fn recovery_request_get<'a>(
        &'a self,
        npub: &'a str,
    ) -> SeamFuture<'a, Option<RecoveryRequest>> {
        Box::pin(async move {
            if not_hex64(npub) {
                return Err(CloudError::new(
                    code::BAD_REQUEST,
                    "npub is 64 hex in lower case",
                ));
            }
            let path = format!("/cloud/v1/recovery/request?npub={npub}");
            match self.ask("GET", &path, None, Auth::Anonymous).await {
                Ok(request) => Ok(Some(request)),
                Err(r) if r.error.is("not_found") => Ok(None),
                Err(r) => Err(r.error),
            }
        })
    }

    fn recovery_cancel<'a>(&'a self, request_id: &'a str) -> SeamFuture<'a, Cancelled> {
        Box::pin(async move {
            let body = serde_json::json!({ "request_id": request_id });
            plain(
                self.ask(
                    "POST",
                    "/cloud/v1/recovery/cancel",
                    Some(body),
                    Auth::Identity,
                )
                .await,
            )
        })
    }

    fn recovery_close<'a>(&'a self, request_id: &'a str, t: &'a TempKey) -> SeamFuture<'a, Closed> {
        Box::pin(async move {
            let body = serde_json::json!({ "request_id": request_id });
            plain(
                self.ask(
                    "POST",
                    "/cloud/v1/recovery/close",
                    Some(body),
                    Auth::Temp(t),
                )
                .await,
            )
        })
    }

    fn recovery_abandon<'a>(&'a self, request_id: &'a str, t: &'a TempKey) -> SeamFuture<'a, Closed> {
        Box::pin(async move {
            let body = serde_json::json!({ "request_id": request_id });
            plain(
                self.ask(
                    "POST",
                    "/cloud/v1/recovery/abandon",
                    Some(body),
                    Auth::Temp(t),
                )
                .await,
            )
        })
    }

    fn challenge(&self, purpose: Purpose) -> SeamFuture<'_, Challenge> {
        Box::pin(async move {
            let word = match purpose {
                Purpose::Activate => "activate",
                Purpose::RecoveryRequest => "recovery.request",
            };
            let path = format!("/cloud/v1/challenge?purpose={word}");
            plain(self.ask("GET", &path, None, Auth::Anonymous).await)
        })
    }

    fn storage<'a>(&'a self, _prefix: &'a str) -> SeamFuture<'a, Arc<dyn Storage>> {
        Box::pin(async {
            Err(CloudError::new(
                code::NOT_SUPPORTED,
                "the backend of the vault on Veydan Cloud is not in this version",
            ))
        })
    }

    fn usage(&self) -> SeamFuture<'_, Usage> {
        Box::pin(async move {
            plain(
                self.ask("GET", "/vault/v1/usage", None, Auth::Identity)
                    .await,
            )
        })
    }

    fn web_login<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebLogin> {
        Box::pin(async move {
            web_id(id)?;
            let path = format!("/cloud/v1/web/login?id={id}");
            plain(self.ask("GET", &path, None, Auth::Anonymous).await)
        })
    }

    fn web_approve<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState> {
        Box::pin(async move {
            web_id(id)?;
            let body = serde_json::json!({ "id": id });
            plain(
                self.ask("POST", "/cloud/v1/web/approve", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn web_deny<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState> {
        Box::pin(async move {
            web_id(id)?;
            let body = serde_json::json!({ "id": id });
            plain(
                self.ask("POST", "/cloud/v1/web/deny", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn web_confirm<'a>(&'a self, id: &'a str) -> SeamFuture<'a, WebState> {
        Box::pin(async move {
            web_id(id)?;
            let body = serde_json::json!({ "id": id });
            plain(
                self.ask("POST", "/cloud/v1/web/confirm", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn web_unfreeze(&self) -> SeamFuture<'_, ()> {
        Box::pin(async move {
            let done = self
                .request(
                    "POST",
                    "/cloud/v1/web/unfreeze",
                    Some(serde_json::json!({})),
                    Auth::Identity,
                )
                .await;
            plain(done).map(|_| ())
        })
    }

    fn web_sessions(&self) -> SeamFuture<'_, WebSessions> {
        Box::pin(async move {
            plain(
                self.ask("GET", "/cloud/v1/web/sessions", None, Auth::Identity)
                    .await,
            )
        })
    }

    fn web_sessions_revoke<'a>(&'a self, id: Option<&'a str>) -> SeamFuture<'a, WebRevoked> {
        Box::pin(async move {
            let body = match id {
                Some(id) => {
                    web_id(id)?;
                    serde_json::json!({ "id": id })
                }
                None => serde_json::json!({ "all": true }),
            };
            plain(
                self.ask(
                    "POST",
                    "/cloud/v1/web/sessions/revoke",
                    Some(body),
                    Auth::Identity,
                )
                .await,
            )
        })
    }

    fn delegate_put<'a>(&'a self, delegate: &'a veydan_shell::seams::DelegatePut) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let body = serde_json::to_value(delegate)
                .map_err(|e| CloudError::new(code::BAD_REQUEST, e.to_string()))?;
            let done = self
                .request("PUT", "/cloud/v1/delegates", Some(body), Auth::Identity)
                .await;
            plain(done).map(|_| ())
        })
    }

    fn delegate_revoke<'a>(&'a self, pubkey: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if pubkey.len() != 64 || !pubkey.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(CloudError::new(code::BAD_REQUEST, "pubkey: 64 hex"));
            }
            let path = format!("/cloud/v1/delegates?pubkey={}", pubkey.to_ascii_lowercase());
            let done = self.request("DELETE", &path, None, Auth::Identity).await;
            plain(done).map(|_| ())
        })
    }

    fn retention_set(&self, days: u64) -> SeamFuture<'_, Account> {
        Box::pin(async move {
            let body = serde_json::json!({ "days": days });
            plain(
                self.ask("PUT", "/cloud/v1/retention", Some(body), Auth::Identity)
                    .await,
            )
        })
    }

    fn retention_reset(&self) -> SeamFuture<'_, Account> {
        Box::pin(async move {
            plain(
                self.ask("DELETE", "/cloud/v1/retention", None, Auth::Identity)
                    .await,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_call_of_the_unconfigured_client_fails_with_no_host() {
        let api = Unconfigured;
        let t = TempKey::generate().expect("key");
        let pow = || Pow {
            challenge: "AA".into(),
            nonce: 0,
        };
        let codes = [
            api.account().await.err(),
            api.activate(None).await.err(),
            api.redeem("7K2M-ABCD-EFGH-JKMN-PQRS").await.err(),
            api.delete().await.err(),
            api.plans().await.err(),
            api.recovery_config_put(3, 5, 1, None, None, None, None).await.err(),
            api.recovery_config_delete(None).await.err(),
            api.delegate_revoke(&"ab".repeat(32)).await.err(),
            api.retention_set(7).await.err(),
            api.retention_reset().await.err(),
            api.recovery_request(&"ab".repeat(32), &t, pow())
                .await
                .err(),
            api.recovery_request_get(&"ab".repeat(32)).await.err(),
            api.recovery_cancel("9c").await.err(),
            api.recovery_close("9c", &t).await.err(),
            api.recovery_abandon("9c", &t).await.err(),
            api.challenge(Purpose::Activate).await.err(),
            api.storage("notes/").await.err(),
            api.usage().await.err(),
            api.web_login("0123456789abcdef").await.err(),
            api.web_approve("0123456789abcdef").await.err(),
            api.web_deny("0123456789abcdef").await.err(),
            api.web_confirm("0123456789abcdef").await.err(),
            api.web_unfreeze().await.err(),
            api.web_sessions().await.err(),
            api.web_sessions_revoke(None).await.err(),
        ];
        for e in codes {
            assert_eq!(e.map(|e| e.code).as_deref(), Some(code::NO_HOST));
        }
    }

    /// The example of 4.3 reads, and the unknown fields of a later server
    /// do not break it (2.1).
    #[test]
    fn the_account_of_the_contract_reads() {
        let json = serde_json::json!({
            "npub": "3f".repeat(32), "state": "paid", "plan": "plus", "until": 1793604345u64,
            "grace_until": null,
            "limits": { "vault.files_bytes": 53687091200u64, "media.retention_days": 90 },
            "usage": { "as_of": 1791010000u64,
                       "vault": { "files_bytes": 1234567, "text_bytes": 45678 },
                       "media": { "upload_today_bytes": 0, "storage_bytes": 7340032 } },
            "recovery": { "configured": true, "k": 3, "n": 5, "generation": 2 },
            "last_seen_at": 1791012000u64, "server_time": 1791012345u64, "later": "ignored",
        });
        let account: Account = serde_json::from_value(json).expect("account");
        assert_eq!(account.state, AccountState::Paid);
        assert_eq!(account.limits["media.retention_days"], 90);
        assert_eq!(account.recovery.and_then(|r| r.k), Some(3));
        assert!(account.subscription.is_none());
        assert!(account.next.is_none(), "an older server sends no next");
        // A plan waiting for the end of the current one.
        let json = serde_json::json!({
            "npub": "3f".repeat(32), "state": "paid", "plan": "plus", "until": 1793604345u64, "grace_until": null,
            "next": { "plan": "pro", "since": 1793604345u64, "until": 1796196345u64 },
            "usage": null, "recovery": null, "last_seen_at": null, "server_time": null,
        });
        let account: Account = serde_json::from_value(json).expect("account");
        assert_eq!(
            account.next,
            Some(NextPlan {
                plan: "pro".into(),
                since: 1793604345,
                until: Some(1796196345)
            })
        );
    }

    /// The example of 4.5 reads: a free plan without prices and a paid one
    /// with two, the unknown fields of a later server ignored (2.1).
    #[test]
    fn the_plans_of_the_contract_read() {
        let json = serde_json::json!({
            "plans": [
                { "id": "free", "name": "Free", "free": true, "period_days": 0, "sort": 0,
                  "limits": { "vault.files_bytes": 2147483648u64, "media.retention_days": 14 },
                  "prices": [] },
                { "id": "plus", "name": "Plus", "free": false, "period_days": 30, "sort": 10,
                  "limits": { "vault.files_bytes": 53687091200u64, "media.retention_days": 14 },
                  "prices": [ { "currency": "USD", "amount_minor": 399, "period_days": 30 },
                              { "currency": "USDT", "amount_minor": 400, "period_days": 30,
                                "later": "ignored" } ],
                  "later": "ignored" },
            ],
            "server_time": 1790000000u64,
        });
        let catalog: Plans = serde_json::from_value(json).expect("plans");
        assert_eq!(catalog.server_time, Some(1_790_000_000));
        let [free, plus] = catalog.plans.as_slice() else {
            panic!("two plans: {:?}", catalog.plans);
        };
        assert!(free.free && free.prices.is_empty());
        assert_eq!((free.period_days, free.sort), (0, 0));
        assert_eq!(
            (plus.id.as_str(), plus.name.as_str(), plus.free),
            ("plus", "Plus", false)
        );
        assert_eq!(plus.limits["vault.files_bytes"], 53_687_091_200);
        assert_eq!(
            plus.prices[1],
            PlanPrice {
                currency: "USDT".into(),
                amount_minor: 400,
                period_days: 30
            }
        );
    }

    /// The answers of 5.3: an open request, and one closed less than 24
    /// hours ago with its `closed_at`; the answer of 5.2 has neither.
    #[test]
    fn a_request_of_recovery_reads_open_and_closed() {
        let open: RecoveryRequest = serde_json::from_value(serde_json::json!({
            "request_id": "9c".repeat(16), "temp_pub": "ab".repeat(32), "state": "open",
            "created_at": 1791012345u64, "expires_at": 1791617145u64,
        }))
        .expect("open");
        assert_eq!(open.state.as_deref(), Some("open"));
        assert_eq!(open.closed_at, None);
        let cancelled: RecoveryRequest = serde_json::from_value(serde_json::json!({
            "request_id": "9c".repeat(16), "temp_pub": "ab".repeat(32), "state": "cancelled",
            "created_at": 1791012345u64, "expires_at": 1791617145u64, "closed_at": 1791020000u64,
        }))
        .expect("cancelled");
        assert_eq!(cancelled.state.as_deref(), Some("cancelled"));
        assert_eq!(cancelled.closed_at, Some(1_791_020_000));
        let made: RecoveryRequest = serde_json::from_value(serde_json::json!({
            "request_id": "9c".repeat(16), "k": 3, "n": 5,
            "created_at": 1791012345u64, "expires_at": 1791617145u64,
        }))
        .expect("made");
        assert_eq!(
            (made.k, made.n, made.state, made.closed_at),
            (Some(3), Some(5), None, None)
        );
    }

    #[test]
    fn the_purposes_are_the_words_of_the_contract() {
        assert_eq!(
            serde_json::to_value(Purpose::Activate).expect("json"),
            "activate"
        );
        assert_eq!(
            serde_json::to_value(Purpose::RecoveryRequest).expect("json"),
            "recovery.request"
        );
        let usage: Usage = serde_json::from_value(serde_json::json!({
            "as_of": 1791901234u64, "host": "eu-1", "plan": "free", "state": "free", "until": null,
            "table_serial": 1842, "max_object_bytes": 67108864,
            "pools": { "text": { "used": 1, "limit": 2, "objects": 3 } },
            "breakdown": [{ "prefix": "blobs/", "pool": "files", "bytes": 5, "objects": 1 }],
            "reconciled_at": null,
        }))
        .expect("usage");
        assert_eq!(usage.pools["text"].limit, 2);
        assert_eq!(usage.breakdown[0].pool, "files");
        // An older host sends neither the media nor the total.
        assert_eq!((usage.media, usage.total), (None, None));
        let shared: Usage = serde_json::from_value(serde_json::json!({
            "as_of": 1791901234u64, "host": "eu-1", "plan": "all10", "state": "paid", "until": null,
            "table_serial": 1843, "max_object_bytes": 67108864,
            "pools": { "text": { "used": 1, "limit": 10, "objects": 3 } },
            "reconciled_at": null,
            "media": { "used": 4, "limit": null, "known": true, "reconciled_at": 1791900000u64 },
            "total": { "used": 5, "limit": 10 },
        }))
        .expect("usage with a total");
        let media = shared.media.expect("media");
        assert_eq!((media.used, media.limit, media.known), (4, None, true));
        assert_eq!(
            shared.total,
            Some(UsageTotal {
                used: 5,
                limit: Some(10)
            })
        );
    }

    fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// The body of 2.2 with the extra fields of section 9; a page that is
    /// not the contract's gets a word from its status.
    #[test]
    fn a_refusal_reads_its_word_and_its_extra_fields() {
        let insufficient = refusal_of(&answer(
            428,
            &[],
            r#"{"error":{"code":"pow_insufficient","message":"…","d":10},"request_id":"9c"}"#,
        ));
        assert_eq!(insufficient.error.code, "pow_insufficient");
        assert_eq!(insufficient.d, Some(10));
        assert_eq!(insufficient.error.request_id.as_deref(), Some("9c"));
        let limited = refusal_of(&answer(
            429,
            &[("retry-after", "30"), ("x-request-id", "7a")],
            r#"{"error":{"code":"rate_limited","message":"slow down"},"request_id":null}"#,
        ));
        assert_eq!(
            (limited.error.code.as_str(), limited.retry_after),
            ("rate_limited", Some(30))
        );
        assert_eq!(limited.error.request_id.as_deref(), Some("7a"));
        let expired = refusal_of(&answer(
            401,
            &[],
            r#"{"error":{"code":"auth_expired","message":"…","server_time":1}},"request_id":"1"}"#,
        ));
        assert_eq!(expired.error.code, "auth_invalid");
        let expired = refusal_of(&answer(
            401,
            &[],
            r#"{"error":{"code":"auth_expired","message":"…","server_time":1},"request_id":"1"}"#,
        ));
        assert_eq!(expired.server_time, Some(1));
        assert!(
            expired.error.message.contains("clock"),
            "{}",
            expired.error.message
        );
        let page = refusal_of(&answer(413, &[], "<html>too large</html>"));
        assert_eq!(page.error.code, "payload_too_large");
        assert!(gateway_failed(&answer(
            502,
            &[],
            "<html>bad gateway</html>"
        )));
        assert!(!gateway_failed(&answer(
            503,
            &[],
            r#"{"error":{"code":"busy","message":"…"},"request_id":"1"}"#
        )));
    }

    /// Every endpoint of /cloud/v1 the client calls, against the fake: the
    /// paths and bodies of the contract, NIP-98 by the identity or by T, no
    /// signature where the contract says none.
    #[tokio::test]
    async fn the_client_speaks_every_endpoint_of_the_contract() {
        let fake = crate::fake::Fake::start(2).await;
        let api = fake.client();
        // The catalog is read before there is an account, and nobody signs it
        // (the fake refuses a signed one).
        let catalog = api.plans().await.expect("plans");
        assert_eq!(fake.last_path().as_deref(), Some("/cloud/v1/plans"));
        let ids: Vec<&str> = catalog.plans.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["free", "plus"]);
        assert!(catalog.plans[0].free && catalog.plans[0].prices.is_empty());
        assert_eq!(catalog.plans[1].prices[0].amount_minor, 399);
        fake.add_account();
        // The account says the limits the catalog says for its plan.
        let account = api.account().await.expect("account");
        assert_eq!(account.limits, catalog.plans[0].limits);
        let config = api.recovery_config_put(3, 5, 2, None, Some(0), Some("d0".repeat(32)), None).await.expect("config");
        assert_eq!((config.k, config.n, config.generation), (3, 5, 2));
        assert_eq!(
            api.recovery_config_put(1, 5, 2, None, None, None, None).await.map_err(|e| e.code),
            Err(code::BAD_REQUEST.to_string())
        );
        api.recovery_config_delete(Some(2)).await.expect("deleted");

        let npub = fake.npub();
        assert_eq!(api.recovery_request_get(&npub).await, Ok(None));
        let t = TempKey::generate().expect("key");
        let challenge = api
            .challenge(Purpose::RecoveryRequest)
            .await
            .expect("challenge");
        assert_eq!(challenge.purpose, Purpose::RecoveryRequest);
        // The server asks more than the challenge's d: the client works the
        // difference on a new challenge and asks once more (3.4).
        fake.require(4);
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None)
            .await
            .expect("pow");
        let made = api.recovery_request(&npub, &t, pow).await.expect("request");
        assert_eq!((made.k, made.n), (Some(3), Some(5)));
        assert_eq!(fake.solved(), 2);
        let open = api
            .recovery_request_get(&npub)
            .await
            .expect("get")
            .expect("open");
        assert_eq!(open.state.as_deref(), Some("open"));
        assert_eq!(
            open.temp_pub,
            Some(crate::nip98::temp_pub(&t).expect("pub"))
        );
        let closed = api
            .recovery_close(&made.request_id, &t)
            .await
            .expect("close");
        assert_eq!(closed.state, "closed");
        let stranger = TempKey::generate().expect("key");
        assert_eq!(
            api.recovery_close(&made.request_id, &stranger)
                .await
                .map_err(|e| e.code),
            Err("not_found".to_string())
        );
        let cancelled = api.recovery_cancel(&made.request_id).await.expect("cancel");
        assert_eq!(cancelled.state, "cancelled");
        assert_eq!(
            api.recovery_request_get("not hex")
                .await
                .map_err(|e| e.code),
            Err(code::BAD_REQUEST.to_string())
        );

        let usage = api.usage().await.expect("usage");
        assert_eq!(usage.pools["files"].limit, 2_147_483_648);
        assert_eq!(
            api.storage("notes/").await.err().map(|e| e.code).as_deref(),
            Some(code::NOT_SUPPORTED)
        );
    }

    /// vcloud 0.4.2 (5.1, 5.2, 5.5a): the hash of the set goes with the
    /// config and comes back with the request; `abandon` expires it under T.
    /// An older vcloud answers neither: `None`, and `abandon` is refused.
    #[tokio::test]
    async fn the_hash_of_the_set_and_abandon_speak_the_contract() {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let api = fake.client();
        let hash = "5f".repeat(32);
        let config = api.recovery_config_put(2, 3, 1, Some(hash.clone()), None, None, None).await.expect("config");
        assert_eq!(config.set_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(
            api.recovery_config_put(2, 3, 1, Some("5F".repeat(32)), None, None, None).await.map_err(|e| e.code),
            Err(code::BAD_REQUEST.to_string())
        );
        let t = TempKey::generate().expect("key");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        let made = api.recovery_request(&fake.npub(), &t, pow).await.expect("request");
        assert_eq!(made.set_hash.as_deref(), Some(hash.as_str()));
        let gone = api.recovery_abandon(&made.request_id, &t).await.expect("abandon");
        assert_eq!(gone.state, "expired");
        assert_eq!(fake.request_state().as_deref(), Some("expired"));

        fake.older_server();
        let t = TempKey::generate().expect("key");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        let made = api.recovery_request(&fake.npub(), &t, pow).await.expect("request");
        assert_eq!(made.set_hash, None);
        assert!(api.recovery_abandon(&made.request_id, &t).await.is_err());
        assert_eq!(fake.request_state().as_deref(), Some("open"));
    }

    /// Row 153 of the plan: the answer to `POST …/recovery/request` is lost
    /// after the server opened the request (a gateway that failed), the
    /// next host gets the same proof and says `pow_replayed`. T is still in
    /// hand: the request it opened is given up under it, a new proof is
    /// worked and the request made again — nothing stands open for thirty
    /// minutes under a key nobody holds. On a vcloud without `abandon` the
    /// request that stands is taken as it is.
    #[tokio::test]
    async fn a_request_whose_answer_was_lost_is_given_up_and_made_again() {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let api = fake.client();
        let npub = fake.npub();
        let t = TempKey::generate().expect("key");
        let t_pub = crate::nip98::temp_pub(&t).expect("pub");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        fake.lose_request_answers(1);
        let made = api.recovery_request(&npub, &t, pow).await.expect("made again");
        let lost = fake.log().iter().filter(|l| l.starts_with("POST /cloud/v1/recovery/request")).count();
        assert_eq!(lost, 3, "the send whose answer was lost, the replay, the request made again");
        assert!(fake.log().iter().any(|l| l.starts_with("POST /cloud/v1/recovery/abandon")), "the first one was given up");
        assert_eq!((made.k, made.n), (Some(3), Some(5)), "the answer of the server, whole");
        assert_ne!(made.request_id, "9c".repeat(16), "not the request whose answer was lost");
        let open = api.recovery_request_get(&npub).await.expect("get").expect("open");
        assert_eq!((open.request_id.as_str(), open.state.as_deref()), (made.request_id.as_str(), Some("open")));
        assert_eq!(open.temp_pub.as_deref(), Some(t_pub.as_str()));
        assert_eq!(api.recovery_close(&made.request_id, &t).await.expect("close").state, "closed");

        // Another T's request stands open: nothing of it is given up, and
        // the refusal that came is the answer.
        let other = TempKey::generate().expect("key");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        let theirs = api.recovery_request(&npub, &other, pow.clone()).await.expect("request");
        let again = api.recovery_request(&npub, &t, pow).await.map_err(|e| e.code);
        assert_eq!(again, Err("request_open".to_string()), "a new proof, and the server says whose turn it is");
        assert_eq!(fake.request_id().as_deref(), Some(theirs.request_id.as_str()));
        assert_eq!(fake.request_state().as_deref(), Some("open"));
        api.recovery_abandon(&theirs.request_id, &other).await.expect("abandon");

        // A vcloud before 0.4.2 knows no `abandon`: the request that stands
        // under this T is the one taken.
        fake.older_server();
        let t = TempKey::generate().expect("key");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        fake.lose_request_answers(1);
        let taken = api.recovery_request(&npub, &t, pow).await.expect("taken as it stands");
        assert_eq!(fake.request_id().as_deref(), Some(taken.request_id.as_str()));
        assert_eq!(fake.request_state().as_deref(), Some("open"));
        assert_eq!(taken.temp_pub.as_deref(), Some(crate::nip98::temp_pub(&t).expect("pub").as_str()));
    }

    /// Row 153, the `abandon` of a replayed request served with its answer
    /// lost on every host: the request is read again, found given up, and
    /// made anew — not taken "as it stands" when it no longer stands.
    #[tokio::test]
    async fn a_request_given_up_with_the_answer_lost_is_not_taken_as_standing() {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let api = fake.client();
        let npub = fake.npub();
        let t = TempKey::generate().expect("key");
        let challenge = api.challenge(Purpose::RecoveryRequest).await.expect("challenge");
        let pow = crate::activate::solve(&challenge, challenge.d, |_| {}, None).await.expect("pow");
        fake.lose_request_answers(1);
        fake.lose_abandon_answers(2);
        let made = api.recovery_request(&npub, &t, pow).await.expect("made again");
        assert_eq!(fake.request_id().as_deref(), Some(made.request_id.as_str()), "the request the server holds");
        assert_eq!(fake.request_state().as_deref(), Some("open"), "and it is open");
        assert_eq!((made.k, made.n), (Some(3), Some(5)), "the answer of the server, whole");
    }

    /// A device whose clock is an hour off: the first signed request is
    /// refused with `auth_expired` and the server's clock, the client signs
    /// again at that clock and gets in once; the requests after go at
    /// once, those of T too. A clock behind is the same.
    #[tokio::test]
    async fn a_wrong_clock_is_set_by_the_servers() {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        fake.skew_clock(3600);
        let api = fake.client();
        let account = api.account().await.expect("account");
        assert_eq!(account.plan, "free");
        assert_eq!(fake.requests(), 2);
        assert!(
            (api.clock_offset() - 3600).abs() <= 2,
            "{}",
            api.clock_offset()
        );
        api.usage().await.expect("usage");
        assert_eq!(fake.requests(), 3);
        let t = TempKey::generate().expect("key");
        assert_eq!(
            api.recovery_close("9c", &t).await.map_err(|e| e.code),
            Err("not_found".to_string())
        );
        assert_eq!(fake.requests(), 4);

        fake.skew_clock(-3600);
        api.account().await.expect("account");
        assert_eq!(fake.requests(), 6);
        assert!(
            (api.clock_offset() + 3600).abs() <= 2,
            "{}",
            api.clock_offset()
        );

        // Unsigned requests are not made again: nothing to correct.
        let anonymous = api.recovery_request_get(&"ab".repeat(32)).await;
        assert_eq!(anonymous, Ok(None));
        assert_eq!(fake.requests(), 7);
    }

    /// Row 122 of the plan: the client signs the statement of a set with
    /// the signer that signs its requests and sends it with the config; a
    /// signer that will not sign it (the first statement was signed for a
    /// word that is no address, which the signer of the app refuses) never
    /// keeps the set from being written — the config goes without it.
    #[tokio::test]
    async fn the_statement_goes_with_the_config_and_one_not_signed_never_keeps_it_back() {
        /// The fixed identity, which signs requests and no statement.
        struct NoStatements;
        impl Signer for NoStatements {
            fn pubkey(&self) -> SeamFuture<'_, String> {
                Box::pin(async { crate::fake::FixedSigner.pubkey().await })
            }
            fn nip98<'a>(
                &'a self,
                method: &'a str,
                url: &'a str,
                payload: Option<[u8; 32]>,
            ) -> SeamFuture<'a, WireEvent> {
                Box::pin(async move {
                    if url == crate::statement::SET_URL {
                        return Err(CloudError::new(code::BAD_REQUEST, "no statement is signed here"));
                    }
                    crate::fake::FixedSigner.nip98(method, url, payload).await
                })
            }
            fn nip44_encrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
                Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "fixed")) })
            }
            fn nip44_decrypt<'a>(
                &'a self,
                _: &'a str,
                _: &'a [u8],
            ) -> SeamFuture<'a, zeroize::Zeroizing<Vec<u8>>> {
                Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "fixed")) })
            }
        }
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let owner = crate::social::unhex32(&fake.npub()).expect("npub");
        let rk = veydan_recovery::RecoveryKey::generate().expect("rk");
        let shares = veydan_recovery::shamir::split(&rk, &owner, 1, 2, 3).expect("split");
        let stated = crate::statement::Stated::of(&shares).expect("one deal");
        let (hash, text) = (stated.set_hash.clone(), stated.text().expect("text"));

        // The signer of the tests signs what the signer of the app signs,
        // and nothing else: the statement reaches the server and is kept.
        let config = fake
            .client()
            .recovery_config_put(2, 3, 1, Some(hash.clone()), Some(0), Some("d0".repeat(32)), Some(text.clone()))
            .await
            .expect("config");
        let kept = config.statement.expect("the statement is answered");
        assert_eq!(kept.set, text);
        let verified = crate::statement::verify(&kept, &fake.npub()).expect("the account's");
        assert!(shares.iter().all(|s| verified.lists(s)));
        assert!(fake.statement().is_some());

        // A signer that signs no statement: the next deal is written all
        // the same, without one, and the statement of the deal before goes.
        let api = HttpCloud::new(fake.http(), Arc::new(NoStatements));
        let shares = veydan_recovery::shamir::split(&rk, &owner, 2, 2, 3).expect("split");
        let text = crate::statement::Stated::of(&shares).expect("one deal").text().expect("text");
        let config = api
            .recovery_config_put(2, 3, 2, Some(hash.clone()), Some(1), Some("d1".repeat(32)), Some(text))
            .await
            .expect("the config is written without the statement");
        assert_eq!((config.generation, config.set_hash.as_deref(), config.statement), (2, Some(hash.as_str()), None));
        assert!(fake.statement().is_none());
    }

    /// The fake checks the Schnorr signature of the identity as the server
    /// does: an event of another key under the identity's name is refused.
    #[tokio::test]
    async fn a_forged_signature_of_the_identity_is_refused() {
        struct Forger;
        impl Signer for Forger {
            fn pubkey(&self) -> SeamFuture<'_, String> {
                Box::pin(async { crate::fake::FixedSigner.pubkey().await })
            }
            fn nip98<'a>(
                &'a self,
                method: &'a str,
                url: &'a str,
                payload: Option<[u8; 32]>,
            ) -> SeamFuture<'a, WireEvent> {
                Box::pin(async move {
                    let mut event = crate::fake::FixedSigner.nip98(method, url, payload).await?;
                    let other = TempKey::generate()?;
                    let forged = nip98::event_by(&other, method, url, payload, now()?)?;
                    event.sig = forged.sig;
                    Ok(event)
                })
            }
            fn nip44_encrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
                Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "forger")) })
            }
            fn nip44_decrypt<'a>(
                &'a self,
                _: &'a str,
                _: &'a [u8],
            ) -> SeamFuture<'a, zeroize::Zeroizing<Vec<u8>>> {
                Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "forger")) })
            }
        }
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        assert!(fake.client().account().await.is_ok());
        let forged = HttpCloud::new(fake.http(), Arc::new(Forger));
        assert_eq!(
            forged.account().await.map_err(|e| e.code),
            Err("auth_invalid".to_string())
        );
    }

    /// The servers of the user ask nothing of the project; a host that
    /// does not answer is `no_host` once every host was tried.
    #[tokio::test]
    async fn off_the_project_nothing_goes_out_and_a_dead_host_is_no_host() {
        struct OwnServers;
        impl Http for OwnServers {
            fn reach(&self) -> SeamFuture<'_, CloudReach> {
                Box::pin(async { Ok(CloudReach::Own) })
            }
            fn send(&self, _: HttpRequest) -> SeamFuture<'_, HttpResponse> {
                Box::pin(async { Err(CloudError::new("sent", "a request went out")) })
            }
        }
        let own = HttpCloud::new(Arc::new(OwnServers), Arc::new(crate::fake::FixedSigner));
        let e = own.account().await.expect_err("refused");
        assert_eq!(e.code, code::NO_HOST);
        assert!(e.message.contains("own"), "{}", e.message);

        let fake = crate::fake::Fake::start(2).await;
        let api = fake.client();
        fake.add_account();
        assert!(api.account().await.is_ok());
        fake.go_down();
        assert_eq!(
            api.account().await.map_err(|e| e.code),
            Err(code::NO_HOST.to_string())
        );
    }
}
