// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The seams between modules: services one module offers another through
//! the shell, so that neither depends on the other's crate nor reads its
//! tables (internal/vcloud-plan.md 2.2, services/cloud/spec/cloud-api.md
//! §12). The module that owns a service puts it in place in its setup with
//! [`provide`]; a module set up after it, or any code that runs later,
//! takes it with [`seam`]. The shell knows the shapes and no module by name.
//!
//! The messenger offers [`Signer`], [`PeerNotes`] and [`BotCards`]; the
//! module `cloud` takes them, and offers its own client of Veydan Cloud
//! (`CloudApi` of `veydan-cloud`) the same way. Every method is async and
//! fails with one error, [`CloudError`]. The messenger also lends its
//! network to the module `communities` ([`NetworkSession`]), tells it
//! what the user chose of its chats ([`ChatPrefs`]) and serves its files
//! to the webview ([`MediaUrls`]).

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{Manager, Runtime};
use tokio::sync::mpsc;
use veydan_core::BoxFuture;
use zeroize::Zeroizing;

/// What a method of a seam returns.
pub type SeamFuture<'a, T> = BoxFuture<'a, Result<T, CloudError>>;

/// The one error of the seams (cloud-api.md §12): `code` is a word of
/// section 9 of the contract, a word of the client (`transport`,
/// `no_host`) or a local refusal of a seam ([`code`]); `message` is for a
/// person and may change, a caller branches on `code` alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudError {
    pub code: String,
    pub message: String,
    /// The `request_id` of the answer of a server, when one answered.
    pub request_id: Option<String>,
}

impl CloudError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            request_id: None,
        }
    }

    /// Whether the error is the one named by `code`.
    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(id) = &self.request_id {
            write!(f, " (request {id})")?;
        }
        Ok(())
    }
}

impl std::error::Error for CloudError {}

/// The words of [`CloudError::code`] that do not come from a server: the
/// first two are the client's, the others local refusals of a seam that no
/// server sends; cloud-api.md §12 lists them all.
pub mod code {
    /// The network failed on the way (cloud-api.md §12).
    pub const TRANSPORT: &str = "transport";
    /// No host of `/cloud/` or `storage[]` answered, or none is known yet
    /// (cloud-api.md §12).
    pub const NO_HOST: &str = "no_host";
    /// An argument out of bounds: a key that is not 64 hex, a note of a type
    /// the method does not send. The word of section 9 for the same case.
    pub const BAD_REQUEST: &str = "bad_request";
    /// The messenger is switched off or its runtime did not start.
    pub const MESSENGER_STOPPED: &str = "messenger_stopped";
    /// The messenger has no identity on this device.
    pub const NO_IDENTITY: &str = "no_identity";
    /// The lock is closed: the key of the identity cannot be read.
    pub const LOCKED: &str = "locked";
    /// The seam exists and the service behind it does not do this yet.
    pub const NOT_SUPPORTED: &str = "not_supported";
    /// Signing, encryption or decryption failed.
    pub const CRYPTO: &str = "crypto";
    /// No relay of the project could be reached (the screens of a device
    /// link say «нет связи с реле», cloud-recovery.md §6).
    pub const NO_RELAY: &str = "no_relay";
    /// The secret given is not the lock's; the counter of the lock counts it.
    pub const WRONG_PASSWORD: &str = "wrong_password";
    /// Another identity is on this device already.
    pub const IDENTITY_EXISTS: &str = "identity_exists";
    /// The data file or a table of the device refused: the lock's `Db`, an
    /// error of sync-host, a part of the app that is not in place.
    pub const STORAGE: &str = "storage";
    /// Too many wrong secrets of the lock in a row: the secret given was
    /// not looked at. `message` is the whole seconds left, in decimal, as
    /// `AppError::LockWait` carries them.
    pub const LOCK_WAIT: &str = "lock_wait";
}

/// A nostr event as it travels (NIP-01): what [`Signer::nip98`] signs.
/// The caller builds `Authorization: Nostr <base64 of its JSON>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEvent {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

/// A service note (internal/messenger-wire.md §3): rumor kind 30079, or
/// 30078 to my own devices, with the envelope `{"v":1,"t":…,…fields}`. Its
/// fields may carry a share or a sealed nsec: Debug names them only.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// `recovery.share`, `recovery.answer`, `device.link`, …
    pub t: String,
    /// The fields of the envelope besides `v` and `t`.
    pub fields: Map<String, Value>,
    /// The `expiration` of the outer wrap, unix seconds; `None` takes the
    /// one messenger-wire.md §3 gives the type.
    pub expires_at: Option<u64>,
    /// Who sealed a note that came (64 hex); `None` on a note that goes.
    pub from: Option<String>,
    /// A note that came in a hybrid wrap (sealed to the post-quantum key
    /// held beside the key it came to: the one-time key of a link, or the
    /// account's); `false` for a NIP-44 wrap and on a note that goes.
    #[serde(default)]
    pub hybrid: bool,
}

impl Note {
    /// A note to send.
    pub fn new(t: impl Into<String>, fields: Map<String, Value>) -> Self {
        Self {
            t: t.into(),
            fields,
            expires_at: None,
            from: None,
            hybrid: false,
        }
    }
}

/// The names of the fields, never their values.
fn field_names(fields: &Map<String, Value>) -> Vec<&str> {
    fields.keys().map(String::as_str).collect()
}

impl fmt::Debug for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Note")
            .field("t", &self.t)
            .field("fields", &field_names(&self.fields))
            .field("expires_at", &self.expires_at)
            .field("from", &self.from)
            .field("hybrid", &self.hybrid)
            .finish()
    }
}

/// The types [`PeerNotes::send`] sends to an approved contact: the rows of
/// the table of messenger-wire.md §3 whose recipient is the trusted person
/// or the owner.
pub const PEER_TYPES: [&str; 5] = [
    "recovery.share",
    "recovery.share.ack",
    "recovery.share.ping",
    "recovery.share.pong",
    "recovery.share.revoke",
];

/// The only types [`PeerNotes::send_to_key`] sends and
/// [`PeerNotes::listen_as`] takes: the one door past the rule that notes go
/// to approved contacts only (messenger-wire.md §3).
pub const TO_KEY_TYPES: [&str; 2] = ["recovery.answer", "device.link"];

/// The types [`PeerNotes::send_own`] sends to my own devices, as kind 30078
/// (messenger-wire.md §3, the notes to my own devices).
pub const OWN_TYPES: [&str; 2] = ["recovery.cancel", "device.link.done"];

/// A card of the vcloud bot (messenger-wire.md §3, the table of cards),
/// taken only from the pinned key. Debug names its fields only.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    /// The id of the rumor: what [`BotCards::dismiss`] names.
    pub id: String,
    /// `recovery.requested`, `account.deleted`, `plan.expiring`, …
    pub t: String,
    pub fields: Map<String, Value>,
    /// When the bot wrote it, unix seconds.
    pub at: u64,
}

impl fmt::Debug for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Card")
            .field("id", &self.id)
            .field("t", &self.t)
            .field("fields", &field_names(&self.fields))
            .field("at", &self.at)
            .finish()
    }
}

/// The temporary secp256k1 key T of one procedure (cloud-recovery.md §8.3):
/// it signs the requests of the procedure and receives the notes sent to
/// it. Wiped when dropped; never cloned, never shown.
///
/// The T of a device link carries a second secret beside it (decision D16
/// of internal/pq-plan.md, cloud-recovery.md §6): the seed of a one-time
/// ML-KEM-768 key, whose public half the code event shows and to which
/// the note with the account is sealed. It lives exactly as long as T.
pub struct TempKey {
    secret: Zeroizing<[u8; 32]>,
    kem: Option<Zeroizing<[u8; 32]>>,
}

impl TempKey {
    /// A new key from the random source of the system, written straight
    /// into memory that is wiped. A value that is not a scalar of secp256k1
    /// (a chance of about 2^-128) is refused where it signs.
    pub fn generate() -> Result<Self, CloudError> {
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::fill(secret.as_mut_slice())
            .map_err(|e| CloudError::new(code::CRYPTO, format!("no random source: {e}")))?;
        Ok(Self { secret, kem: None })
    }

    /// [`Self::generate`] with the seed of a one-time post-quantum key
    /// beside it: the T of a device link.
    pub fn generate_with_kem() -> Result<Self, CloudError> {
        let mut t = Self::generate()?;
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(seed.as_mut_slice())
            .map_err(|e| CloudError::new(code::CRYPTO, format!("no random source: {e}")))?;
        t.kem = Some(seed);
        Ok(t)
    }

    /// A key the caller holds already, from wiped memory to wiped memory.
    pub fn new(secret: Zeroizing<[u8; 32]>) -> Self {
        Self { secret, kem: None }
    }

    /// A second holder of the same key and of what it carries: the
    /// listener of a procedure takes one, the procedure keeps the other.
    pub fn again(&self) -> Self {
        Self {
            secret: Zeroizing::new(*self.secret),
            kem: self.kem.as_ref().map(|k| Zeroizing::new(**k)),
        }
    }

    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.secret
    }

    /// The seed of the one-time post-quantum key beside T, when it has one.
    pub fn kem_seed(&self) -> Option<&[u8; 32]> {
        self.kem.as_deref()
    }
}

impl fmt::Debug for TempKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TempKey(..)")
    }
}

/// The key of the messenger's identity at work, without giving it out
/// (cloud-api.md §12, 2.3). Keys are 64 hex, lower case.
pub trait Signer: Send + Sync {
    /// Whether the identity can sign now, without touching it:
    /// `messenger_stopped` with why while the runtime is not up (starting,
    /// switched off, a start that failed). A signer always at hand is.
    fn ready(&self) -> Result<(), CloudError> {
        Ok(())
    }
    /// The public key of the identity.
    fn pubkey(&self) -> SeamFuture<'_, String>;
    /// When the identity was put on this device (made or brought), unix
    /// seconds: what tells a sync binding older than the key from one made
    /// for it (platform-spec 9.9). `None`: not known.
    fn since(&self) -> SeamFuture<'_, Option<i64>> {
        Box::pin(async { Ok(None) })
    }
    /// An event of kind 27235 with the tags `u` (exactly `url`), `method`
    /// and, when the body is not empty, `payload` (its sha256), signed by
    /// the identity now. Only for what [`nip98_signs`] takes.
    fn nip98<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload_sha256: Option<[u8; 32]>,
    ) -> SeamFuture<'a, WireEvent>;
    /// NIP-44 v2 to the key `to`: the payload as NIP-44 writes it (base64
    /// text), as bytes.
    fn nip44_encrypt<'a>(&'a self, to: &'a str, plaintext: &'a [u8]) -> SeamFuture<'a, Vec<u8>>;
    /// The inverse of [`Signer::nip44_encrypt`], from the key `from`.
    fn nip44_decrypt<'a>(
        &'a self,
        from: &'a str,
        ciphertext: &'a [u8],
    ) -> SeamFuture<'a, Zeroizing<Vec<u8>>>;
    /// [`Signer::nip98`] made at `created_at` (unix seconds) instead of
    /// now: the clock of the server after an `auth_expired`
    /// (spec/vstore.md §14). A signer that cannot says `not_supported`.
    fn nip98_at<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload_sha256: Option<[u8; 32]>,
        created_at: u64,
    ) -> SeamFuture<'a, WireEvent> {
        let _ = (method, url, payload_sha256, created_at);
        not_supported("nip98_at")
    }
    /// HKDF-SHA256 of the nsec with the salt [`DERIVE_SALT`] and the info
    /// `label`, one of [`DERIVE_LABELS`] (cloud-recovery.md §3): a secret of
    /// the identity for one purpose, never the nsec. Another label is
    /// `bad_request`; a signer that cannot says `not_supported`.
    fn derive_secret<'a>(&'a self, label: &'a str) -> SeamFuture<'a, Zeroizing<[u8; 32]>> {
        let _ = label;
        not_supported("derive_secret")
    }
    /// The 32 bytes of the nsec, for the escrow of the module `cloud` alone
    /// (cloud-recovery.md §4): the one place the key leaves the lock, in a
    /// wiped buffer, and only while the lock is open (`locked` otherwise).
    /// A signer that cannot says `not_supported`.
    fn export_for_escrow(&self) -> SeamFuture<'_, Zeroizing<[u8; 32]>> {
        not_supported("export_for_escrow")
    }
    /// Step 6 of a restore from the escrow (cloud-recovery.md §7): the nsec
    /// goes into the box of the lock as the identity of this device, and the
    /// messenger starts with it. Refused while an identity exists
    /// (`bad_request`) or the lock is closed (`locked`); a signer that cannot
    /// says `not_supported`.
    fn import_for_restore<'a>(&'a self, nsec: &'a [u8; 32]) -> SeamFuture<'a, ()> {
        let _ = nsec;
        not_supported("import_for_restore")
    }
}

/// The salt of what [`Signer::derive_secret`] gives (cloud-recovery.md §3).
pub const DERIVE_SALT: &str = "veydan-cloud";

/// The info of the passphrase of the sync vault on Veydan Cloud: its base64
/// is the passphrase (internal/vcloud-plan.md 4.8).
pub const SYNC_VAULT_PASSPHRASE: &str = "sync-vault-passphrase/1";

/// The only labels [`Signer::derive_secret`] derives.
pub const DERIVE_LABELS: [&str; 1] = [SYNC_VAULT_PASSPHRASE];

/// What [`Signer::derive_secret`] gives for the 32 bytes of an nsec:
/// HKDF-SHA256, salt [`DERIVE_SALT`], info `label` of [`DERIVE_LABELS`]
/// (cloud-recovery.md §3). The one derivation of every signer — the
/// messenger's and the one in memory of a restore — so they cannot drift.
pub fn derive_from_nsec(nsec: &[u8], label: &str) -> Result<Zeroizing<[u8; 32]>, CloudError> {
    if !DERIVE_LABELS.contains(&label) {
        return Err(CloudError::new(code::BAD_REQUEST, format!("no secret is derived for {label:?}")));
    }
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(DERIVE_SALT.as_bytes()), nsec);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(label.as_bytes(), out.as_mut_slice())
        .map_err(|_| CloudError::new(code::CRYPTO, "the derivation failed"))?;
    Ok(out)
}

/// The kind of the event [`Signer::nip98`] signs (NIP-98).
pub const NIP98_KIND: u16 = 27235;

/// The longest address [`Signer::nip98`] signs for.
pub const NIP98_MAX_URL: usize = 4096;

/// What [`Signer::nip98`] signs for: a method that is a word of letters and
/// an http(s) address no longer than [`NIP98_MAX_URL`], without a space or
/// a control character; the rest is `bad_request`. The one rule of every
/// signer — the messenger's and the fixed one of the tests of the module
/// `cloud` — so they cannot drift: a signer of a test that signed more
/// than the app does let a statement of a set of shares pass every test
/// and fail in the app (row 122 of the plan).
pub fn nip98_signs(method: &str, url: &str) -> Result<(), CloudError> {
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(CloudError::new(code::BAD_REQUEST, "the method of a request is a word of letters"));
    }
    let scheme = url.starts_with("https://") || url.starts_with("http://");
    if !scheme || url.len() > NIP98_MAX_URL || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CloudError::new(code::BAD_REQUEST, "the address of a request is an http(s) URL"));
    }
    Ok(())
}

/// The `u` of the event of a statement of a set of shares
/// (cloud-recovery.md §8.5): what the owner signs it for with
/// [`Signer::nip98`]. An https address, as [`nip98_signs`] takes no other;
/// a name that is no server (`.invalid`, RFC 2606).
pub const RECOVERY_SET_URL: &str = "https://veydan-recovery-set.invalid/1";

/// The `method` of the event of a statement of a set of shares: a word no
/// request has.
pub const RECOVERY_SET_METHOD: &str = "SET";

/// Whether `event` is of the form of a statement of a set of shares over
/// the text whose SHA-256 is `payload` (64 hex): kind [`NIP98_KIND`], no
/// content, and each of `u` ([`RECOVERY_SET_URL`]), `method`
/// ([`RECOVERY_SET_METHOD`]) and `payload` there once, a name and a value.
/// Other tags (the salt of the app's signer) are not read. `Err` says
/// what is not. The key and the signature are the caller's to check: the
/// module `cloud` reads a statement through this, and the test of the
/// signer of the app holds the event it makes to it.
pub fn recovery_set_form(event: &WireEvent, payload: &str) -> Result<(), &'static str> {
    fn tag<'a>(event: &'a WireEvent, name: &str) -> Option<&'a str> {
        let mut found = event.tags.iter().filter(|t| t.first().map(String::as_str) == Some(name));
        let first = found.next()?;
        if found.next().is_some() || first.len() != 2 {
            return None;
        }
        first.get(1).map(String::as_str)
    }
    if event.kind != NIP98_KIND || !event.content.is_empty() {
        return Err("the event is not of the form of a statement");
    }
    if tag(event, "u") != Some(RECOVERY_SET_URL) || tag(event, "method") != Some(RECOVERY_SET_METHOD) {
        return Err("the event is not signed as a statement");
    }
    if tag(event, "payload") != Some(payload) {
        return Err("the event is over another text");
    }
    Ok(())
}

fn not_supported<'a, T: Send + 'a>(what: &'static str) -> SeamFuture<'a, T> {
    Box::pin(async move {
        Err(CloudError::new(
            code::NOT_SUPPORTED,
            format!("the signer does not do {what}"),
        ))
    })
}

/// A host of `/vault/` as `storage[]` of the manifest names it
/// (internal/vcloud-plan.md 3.3, 4.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageHost {
    /// The `public_url` of vstore, `https://media-eu.example.com/vault`.
    pub url: String,
    /// Regions served, `*` for any (internal/vcloud-plan.md 3.3).
    pub regions: Vec<String>,
    /// Lower first.
    pub priority: u32,
}

/// `storage[]` of the manifest in use, from the messenger that keeps it.
pub trait VaultHosts: Send + Sync {
    /// The hosts for the region of the device, the one to try first first;
    /// none while the servers in use are not the project's (plan 4.5).
    fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>>;
    /// One request to a host of `storage[]` by the messenger's client: by a
    /// bridge wherever the media go by one, made again when that way changes
    /// (spec/vstore.md §14). Any other host is `no_host`, a network failure
    /// `transport`; every answer of a server is `Ok`.
    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        let _ = request;
        not_supported("send")
    }
}

/// Service notes over the messenger's own wire (cloud-api.md §12,
/// messenger-wire.md §3): the module `cloud` never goes to the relays
/// itself.
pub trait PeerNotes: Send + Sync {
    /// A note to an approved contact (`full_chat`), only of [`PEER_TYPES`].
    fn send<'a>(&'a self, note: Note, peer: &'a str) -> SeamFuture<'a, ()>;
    /// A note to my own devices (kind 30078, sealed and wrapped to my key
    /// alone), only of [`OWN_TYPES`].
    fn send_own(&self, note: Note) -> SeamFuture<'_, ()>;
    /// A note to any key, only of [`TO_KEY_TYPES`].
    fn send_to_key<'a>(&'a self, note: Note, pubkey: &'a str) -> SeamFuture<'a, ()>;
    /// [`Self::send_to_key`] in a hybrid wrap: sealed to `pubkey` and to
    /// `kem`, the one-time ML-KEM-768 key (base64) the holder of `pubkey`
    /// showed in the code event of a device link. Never falls back to a
    /// NIP-44 wrap: a key that does not read is `bad_request` and nothing
    /// is sent. A messenger that cannot says `not_supported`.
    fn send_to_key_sealed<'a>(
        &'a self,
        note: Note,
        pubkey: &'a str,
        kem: &'a str,
    ) -> SeamFuture<'a, ()> {
        let _ = (note, pubkey, kem);
        not_supported("send_to_key_sealed")
    }
    /// The notes of [`TO_KEY_TYPES`] that come to T, before there is an
    /// identity. Dropping the receiver ends the listening. A T with a
    /// one-time post-quantum key ([`TempKey::kem_seed`]) hears the notes
    /// sealed to that key as well ([`Note::hybrid`]), and none sealed to
    /// another.
    fn listen_as(&self, t: TempKey) -> SeamFuture<'_, mpsc::Receiver<Note>>;
    /// The notes that come to the identity and are the module `cloud`'s
    /// (messenger-wire.md §3): those of [`PEER_TYPES`] from an approved
    /// contact, `from` the sealer, and those of [`OWN_TYPES`] from my other
    /// devices, `from` my own key. Dropping the receiver ends the listening;
    /// a messenger that cannot says `not_supported`.
    fn incoming(&self) -> SeamFuture<'_, mpsc::Receiver<Note>> {
        not_supported("incoming")
    }
    /// The wrap a note to the approved contact `peer` would leave in, as
    /// [`Self::send_sealed`] builds it: `true` hybrid (the messenger holds
    /// the key of that person), `false` NIP-44 (cloud-recovery.md 8.7).
    /// With `wait`, after a real answer of the relays about the person's
    /// key record: a key held is hybrid without a question; relays that
    /// answered to their end without a record are NIP-44 (decision D5);
    /// none answering is `transport`, never «NIP-44». Without it, what is
    /// held, nothing asked and nothing waited for. A messenger that
    /// cannot tell says `not_supported`.
    fn seal_form<'a>(&'a self, peer: &'a str, wait: bool) -> SeamFuture<'a, bool> {
        let _ = (peer, wait);
        not_supported("seal_form")
    }
    /// [`Self::send`] that says which wrap the note left in: `true`
    /// hybrid. With `hybrid_only` a note that would leave in a NIP-44 wrap
    /// does not leave at all: an error, nothing queued. A messenger that
    /// cannot tell sends as [`Self::send`] and answers `false` (counted as
    /// NIP-44), and refuses `hybrid_only` with `not_supported`.
    fn send_sealed<'a>(&'a self, note: Note, peer: &'a str, hybrid_only: bool) -> SeamFuture<'a, bool> {
        if hybrid_only {
            return not_supported("send_sealed");
        }
        Box::pin(async move {
            self.send(note, peer).await?;
            Ok(false)
        })
    }
    /// Publishes the key event of an answer (cloud-recovery.md 8.7): kind
    /// 30078 signed by T, `d` the hex of `T.pub`, made at `created_at` and
    /// forgotten at `expires_at`, whose content names the one-time
    /// post-quantum key of `t` ([`TempKey::kem_seed`]) for
    /// `recovery.answer`; to every relay of the set, again to those that did
    /// not take it (R3). Published again with a later `created_at` it
    /// replaces the earlier one. A T without one is `bad_request`; a
    /// messenger that cannot says `not_supported`.
    fn offer_answer_key<'a>(&'a self, t: &'a TempKey, created_at: u64, expires_at: u64) -> SeamFuture<'a, ()> {
        let _ = (t, created_at, expires_at);
        not_supported("offer_answer_key")
    }
    /// What the relays hold of the key event of an answer of the key
    /// `t_pub`, after a real answer: none answering is `transport`.
    fn answer_key<'a>(&'a self, t_pub: &'a str) -> SeamFuture<'a, AnswerKey> {
        let _ = t_pub;
        not_supported("answer_key")
    }
}

/// The key event of an answer of a recovery request on the relays
/// ([`PeerNotes::answer_key`], cloud-recovery.md 8.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerKey {
    /// The one-time ML-KEM-768 key (base64) the asking device showed,
    /// signed by T: the answer is sealed to T and to it.
    Key(String),
    /// The relays answered to their end and hold none: an app from before
    /// the key, which reads a NIP-44 wrap alone.
    Old,
    /// The relays hold an event of T, and it expired: a request that is
    /// over, or whose event was not made anew — nothing is sent, the
    /// request is to be made again (R3).
    Expired,
    /// An event of T this build does not read (a version, an algorithm, a
    /// damaged key): nothing is sent to it.
    Unreadable,
}

/// An approved contact (`full_chat`) as the picker of the trusted people
/// shows it (cloud-recovery.md §8.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedContact {
    /// 64 hex, lower case.
    pub pubkey: String,
    /// The name the contact is known by here; never empty.
    pub name: String,
}

/// The address book of the messenger, as far as the module `cloud` needs
/// it: whom a service note may go to.
pub trait Contacts: Send + Sync {
    /// The contacts we both chose to talk with, by name.
    fn approved(&self) -> SeamFuture<'_, Vec<ApprovedContact>>;
}

/// How long the free public media of the messenger keeps a file of a chat
/// or a channel, days, counted from its last download through that server:
/// the retention of an account without Veydan Cloud. Pictures (avatars,
/// group pictures, covers) are kept 90 days; an account of Veydan Cloud
/// chooses its own term, shorter or longer (`CloudPlan`), and below this
/// one its files go up brief (`messenger_media::backend::chunk_type`).
pub const FREE_MEDIA_RETENTION_DAYS: u64 = 14;

/// What the account of the identity at work has of Veydan Cloud, as the
/// module `cloud` keeps it on this device, for a module that stores for the
/// user: the channels of communities keep their files on the free public
/// media of the messenger unless the account has more, and the files of
/// both go up brief when it keeps them less.
pub trait CloudPlan: Send + Sync {
    /// How long the account's media keeps a file, days: `None` without an
    /// account of Veydan Cloud for this identity (the free public media,
    /// [`FREE_MEDIA_RETENTION_DAYS`]); `Some(0)` for no limit.
    fn media_retention_days(&self) -> SeamFuture<'_, Option<u64>>;
}

/// How long the media of the account at work keeps a file, days, as the
/// module `cloud` says through [`CloudPlan`] (`Some(0)`: no limit): the
/// free retention without an account of Veydan Cloud or without the
/// module, `None` when it could not say. The chats and the channels ask it
/// so, and send the same file again as its chunks within one window.
pub async fn media_retention_days<R, M>(manager: &M) -> Option<u64>
where
    R: Runtime,
    M: Manager<R>,
{
    match seam::<dyn CloudPlan, R, M>(manager) {
        Some(plan) => retention_of(Some(plan.media_retention_days().await)),
        None => retention_of(None),
    }
}

/// [`media_retention_days`] of what the seam answered (`None`: no seam).
fn retention_of(answer: Option<Result<Option<u64>, CloudError>>) -> Option<u64> {
    match answer {
        Some(Ok(days)) => Some(days.unwrap_or(FREE_MEDIA_RETENTION_DAYS)),
        Some(Err(_)) => None,
        None => Some(FREE_MEDIA_RETENTION_DAYS),
    }
}

/// The identity at work of the messenger, for a module that speaks its
/// network as the same person: the channels of communities, signed by the
/// same npub (internal/communities-spec.md §15). That module signs what it
/// writes itself, journals and sealed content alike, so the secret is lent
/// while a session runs, in a buffer that is wiped. Its requests go by the
/// messenger's relays, a seam keyed by `messenger_core::Transport`, a shape
/// both sides know and the shell does not.
pub trait NetworkSession: Send + Sync {
    /// The session now; `None` while there is none: no identity, the lock
    /// closed, the messenger off or its servers not chosen yet.
    fn session(&self) -> SeamFuture<'_, Option<SessionKey>>;
}

/// The secret of the identity at work and the generation of the
/// messenger's connections: a number that changes whenever they are made
/// anew, after which what the borrower subscribed to is gone and is asked
/// for again. Debug names the generation only.
pub struct SessionKey {
    pub secret: Zeroizing<[u8; 32]>,
    pub generation: u64,
}

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionKey").field("generation", &self.generation).finish_non_exhaustive()
    }
}

/// What the user chose of a chat, as the messenger keeps it and carries it
/// to the user's other devices. A module whose rows join the list of chats
/// (a channel: `channel:<id>`) has them chosen by the messenger's commands
/// (`messenger_chat_set_pinned`, `…_muted`, `…_archived`) and reads them
/// back here: the list of chats is the messenger's, the rows are not.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPref {
    pub chat_id: String,
    pub pinned: bool,
    pub muted: bool,
    pub archived: bool,
}

/// The messenger's server of files on the loopback (messenger-app
/// `MediaServer`) for another module's pages, as a chat uses it: a video
/// or a sound plays and seeks from its file however large it is, and the
/// composer takes a frame of a video it sends (the channels of
/// communities).
pub trait MediaUrls: Send + Sync {
    /// Where the webview reads the file at `path`, served as `mime`;
    /// `None` when the server cannot run.
    fn url<'a>(&'a self, path: &'a std::path::Path, mime: &'a str) -> SeamFuture<'a, Option<String>>;
}

/// The app keys of the private servers of the messenger's user (the `k` of
/// a server's card, kept with its media server), by the base address of
/// that media server: a write of the channels of communities to a server of
/// the kit carries it (internal/communities-wire.md §9.1).
pub trait MediaKeys: Send + Sync {
    /// `(base address, app key)` of every media server that has one.
    fn app_keys(&self) -> SeamFuture<'_, Vec<(String, Zeroizing<String>)>>;
}

/// One key of a channel's staff the owner's Veydan Cloud is asked to count
/// as his (`PUT /cloud/v1/delegates`, services/cloud/spec/cloud-api.md §17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatePut {
    /// 64 hex.
    pub pubkey: String,
    pub label: String,
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day: Option<u64>,
    /// The event of kind 27236 the key signed (§17.1).
    pub proof: serde_json::Value,
}

/// The delegates of the account of the user at work in Veydan Cloud, for
/// the keepers of the channels of communities (internal/communities-wire.md
/// §9.2): the staff of the owner's channels upload into his plan.
pub trait CloudDelegates: Send + Sync {
    /// The npub (64 hex) of the account kept on this device for the identity
    /// at work, when there is one that is not suspended.
    fn account(&self) -> SeamFuture<'_, Option<String>>;
    /// `PUT /cloud/v1/delegates`.
    fn put<'a>(&'a self, delegate: &'a DelegatePut) -> SeamFuture<'a, ()>;
    /// `DELETE /cloud/v1/delegates?pubkey=`.
    fn revoke<'a>(&'a self, pubkey: &'a str) -> SeamFuture<'a, ()>;
}

/// The choices the messenger keeps of chats, for another module's rows of
/// its list (internal/communities-stage1.md §6.2).
pub trait ChatPrefs: Send + Sync {
    /// The choices made of chats whose id starts with `prefix`; a chat no
    /// choice was made of is not among them.
    fn prefs<'a>(&'a self, prefix: &'a str) -> SeamFuture<'a, Vec<ChatPref>>;
}

/// How long a code of a link, its key T and the wrap with the nsec live
/// (cloud-recovery.md §6): ten minutes.
pub const LINK_TTL_SECS: u64 = 600;

/// What the device that shows a code of a link waits for (decision D16 of
/// internal/pq-plan.md, cloud-recovery.md §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPurpose {
    /// A device without an account: the account, with its post-quantum
    /// secret when the sender holds one.
    Account,
    /// A device that has the account: the post-quantum secret alone
    /// («подтвердить это устройство»).
    Confirm,
}

/// What the code event of a link says of the device that waits (its
/// content, cloud-recovery.md §6, «Событие кода»).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOffer {
    /// An empty content: an app from before the one-time key, which reads
    /// a blob v1 in a NIP-44 wrap and nothing else.
    Old,
    /// The one-time ML-KEM-768 key of the device (base64), what it waits
    /// for, and the proof the content carries that both are of the device
    /// that shows the code (`veydan_recovery::devicelink::offer_mac`):
    /// carried here as it was read, and checked by the sender with the
    /// code before anything goes to the key.
    Key { kem: String, purpose: LinkPurpose, mac: [u8; 32] },
    /// A content this build does not read (a newer app): nothing is sent.
    Unreadable,
}

/// A live code of a link found on the relays ([`DeviceLink::find_code`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCodeFound {
    /// The key T that signed it, 64 hex.
    pub t_pub: String,
    /// Its NIP-40 `expiration`, unix seconds, when it names one.
    pub expires_at: Option<u64>,
    /// What its content offers. The event is signed by T and the signature
    /// was checked: the offer is its author's. Whether the author is the
    /// device that shows the code is told by the proof of the offer.
    pub offer: LinkOffer,
}

/// The post-quantum secret of the account as it travels between its
/// holders: a device link, the escrow of the twelve words, a key backup
/// (internal/pq-plan.md, task 2д). Wiped when dropped; Debug names the
/// generation only.
pub struct PqCarried {
    /// The generation of the secret, 1 or greater.
    pub generation: u32,
    pub secret: Zeroizing<[u8; 32]>,
}

/// The road a secret came to this device by ([`PqAccount::adopt_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqRoad {
    /// Another device of the account handed it over (a device link).
    Link,
    /// It was read from the escrow of the twelve words.
    Words,
}

impl fmt::Debug for PqCarried {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PqCarried(generation {})", self.generation)
    }
}

/// What a device may hand on of the post-quantum secret of its account
/// ([`PqAccount::held`]).
#[derive(Debug)]
pub enum PqHeld {
    /// The account has no secret as far as this device knows.
    None,
    /// This device is a rightful holder of it.
    Secret(PqCarried),
    /// The account has a secret and this device is to be confirmed (or
    /// what it stores as the secret does not read): it hands on nothing,
    /// and a copy of the account made from it (an escrow, a backup, a
    /// link) lacks the secret. `record_generation`: the generation of the
    /// record of the account, 0 when none is known.
    Unconfirmed { record_generation: u32 },
}

/// [`PqHeld`] without the secret: what [`PqAccount::held_generation`]
/// tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqHolds {
    /// The account has no secret as far as this device knows.
    None,
    /// This device holds the secret of this generation.
    Holds(u32),
    /// As [`PqHeld::Unconfirmed`].
    Unconfirmed { record_generation: u32 },
}

impl From<&PqHeld> for PqHolds {
    fn from(held: &PqHeld) -> Self {
        match held {
            PqHeld::None => Self::None,
            PqHeld::Secret(carried) => Self::Holds(carried.generation),
            PqHeld::Unconfirmed { record_generation } => Self::Unconfirmed {
                record_generation: *record_generation,
            },
        }
    }
}

/// The half of the passphrase v2 of the sync vault that comes of the
/// post-quantum secret of one generation: the label `vault/1` of that
/// secret (internal/cloud-recovery.md 14.2). The secret itself never
/// leaves the messenger. Wiped when dropped; Debug names the generation.
pub struct VaultKey {
    /// The generation of the secret, 1 or greater.
    pub generation: u32,
    pub key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for VaultKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VaultKey(generation {})", self.generation)
    }
}

/// The keys this device has for the passphrase v2 of the sync vault
/// ([`PqAccount::vault_keys`]). All empty on a device whose account has no
/// secret, and on one that is to be confirmed.
#[derive(Debug, Default)]
pub struct VaultKeys {
    /// Of the secret this device is a rightful holder of.
    pub current: Option<VaultKey>,
    /// Of the secrets of earlier generations the device still keeps
    /// (decision D21 of internal/pq-plan.md), the latest first: a vault
    /// whose manifest nobody wrapped again since opens with one of them.
    pub earlier: Vec<VaultKey>,
    /// The generation a reset of the secret made on this device because
    /// the secret may be in other hands (internal/cloud-recovery.md 14.2):
    /// a vault that lived under a generation before it is not closed, and
    /// says so (`pq_reset`) until it is made anew.
    pub leak_before: Option<u32>,
}

/// What the module `cloud` tells the messenger of the sync vault the
/// archive of the chats goes into ([`PqAccount::vault_noted`]), for the
/// messenger's status. The marks of a chat and of a group speak of the
/// messages alone and do not read it (the owner's word, 2026-12-06); the
/// sync settings warn of a vault that is not closed (`warning` of the
/// status of the vault).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultNote {
    /// `none` (no sync vault), `own` (a storage of the user's, under a
    /// passphrase typed by a person), or of Veydan Cloud: `v1` (opens with
    /// the passphrase derived from the identity alone), `rewrapped` (no
    /// longer, but its key once lay under that passphrase), `v2`.
    pub vault: String,
    /// The vault is closed against whoever computes the nsec later.
    pub closed: bool,
    /// Why it is not, in words (`passphrase_v1`, `rewrapped_only`,
    /// `escrow_shares`).
    #[serde(default)]
    pub exposed: Vec<String>,
    /// This device is bound to a vault: its archive goes there. False when
    /// sync is turned off, the account of Veydan Cloud is deleted, or it
    /// was never bound — the vault is then told `unknown`, and the archive
    /// of this device goes nowhere (internal/messenger-wire.md §4, «Ключ,
    /// лежавший в хранилище под одним nsec»). A note without it (of an
    /// older side) is of a bound device: missing never means «left».
    #[serde(default = "bound_by_default")]
    pub bound: bool,
    /// Of a closed vault made anew from another one (its origin `moved`,
    /// vouched for by the secret): when, unix seconds; 0 otherwise. What
    /// lay in the vault before it was carried over: a device that never
    /// saw that vault open learns from it that the keys of the groups
    /// before this moment lay there.
    #[serde(default)]
    pub moved_at: u64,
}

/// [`VaultNote::bound`] of a note that does not say it.
pub fn bound_by_default() -> bool {
    true
}

/// What became of a secret brought to this device ([`PqAccount::adopt`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PqAdopted {
    /// It is the secret of this device now (or was already).
    Installed,
    /// Not installed: the word says why (`pq_generation_stale`,
    /// `pq_generation_conflict`). The account itself is in place, and the
    /// device is to be confirmed.
    Refused(String),
}

/// The words of [`PqAdopted::Refused`] and of the refusals of a link that
/// concern the post-quantum secret (messenger-wire.md §3).
pub mod pq_code {
    /// The secret brought is of a generation below the account's.
    pub const STALE: &str = "pq_generation_stale";
    /// The secret brought is another one than the account's under the
    /// same generation.
    pub const CONFLICT: &str = "pq_generation_conflict";
    /// The account has no post-quantum secret: nothing to confirm with.
    pub const OFF: &str = "pq_off";
    /// The secret brought is another one than the secret of this device
    /// under the same generation, and the key of this device is the one
    /// that stands (of two keys under one generation, the smaller): the
    /// brought one yields. Nothing was taken, and the copy it came from
    /// may be written over with the secret of this device.
    pub const YIELDS: &str = "pq_generation_yields";
    /// This device is itself to be confirmed: it hands on nothing.
    pub const NEEDS_CONFIRM: &str = "pq_needs_confirm";
    /// This device holds a secret the account has not settled on yet: its
    /// record has not come back from the relays as this key. Nothing that
    /// outlives the device is written with it — not the escrow of the
    /// twelve words, not the wrap of the sync vault — until it has: two
    /// devices may have made a secret each, and one of them yields.
    pub const UNSETTLED: &str = "pq_unsettled";
    /// A secret came in a wrap that was not sealed to the one-time key.
    pub const UNSEALED: &str = "pq_unsealed";

    /// The word of a refusal as a page is told it. [`YIELDS`] is told as
    /// [`CONFLICT`], the word the pages have a sentence for: to the person
    /// both are «the secret that came is another one than the account's
    /// under this generation, nothing was changed»; which of the two keys
    /// stands matters to the code that writes the copies, not to a screen.
    pub fn for_page(word: &str) -> &str {
        match word {
            YIELDS => CONFLICT,
            other => other,
        }
    }

    /// The reset of the secret of the account (`messenger_pq_reset`) was
    /// refused by the store of secrets: what this device holds may be
    /// under a replaced key of the vault that waits for the PIN this
    /// device had. Nothing was written; that PIN named, the reset is tried
    /// again (internal/pq-plan.md §11, rows 108, 109).
    pub const RESET_STORE_PIN: &str = "pq_reset_store_pin";

    /// The word of a reset refused by the store of secrets, from the text
    /// of the failure of the store (a box of the lock keeps it as it is:
    /// `veydan_lock::BoxFailure::Store`): [`RESET_STORE_PIN`] when it says
    /// that a replaced key waits ([`veydan_lock::ERR_REPLACED_WAITS`]),
    /// none for any other failure — the database, a key that changed while
    /// the value was read.
    pub fn reset_store(failure: &str) -> Option<&'static str> {
        failure
            .starts_with(veydan_lock::ERR_REPLACED_WAITS)
            .then_some(RESET_STORE_PIN)
    }
}

/// The identity taken over on a new device ([`DeviceLink::take_over`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenOver {
    /// The key of the identity, 64 hex.
    pub pubkey: String,
    /// What became of the post-quantum secret that came with it; `None`
    /// when none came.
    pub pq: Option<PqAdopted>,
    /// The device is left to be confirmed: the account has a secret (the
    /// record of this generation, asked of the relays when they could be
    /// reached) and what came did not bring it. A take-over is never told
    /// as a success of the protection when it is not one.
    pub unconfirmed: Option<u32>,
    /// Nothing came and the relays did not answer whether the account has
    /// a record: neither «to be confirmed» nor «no protection» is known
    /// (seventh review, S17).
    pub unconfirmed_unknown: bool,
}

/// What the messenger does for the linking of a device besides the notes
/// (cloud-recovery.md §6, messenger-wire.md §3): the typed code on the
/// relays, the nsec handed over after the lock's secret and taken over on the
/// new device, the end of the procedure. Keys are 64 hex, lower case.
pub trait DeviceLink: Send + Sync {
    /// The nsec of the identity for the inner wrap of a link: only after
    /// the lock's secret, counted as an unlock is (`wrong_password`); a
    /// device without a lock needs none. The same gate stands before the
    /// post-quantum secret of a confirmation.
    fn hand_over<'a>(&'a self, password: Option<&'a str>) -> SeamFuture<'a, Zeroizing<[u8; 32]>>;
    /// The identity of `nsec` imported on this device, the lock opened with
    /// `password` first when it is closed (`locked` without one); its key.
    /// `pq`: the post-quantum secret that came with it, taken as
    /// [`PqAccount::adopt`] takes one, after the key is in place and
    /// before the first session of the device, which would otherwise
    /// publish what it holds. A secret that is refused leaves the identity
    /// imported.
    fn take_over<'a>(
        &'a self,
        nsec: Zeroizing<[u8; 32]>,
        pq: Option<PqCarried>,
        password: Option<&'a str>,
    ) -> SeamFuture<'a, TakenOver>;
    /// The public half of the one-time post-quantum key of `t`
    /// ([`TempKey::kem_seed`]), base64 as the code event shows it: what
    /// the proof of the event is made over. `None` for a T without one,
    /// and for a messenger that seals to no such key.
    fn one_time_key(&self, t: &TempKey) -> Option<String>;
    /// Publishes the kind 30078 of a code: signed by T, `d` = hex sha256 of
    /// the code, forgotten at `expires_at`; the id of the event. Its
    /// content names the one-time post-quantum key of `t`
    /// ([`Self::one_time_key`]), `purpose` and `mac`, the proof of both
    /// under the code, which the caller makes (it knows the code; the
    /// messenger does not); a T without a key publishes the empty content
    /// of an app from before it. A key is never published without its
    /// proof: `mac` missing for a T that has one is an error.
    fn publish_code<'a>(
        &'a self,
        t: &'a TempKey,
        d: &'a str,
        expires_at: u64,
        purpose: LinkPurpose,
        mac: Option<&'a [u8; 32]>,
    ) -> SeamFuture<'a, String>;
    /// The key T, the `expiration` and the offer of the latest live kind
    /// 30078 under `d`, if any; with `t_pub` (the key a QR named), of that
    /// key alone.
    fn find_code<'a>(
        &'a self,
        d: &'a str,
        t_pub: Option<&'a str>,
    ) -> SeamFuture<'a, Option<LinkCodeFound>>;
    /// NIP-09 of an event of T (its code), signed by T.
    fn delete_code<'a>(&'a self, t: &'a TempKey, event_id: &'a str) -> SeamFuture<'a, ()>;
    /// `device.link.done` with `t_pub` to my own devices. `sealed`: the
    /// link brought the post-quantum secret and this device installed it,
    /// so the note goes as every note of my devices does (to the key of
    /// the account, which the sender holds); otherwise in a NIP-44 wrap
    /// whatever key of the account is known, because the device that
    /// waits for it may be an app from before the hybrid wrap or may not
    /// hold the secret. The note says the public key T and nothing else.
    fn send_done<'a>(&'a self, t_pub: &'a str, sealed: bool) -> SeamFuture<'a, ()>;
    /// Waits until `until` for `device.link.done` with this `t_pub` from one
    /// of my devices: whether it came.
    fn await_done<'a>(&'a self, t_pub: &'a str, until: u64) -> SeamFuture<'a, bool>;
    /// NIP-09 of every wrap [`PeerNotes::send_to_key`] sent to `t_pub`, by
    /// the outer keys it kept; nothing when it kept none.
    fn withdraw<'a>(&'a self, t_pub: &'a str) -> SeamFuture<'a, ()>;
    /// The picture of `text` as a QR code (SVG), drawn as every code of the
    /// app is.
    fn qr_svg<'a>(&'a self, text: &'a str) -> SeamFuture<'a, String>;
}

/// The post-quantum secret of the account, as the messenger keeps it
/// (internal/pq-plan.md, task 2д-2; messenger-wire.md §2a): what the
/// module `cloud` needs of it to carry it in a device link and in the
/// escrow of the twelve words. The messenger owns the secret and the
/// rules; the module only carries.
pub trait PqAccount: Send + Sync {
    /// The account of this device, 64 hex: whose secret the seam speaks
    /// of. `no_identity` without one.
    fn account(&self) -> SeamFuture<'_, String>;
    /// What this device may hand on. Asked at the moment of use: the
    /// answer is never kept.
    fn held(&self) -> SeamFuture<'_, PqHeld>;
    /// [`Self::held`] without the secret: the generation alone, for what
    /// only tells the standing of this device (its card in the sync vault,
    /// platform-spec 9.8). The secret [`Self::held`] gives is wiped here at
    /// once; a seam that can tell the generation without reading the secret
    /// answers here itself. A secret the account has not settled on yet
    /// ([`Self::settled`]) is not told at all (`pq_unsettled`, as when the
    /// standing cannot be asked): the card is read by the other devices
    /// as «a copy of the secret of this generation lives there», and of
    /// two devices that made a secret each one yields. The device is not
    /// one to be confirmed either, so no card is written until its record
    /// came back or another one did.
    fn held_generation(&self) -> SeamFuture<'_, PqHolds> {
        Box::pin(async move {
            match self.held().await.map(|held| PqHolds::from(&held))? {
                PqHolds::Holds(_) if !self.settled().await? => Err(CloudError::new(
                    pq_code::UNSETTLED,
                    "the record of the secret of this device has not come back from the relays yet",
                )),
                holds => Ok(holds),
            }
        })
    }
    /// What names the key of a secret and tells nothing of the secret:
    /// `hex sha256` of the public key it gives, the key a record of the
    /// account carries. Two secrets made under one generation are told
    /// apart by it where no secret may lie: the card of a device, the
    /// note of what an escrow carries. `None` from a seam that makes no
    /// keys: there the generation alone tells.
    fn key_mark<'a>(&'a self, _pq: &'a PqCarried) -> SeamFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    /// [`Self::key_mark`] of the secret [`Self::held_generation`] tells
    /// of; `None` when it tells of none.
    fn held_mark(&self) -> SeamFuture<'_, Option<String>> {
        Box::pin(async move {
            if !matches!(self.held_generation().await, Ok(PqHolds::Holds(_))) {
                return Ok(None);
            }
            match self.held().await? {
                PqHeld::Secret(carried) => self.key_mark(&carried).await,
                _ => Ok(None),
            }
        })
    }
    /// [`Self::held`] after the relays were asked for the record of the
    /// account, when they can be reached: what a restore that brought no
    /// secret answers with, so that a device left to be confirmed is told
    /// as one.
    fn look(&self) -> SeamFuture<'_, PqHeld>;
    /// Takes a secret another holder brought, after the record of the
    /// account (asked of the relays when they can be reached): installed,
    /// or refused by a word of [`pq_code`]. `no_identity` without an
    /// account on the device.
    fn adopt(&self, pq: PqCarried) -> SeamFuture<'_, PqAdopted>;
    /// [`Self::adopt`], naming the road the secret came by: the messenger
    /// keeps it for the screen that asks the person for a copy of the
    /// secret (a device that was brought it knows that one exists). The
    /// rules of taking it are the same.
    fn adopt_by(&self, pq: PqCarried, road: PqRoad) -> SeamFuture<'_, PqAdopted> {
        let _ = road;
        self.adopt(pq)
    }
    /// A message each time the secret of this device or its standing
    /// changed (turned on, taken, made anew, to be confirmed): the copies
    /// of the account kept elsewhere are to be looked at again. Dropping
    /// the receiver ends it.
    fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>>;
    /// The module tells what the escrow of the twelve words it just wrote
    /// (or restored the account from) carries: the generation of the
    /// secret, 0 for none, and the word of why the secret of an account
    /// that has one was left out on purpose. On a device that holds the
    /// secret the word is the one a write of now goes by, told before the
    /// first such write too, and `shares` only where new words issued now
    /// would leave it out as well (their shares would leave classically to
    /// the trusted people in place): the screen then offers the key backup,
    /// never new words (internal/cloud-recovery.md 8.7). The messenger
    /// keeps it for the screen that warns before a logout and the screens
    /// of the copies; no secret is in it.
    fn escrow_noted<'a>(&'a self, generation: u32, withheld: Option<&'a str>) -> SeamFuture<'a, ()>;
    /// The module learnt that the twelve words of this device were
    /// replaced on another device (the escrow it wrote is gone and another
    /// one of the account stands, or a confirmation here found other words
    /// confirmed since): what it told before ([`Self::escrow_noted`]) is
    /// of words no longer in force, and nothing is known here of the ones
    /// that are. The messenger drops the note — the screen then takes what
    /// the other devices of the account tell of the escrow they wrote, and
    /// the card of this device tells of none — and says nothing of a copy
    /// lost: none was. Said after every look while it stands; a look that
    /// finds the escrow of this device standing again notes it again.
    ///
    /// Required, with no answer of its own here (as [`Self::settled_as`]):
    /// a seam that left it out would keep telling of words replaced
    /// elsewhere without a word (№3 of the review of 2026-12-12, the review
    /// of the seams).
    fn escrow_replaced(&self) -> SeamFuture<'_, ()>;
    /// The keys of the passphrase v2 of the sync vault, from what the
    /// device holds and knows now: no relay is asked. A device whose
    /// account has no secret answers with none, and its vault goes by the
    /// passphrase of before (internal/cloud-recovery.md 14.2).
    fn vault_keys(&self) -> SeamFuture<'_, VaultKeys> {
        Box::pin(async { Ok(VaultKeys::default()) })
    }
    /// [`Self::held`] as of an answer the relays gave now about the record
    /// of the account; `None` when no relay answered. What is written on
    /// the strength of «this device is the holder» (the wrap of the vault)
    /// asks this first: a device that missed a reset believes it holds the
    /// secret of the account until it hears of the record.
    fn fresh(&self) -> SeamFuture<'_, Option<PqHeld>> {
        Box::pin(async { Ok(None) })
    }
    /// The module tells what it found of the sync vault. The messenger
    /// keeps it for its status; no secret is in it.
    fn vault_noted<'a>(&'a self, _note: &'a VaultNote) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// Whether the secret [`Self::held`] gives is the one the account
    /// settled on: its record came back from the relays as this key
    /// (`ready`), not one still to be written (`unpublished`: two devices
    /// may have made a secret each at the same moment, and the one whose
    /// key yields is told so only by the record). What outlives the
    /// device — the escrow of the twelve words, the wrap of the sync vault
    /// — is written with a settled secret alone. A seam that knows no
    /// such difference says «settled».
    fn settled(&self) -> SeamFuture<'_, bool> {
        Box::pin(async { Ok(true) })
    }
    /// [`Self::settled`] of one secret: whether the secret this device
    /// holds now is the one whose key is `mark` ([`Self::key_mark`]) and
    /// the account settled on it, told from one read of what the device
    /// holds. A caller that read the secret ([`Self::held`]) and then asks
    /// whether «the secret» is settled may be answered of another one,
    /// put in its place between the two questions; asked by the mark of
    /// what it read, it is answered of that secret or told no. A seam
    /// that gives no marks answers as [`Self::settled`].
    ///
    /// Required, with no answer of its own here (round 5 of pq/enable,
    /// R5-6): a seam that left it out would be answered by
    /// [`Self::settled`] — of whatever secret it holds at that moment —
    /// and what the mark is asked for would be lost without a word.
    fn settled_as<'a>(&'a self, mark: &'a str) -> SeamFuture<'a, bool>;
    /// The generation of the secret the last key backup kept from this
    /// device carried — made here and said by the person to be kept, or
    /// the one the secret was taken from; `None`: none known here. A copy
    /// of the secret outside this device. `0` (no secret of the account)
    /// also while this device keeps a secret the account does not stand
    /// for: a copy of that one is none of the account's, whatever its
    /// number (the same of [`Self::escrow_generation`]).
    fn backup_generation(&self) -> SeamFuture<'_, Option<u32>> {
        Box::pin(async { Ok(None) })
    }
    /// The generation of the secret the last escrow of the twelve words
    /// this device wrote (or restored the account from) carried, as the
    /// module told it ([`Self::escrow_noted`]); `None`: none known here.
    /// With [`Self::backup_generation`], what the card of this device in
    /// the sync vault says of the copies it made, so that the other
    /// devices of the account know of them (platform-spec 9.8).
    fn escrow_generation(&self) -> SeamFuture<'_, Option<u32>> {
        Box::pin(async { Ok(None) })
    }
    /// While the answer lives the messenger does not turn the protection
    /// on by itself: the module is bringing the account (a restore by the
    /// twelve words), and the secret the account has comes right after
    /// its key. Dropped, the messenger goes on.
    fn hold_enabling(&self) -> Box<dyn std::any::Any + Send + Sync> {
        Box::new(())
    }
}

/// The cards of the vcloud bot (cloud-api.md §12, messenger-wire.md §3).
pub trait BotCards: Send + Sync {
    /// The cards from the pinned key, already filtered by the signer of
    /// the seal, as they come.
    fn cards(&self) -> SeamFuture<'_, mpsc::Receiver<Card>>;
    /// The card was handled: it is not given again.
    fn dismiss<'a>(&'a self, id: &'a str) -> SeamFuture<'a, ()>;
}

/// One HTTP request to a server of the project, as [`Http::send`] takes it.
/// `url` is sent exactly as written: a NIP-98 tag `u` signed for it matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// `GET`, `HEAD`, `POST`, `PUT` or `DELETE`.
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The answer of a server to an [`HttpRequest`]; header names in lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first value of the header `name`, whatever its case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Whose servers the messenger uses, and so whether Veydan Cloud may be
/// asked anything (internal/vcloud-plan.md 4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "servers", rename_all = "snake_case")]
pub enum CloudReach {
    /// The user has not chosen yet (onboarding): nothing goes out on its
    /// own. The bases of the manifest in use (the embedded one on a clean
    /// install) are here for a recovery the person starts (cloud-recovery.md
    /// §7, §8.5): the escrow and the rendezvous come before the choice.
    Unchosen { hosts: Vec<String> },
    /// The user's own servers: no request goes to a host of the project.
    Own,
    /// The project's servers: the bases (`https://host`) where `/cloud/`
    /// and `/vault/` answer, the preferred first.
    Veydan { hosts: Vec<String> },
}

/// The messenger's way to the servers of the project, with its bridges
/// (cloud-api.md §12: "маршрут через мост как у медиа"): a module that has
/// no HTTP client of its own reaches `/cloud/` through it.
pub trait Http: Send + Sync {
    /// Whose servers are in use, and the hosts of the project if theirs.
    fn reach(&self) -> SeamFuture<'_, CloudReach>;
    /// One request to a host [`Http::reach`] names; any other host, or any
    /// host while the servers are not the project's, is `no_host`. A
    /// network failure is `transport`; every answer of a server is `Ok`.
    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse>;
}

/// The way to the signed manifest of the project through a bridge of the
/// messenger, for the shell alone (`required`): under the screen of a block
/// of an update, when the project's places and GitHub are out of reach
/// (internal/platform-spec.md 14.8). Nothing else goes through it, and the
/// runtime of the messenger does not start for it.
pub trait ManifestBridge: Send + Sync {
    /// What each of `urls` answers, in their order, through a bridge written
    /// down on this device, opened for this ask and closed after it;
    /// `no_host` when none is written down.
    fn fetch<'a>(&'a self, urls: &'a [String]) -> SeamFuture<'a, Vec<Result<String, String>>>;
}

/// A box of the lock (veydan-lock's `SecretBox`) for a module that does not
/// depend on the lock: values kept under the vault key, on this device only.
pub trait LockBox: Send + Sync {
    /// The value under `key`; `locked` while the vault is closed.
    fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>>;
    /// Keeps `value` under `key`; `locked` while the vault is closed.
    fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()>;
    /// Removes the value under `key`; works while the vault is closed.
    fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()>;
}

/// The box `name` of the lock of the app.
struct AppLockBox<R: Runtime> {
    app: tauri::AppHandle<R>,
    name: &'static str,
}

/// A failure of the box in the words of the seams: only a value no key of
/// this device opens is `crypto`; a store that failed, or a value that may
/// be under a replaced key still closed, is `storage` (`SecretBox::read`).
fn box_error(e: veydan_lock::BoxFailure) -> CloudError {
    match e {
        veydan_lock::BoxFailure::Locked => CloudError::new(code::LOCKED, "the lock is closed"),
        veydan_lock::BoxFailure::Undecryptable => {
            CloudError::new(code::CRYPTO, "no key of this device opens the value")
        }
        veydan_lock::BoxFailure::Store(m) => CloudError::new(code::STORAGE, m),
    }
}

fn no_lock() -> CloudError {
    CloudError::new(code::LOCKED, "the app has no lock in place")
}

impl<R: Runtime> LockBox for AppLockBox<R> {
    fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
        Box::pin(async move {
            let lock = self
                .app
                .try_state::<veydan_lock::Lock>()
                .ok_or_else(no_lock)?;
            let value = lock.secret_box(self.name).read(key).await;
            value.map_err(box_error)
        })
    }
    fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let lock = self
                .app
                .try_state::<veydan_lock::Lock>()
                .ok_or_else(no_lock)?;
            let done = lock.secret_box(self.name).put(key, value).await;
            done.map_err(|e| box_error(veydan_lock::BoxFailure::of(e)))
        })
    }
    fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let lock = self
                .app
                .try_state::<veydan_lock::Lock>()
                .ok_or_else(no_lock)?;
            let done = lock.secret_box(self.name).delete(key).await;
            done.map_err(|e| box_error(veydan_lock::BoxFailure::of(e)))
        })
    }
}

/// The box `name` of the lock the shell runs, for a module of `app`.
pub fn lock_box<R: Runtime>(app: &tauri::AppHandle<R>, name: &'static str) -> Arc<dyn LockBox> {
    Arc::new(AppLockBox {
        app: app.clone(),
        name,
    })
}

/// What the lock said to the secret of a dangerous action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockConfirm {
    /// No lock is set on the app: there is nothing to pass.
    NoLock,
    /// The secret is the lock's.
    Confirmed,
    /// A lock is set and the secret is not its own, or none was given.
    Wrong,
}

/// Checks `secret` against the lock of the app without changing anything
/// (veydan-lock's `Lock::verify`): the confirmation of a dangerous action,
/// such as deleting the account of Veydan Cloud (vcloud-plan.md 4.6).
///
/// While the wait after wrong secrets runs the secret is not looked at:
/// the answer is the error [`code::LOCK_WAIT`] with the seconds left, not
/// [`LockConfirm::Wrong`] — the secret may well be the right one.
pub async fn lock_confirm<R: Runtime>(
    app: &tauri::AppHandle<R>,
    secret: Option<&str>,
) -> Result<LockConfirm, CloudError> {
    let lock = app.try_state::<veydan_lock::Lock>().ok_or_else(no_lock)?;
    if !lock.status().await.enabled {
        return Ok(LockConfirm::NoLock);
    }
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return Ok(LockConfirm::Wrong);
    };
    match lock.verify(secret).await {
        Ok(()) => Ok(LockConfirm::Confirmed),
        Err(e) => verify_refused(e),
    }
}

/// What a refusal of `Lock::verify` is to [`lock_confirm`]: a database
/// that failed is `storage` (a failure of the device, not of the secret
/// given, and never `crypto`: row 151 of internal/pq-plan.md); a closed
/// lock is no lock to confirm; the wait after wrong secrets is the error
/// [`code::LOCK_WAIT`] with the seconds left (the secret was not looked
/// at); the rest is a wrong secret.
fn verify_refused(e: veydan_lock::Error) -> Result<LockConfirm, CloudError> {
    match e {
        veydan_lock::Error::VaultLocked => Ok(LockConfirm::NoLock),
        veydan_lock::Error::Db(m) => Err(CloudError::new(code::STORAGE, m)),
        veydan_lock::Error::Wait(seconds) => {
            Err(CloudError::new(code::LOCK_WAIT, seconds.to_string()))
        }
        _ => Ok(LockConfirm::Wrong),
    }
}

/// How a seam is kept in the state of the app: one per service type.
pub struct Seam<S: ?Sized>(Arc<S>);

/// Put `service` in place for the other modules. Called in the setup of
/// the module that owns it; false when one was in place already.
pub fn provide<S, R, M>(manager: &M, service: Arc<S>) -> bool
where
    S: ?Sized + Send + Sync + 'static,
    R: Runtime,
    M: Manager<R>,
{
    manager.manage(Seam(service))
}

/// The service of a seam, when the module that owns it is in the product.
pub fn seam<S, R, M>(manager: &M) -> Option<Arc<S>>
where
    S: ?Sized + Send + Sync + 'static,
    R: Runtime,
    M: Manager<R>,
{
    manager.try_state::<Seam<S>>().map(|held| held.0.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vault_note_that_does_not_say_bound_is_of_a_bound_device() {
        let note: VaultNote = serde_json::from_str(r#"{"vault":"v1","closed":false,"exposed":["passphrase_v1"]}"#).unwrap();
        assert!(note.bound);
        assert_eq!(note.moved_at, 0);
        let left: VaultNote = serde_json::from_str(r#"{"vault":"unknown","closed":false,"bound":false}"#).unwrap();
        assert!(!left.bound);
    }

    struct Fixed;

    impl Signer for Fixed {
        fn pubkey(&self) -> SeamFuture<'_, String> {
            Box::pin(async { Ok("ab".repeat(32)) })
        }
        fn nip98<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Option<[u8; 32]>,
        ) -> SeamFuture<'a, WireEvent> {
            Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "fixed")) })
        }
        fn nip44_encrypt<'a>(&'a self, _: &'a str, p: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
            Box::pin(async move { Ok(p.to_vec()) })
        }
        fn nip44_decrypt<'a>(
            &'a self,
            _: &'a str,
            c: &'a [u8],
        ) -> SeamFuture<'a, Zeroizing<Vec<u8>>> {
            Box::pin(async move { Ok(Zeroizing::new(c.to_vec())) })
        }
    }

    #[test]
    fn a_seam_is_taken_where_it_was_provided_and_once() {
        let app = tauri::test::mock_app();
        assert!(seam::<dyn Signer, _, _>(&app).is_none());
        assert!(provide::<dyn Signer, _, _>(&app, Arc::new(Fixed)));
        assert!(!provide::<dyn Signer, _, _>(&app, Arc::new(Fixed)));
        let signer = seam::<dyn Signer, _, _>(&app).expect("provided");
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        assert_eq!(
            rt.block_on(signer.pubkey()).expect("pubkey"),
            "ab".repeat(32)
        );
        // Another service type is another seam.
        assert!(seam::<dyn PeerNotes, _, _>(&app).is_none());
    }

    struct Plan(Result<Option<u64>, CloudError>);

    impl CloudPlan for Plan {
        fn media_retention_days(&self) -> SeamFuture<'_, Option<u64>> {
            let answer = self.0.clone();
            Box::pin(async move { answer })
        }
    }

    /// The days the chats and the channels go by: the free ones without
    /// the module or without an account, the account's own, and none known
    /// when the module could not say.
    #[test]
    fn the_retention_of_the_media_is_the_free_one_without_an_account() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let app = tauri::test::mock_app();
        assert_eq!(
            rt.block_on(media_retention_days(&app)),
            Some(FREE_MEDIA_RETENTION_DAYS),
            "no module"
        );
        assert!(provide::<dyn CloudPlan, _, _>(&app, Arc::new(Plan(Ok(Some(3))))));
        assert_eq!(rt.block_on(media_retention_days(&app)), Some(3));
        assert_eq!(
            retention_of(Some(Ok(None))),
            Some(FREE_MEDIA_RETENTION_DAYS),
            "no account"
        );
        assert_eq!(retention_of(Some(Ok(Some(0)))), Some(0), "no limit");
        assert_eq!(
            retention_of(Some(Err(CloudError::new(code::STORAGE, "x")))),
            None
        );
    }

    #[test]
    fn a_signer_without_the_clock_or_the_derivation_says_so() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let at =
            rt.block_on(Fixed.nip98_at("GET", "https://media.example.com/vault/v1/usage", None, 1));
        assert_eq!(
            at.err().map(|e| e.code).as_deref(),
            Some(code::NOT_SUPPORTED)
        );
        let derived = rt.block_on(Fixed.derive_secret(SYNC_VAULT_PASSPHRASE));
        assert_eq!(
            derived.err().map(|e| e.code).as_deref(),
            Some(code::NOT_SUPPORTED)
        );
        assert_eq!(DERIVE_LABELS, ["sync-vault-passphrase/1"]);
        assert_eq!(DERIVE_SALT, "veydan-cloud");
        let host: StorageHost = serde_json::from_value(serde_json::json!({
            "url": "https://media-eu.example.com/vault", "regions": ["*"], "priority": 0,
        }))
        .expect("host");
        assert_eq!(host.priority, 0);
    }

    /// What every signer signs for, and that a statement of a set of
    /// shares is of it and is no request of ours: a name that is no
    /// server, a method no request has.
    #[test]
    fn a_signer_signs_a_word_of_letters_for_an_http_address_and_a_statement_is_such() {
        let long = format!("https://a.example.com/{}", "a".repeat(NIP98_MAX_URL));
        for (method, url) in [
            ("", "https://a.example.com/"),
            ("GE T", "https://a.example.com/"),
            ("GET1", "https://a.example.com/"),
            ("GET", "ftp://a.example.com/"),
            ("GET", "veydan-recovery-set:1"),
            ("GET", "https://a.example.com/ b"),
            ("GET", "https://a.example.com/\u{7}"),
            ("GET", long.as_str()),
        ] {
            let refused = nip98_signs(method, url).err().map(|e| e.code);
            assert_eq!(refused.as_deref(), Some(code::BAD_REQUEST), "{method} {url}");
        }
        for (method, url) in [("GET", "https://a.example.com/x?y=1"), ("put", "http://127.0.0.1:8080/")] {
            assert!(nip98_signs(method, url).is_ok(), "{method} {url}");
        }
        assert!(nip98_signs(RECOVERY_SET_METHOD, RECOVERY_SET_URL).is_ok());
        let host = RECOVERY_SET_URL.strip_prefix("https://").and_then(|rest| rest.split('/').next());
        assert!(host.is_some_and(|host| host.ends_with(".invalid")));
        assert!(!["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH", "OPTIONS"].contains(&RECOVERY_SET_METHOD));
    }

    /// The form of the event of a statement: each of its three tags once,
    /// other tags not read.
    #[test]
    fn the_form_of_a_statement_is_its_kind_and_its_three_tags_once() {
        let payload = "ab".repeat(32);
        let tags = |list: &[[&str; 2]]| list.iter().map(|t| t.iter().map(|v| v.to_string()).collect()).collect();
        let event = |kind: u16, content: &str, tags: Vec<Vec<String>>| WireEvent {
            id: String::new(),
            pubkey: String::new(),
            created_at: 1,
            kind,
            tags,
            content: content.into(),
            sig: String::new(),
        };
        let good = [["u", RECOVERY_SET_URL], ["method", RECOVERY_SET_METHOD], ["salt", "5a17"], ["payload", payload.as_str()]];
        assert_eq!(recovery_set_form(&event(NIP98_KIND, "", tags(&good)), &payload), Ok(()));
        assert!(recovery_set_form(&event(1, "", tags(&good)), &payload).is_err());
        assert!(recovery_set_form(&event(NIP98_KIND, "x", tags(&good)), &payload).is_err());
        assert_eq!(
            recovery_set_form(&event(NIP98_KIND, "", tags(&good)), &"cd".repeat(32)),
            Err("the event is over another text")
        );
        for bad in [
            vec![["u", "https://cloud.example.com/cloud/v1/recovery/config"], good[1], good[3]],
            vec![good[0], ["method", "PUT"], good[3]],
            vec![good[0], good[1]],
            vec![good[0], good[0], good[1], good[3]],
            vec![good[0], good[1], good[1], good[3]],
            vec![good[0], good[1], good[3], good[3]],
        ] {
            assert!(recovery_set_form(&event(NIP98_KIND, "", tags(&bad)), &payload).is_err(), "{bad:?}");
        }
        let mut long = tags(&good);
        long[0].push("more".into());
        assert!(recovery_set_form(&event(NIP98_KIND, "", long), &payload).is_err());
    }

    #[test]
    fn the_error_names_its_code_and_the_request() {
        let mut e = CloudError::new(code::NO_HOST, "nothing answered");
        assert!(e.is(code::NO_HOST) && !e.is(code::TRANSPORT));
        assert_eq!(e.to_string(), "no_host: nothing answered");
        e.request_id = Some("9c".into());
        assert_eq!(e.to_string(), "no_host: nothing answered (request 9c)");
        let json = serde_json::to_value(&e).expect("json");
        assert_eq!(json["code"], "no_host");
    }

    #[test]
    fn a_temporary_key_is_not_printed() {
        let t = TempKey::new(Zeroizing::new([7; 32]));
        assert_eq!(format!("{t:?}"), "TempKey(..)");
        assert_eq!(t.secret_bytes(), &[7; 32]);
        let (a, b) = (
            TempKey::generate().expect("key"),
            TempKey::generate().expect("key"),
        );
        assert_ne!(a.secret_bytes(), b.secret_bytes());
        assert_ne!(a.secret_bytes(), &[0; 32]);
    }

    #[test]
    fn a_note_and_a_card_print_the_names_of_their_fields_never_the_values() {
        let mut fields = Map::new();
        fields.insert("share".into(), Value::String("U0VDUkVUU0hBUkU=".into()));
        fields.insert("request_id".into(), Value::String("9c".into()));
        let note = Note::new("recovery.answer", fields.clone());
        let printed = format!("{note:?}");
        assert!(
            printed.contains("recovery.answer") && printed.contains("\"share\""),
            "{printed}"
        );
        assert!(
            !printed.contains("U0VDUkVUU0hBUkU=") && !printed.contains("\"9c\""),
            "{printed}"
        );
        let card = Card {
            id: "e1".into(),
            t: "plan.expiring".into(),
            fields,
            at: 1,
        };
        let printed = format!("{card:?}");
        assert!(
            printed.contains("plan.expiring") && !printed.contains("U0VDUkVUU0hBUkU="),
            "{printed}"
        );
    }

    #[test]
    fn a_wire_event_reads_the_json_of_nip01() {
        let json = serde_json::json!({
            "id": "00".repeat(32), "pubkey": "11".repeat(32), "created_at": 1791012345u64,
            "kind": 27235, "tags": [["u", "https://eu-1-media.example.com/cloud/v1/account"], ["method", "GET"]],
            "content": "", "sig": "22".repeat(64),
        });
        let event: WireEvent = serde_json::from_value(json.clone()).expect("event");
        assert_eq!(event.kind, 27235);
        assert_eq!(serde_json::to_value(&event).expect("json"), json);
    }

    #[test]
    fn a_response_finds_its_header_in_any_case_and_the_reach_names_the_servers() {
        let answer = HttpResponse {
            status: 429,
            headers: vec![("retry-after".into(), "30".into())],
            body: Vec::new(),
        };
        assert_eq!(answer.header("Retry-After"), Some("30"));
        assert_eq!(answer.header("x-request-id"), None);
        let reach = CloudReach::Veydan {
            hosts: vec!["https://eu-1-media.example.com".into()],
        };
        let json = serde_json::to_value(&reach).expect("json");
        assert_eq!(json["servers"], "veydan");
        assert_eq!(json["hosts"][0], "https://eu-1-media.example.com");
        let own = serde_json::to_value(CloudReach::Own).expect("json");
        assert_eq!(own, serde_json::json!({ "servers": "own" }));
    }

    /// Review round 11, 4.3: the box of the lock through the seam says
    /// `crypto` only of a value no key of this device opens, and `storage`
    /// of one that may be under a replaced key still waiting for its PIN.
    #[tokio::test]
    async fn a_box_of_the_lock_tells_an_unreadable_value_from_one_under_a_waiting_key() {
        let open = |dir: &tempfile::TempDir| {
            let path = dir.path().join(veydan_core::db::DB_FILE);
            async move {
                veydan_core::db::open(&path, &[veydan_core::SCHEMA, crate::lock::SCHEMA])
                    .await
                    .expect("db")
            }
        };

        // No key waits: a value nothing opens is crypto.
        let dir = tempfile::tempdir().expect("dir");
        let db = open(&dir).await;
        let lock = veydan_lock::Lock::with_key_users(db.clone(), Vec::new());
        lock.open_default().await.expect("open");
        lock.ensure_key().await.expect("key");
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('cloud', 'bad', 'not a ciphertext')")
            .execute(&db)
            .await
            .expect("insert");
        let app = tauri::test::mock_app();
        app.manage(lock);
        assert_eq!(
            lock_box(app.handle(), "cloud").get("bad").await.map_err(|e| e.code),
            Err(code::CRYPTO.to_string())
        );

        // A key behind a PIN gave way to a synced row; the app starts again
        // and the key waits: what may be under it is storage.
        let dir = tempfile::tempdir().expect("dir");
        let db = open(&dir).await;
        let theirs_dir = tempfile::tempdir().expect("dir");
        let theirs = veydan_lock::Lock::new(open(&theirs_dir).await);
        theirs.open_default().await.expect("open");
        let (_, theirs_id) = theirs.ensure_key().await.expect("key");
        let before = veydan_lock::Lock::with_key_users(db.clone(), Vec::new());
        before.open_default().await.expect("open");
        before.ensure_key().await.expect("key");
        before
            .set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .expect("set");
        before.secret_box("cloud").put("kept", b"x").await.expect("put");
        before.keep_replaced_key(Some(&theirs_id)).await.expect("keep");
        let mut conn = db.acquire().await.expect("conn");
        sqlx::query("ATTACH DATABASE ? AS b")
            .bind(theirs_dir.path().join(veydan_core::db::DB_FILE).display().to_string())
            .execute(&mut *conn)
            .await
            .expect("attach");
        for step in [
            "DELETE FROM main.password_vault",
            "INSERT INTO main.password_vault SELECT * FROM b.password_vault",
            "DETACH DATABASE b",
        ] {
            sqlx::query(step).execute(&mut *conn).await.expect(step);
        }
        drop(conn);
        let restarted = veydan_lock::Lock::with_key_users(db.clone(), Vec::new());
        restarted.open_default().await.expect("open");
        assert_eq!(restarted.closed_keys().await.expect("closed"), 1);
        let app = tauri::test::mock_app();
        app.manage(restarted);
        assert_eq!(
            lock_box(app.handle(), "cloud").get("kept").await.map_err(|e| e.code),
            Err(code::STORAGE.to_string())
        );
    }

    /// A page is told «conflict» for a brought secret that yields: it has
    /// no other sentence, and every other word goes as it is.
    #[test]
    fn a_brought_secret_that_yields_is_a_conflict_to_a_page() {
        assert_eq!(pq_code::for_page(pq_code::YIELDS), pq_code::CONFLICT);
        for word in [pq_code::STALE, pq_code::CONFLICT, pq_code::UNSEALED, "storage"] {
            assert_eq!(pq_code::for_page(word), word);
        }
    }

    /// The database of the lock that fails a confirmation is `storage`,
    /// never `crypto` (row 151 of internal/pq-plan.md).
    #[test]
    fn a_database_that_fails_a_confirmation_is_storage_not_crypto() {
        let e =
            verify_refused(veydan_lock::Error::Db("database is locked".into())).map_err(|e| e.code);
        assert_eq!(e, Err(code::STORAGE.to_string()));
        assert!(matches!(
            verify_refused(veydan_lock::Error::VaultLocked),
            Ok(LockConfirm::NoLock)
        ));
        assert!(matches!(
            verify_refused(veydan_lock::Error::other(veydan_lock::ERR_WRONG)),
            Ok(LockConfirm::Wrong)
        ));
    }

    /// A box of the lock through the seam: closed before the lock is in
    /// place, a round trip once it is, and the secret of a dangerous action
    /// checked against the lock without opening or closing anything.
    #[tokio::test]
    async fn a_box_of_the_lock_and_its_confirmation_go_through_the_shell() {
        let dir = tempfile::tempdir().expect("dir");
        let db = veydan_core::db::open(
            &dir.path().join(veydan_core::db::DB_FILE),
            &[veydan_core::SCHEMA, crate::lock::SCHEMA],
        )
        .await
        .expect("db");
        let app = tauri::test::mock_app();
        let boxed = lock_box(app.handle(), "cloud");
        assert_eq!(
            boxed.get("account").await.map_err(|e| e.code),
            Err(code::LOCKED.to_string())
        );
        assert_eq!(
            lock_confirm(app.handle(), Some("x"))
                .await
                .map_err(|e| e.code),
            Err(code::LOCKED.to_string())
        );

        // The clock of the limit of wrong secrets stands still: nothing waits.
        let lock = veydan_lock::Lock::with_key_users(db.clone(), Vec::new())
            .with_clock(std::sync::Arc::new(|| 1_000));
        lock.open_default().await.expect("open");
        app.manage(lock);
        boxed
            .put("account", b"{\"plan\":\"free\"}")
            .await
            .expect("put");
        let kept = boxed.get("account").await.expect("get").expect("kept");
        assert_eq!(kept.as_slice(), b"{\"plan\":\"free\"}");
        assert_eq!(
            lock_box(app.handle(), "other").get("account").await.ok(),
            Some(None)
        );
        assert_eq!(
            lock_confirm(app.handle(), None).await.ok(),
            Some(LockConfirm::NoLock)
        );

        let lock = app.state::<veydan_lock::Lock>();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .expect("set");
        assert_eq!(
            lock_confirm(app.handle(), Some("4821")).await.ok(),
            Some(LockConfirm::Confirmed)
        );
        assert_eq!(
            lock_confirm(app.handle(), Some("0000")).await.ok(),
            Some(LockConfirm::Wrong)
        );
        assert_eq!(
            lock_confirm(app.handle(), None).await.ok(),
            Some(LockConfirm::Wrong)
        );
        // Nothing was closed by the checks.
        assert!(!lock.is_locked().await);

        // After the third wrong secret in a row the next one is not looked
        // at, and that is not called a wrong secret (the right one is given).
        for _ in 0..2 {
            assert_eq!(
                lock_confirm(app.handle(), Some("0000")).await.ok(),
                Some(LockConfirm::Wrong)
            );
        }
        let wait = lock_confirm(app.handle(), Some("4821"))
            .await
            .expect_err("the wait");
        assert_eq!(
            (wait.code.as_str(), wait.message.as_str()),
            (code::LOCK_WAIT, "1")
        );
        boxed.delete("account").await.expect("delete");
        assert_eq!(boxed.get("account").await.ok(), Some(None));
        db.close().await;
    }
}
