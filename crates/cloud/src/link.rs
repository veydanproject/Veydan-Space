// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Linking a device (internal/cloud-recovery.md §6, internal/vcloud-plan.md
//! 5.3, internal/messenger-wire.md §3): the nsec goes from the old device A
//! to the new device B over the relays of the project alone, in two wraps;
//! and, by the same road, the post-quantum secret of the account to a
//! device that has the account already («подтвердить это устройство»).
//!
//! - B ([`Linker::start`]): a temporary key T, a one-time ML-KEM-768 key
//!   beside it and a code of 8 words; the QR carries
//!   `veydan://link/<T.pub>/<words>`; T.pub goes on the relays as kind
//!   30078 under `d = sha256(code)`, its content the one-time key and what
//!   B waits for (`account` or `confirm`); B listens as T for ten minutes.
//! - A ([`Linker::resolve`], [`Linker::approve`]): the QR or the words give
//!   T.pub, and the event of the code is read in both cases: it says
//!   whether B reads version 2 and to which key the note is sealed. Both
//!   screens show the 4 words of T's fingerprint; after the secret of the
//!   lock the payload goes inside `XChaCha20-Poly1305(Argon2id(code,
//!   sha256(T.pub)[..16]))` (crates/recovery) and outside in a gift wrap
//!   to T (the messenger's `device.link`, expiring in ten minutes): hybrid,
//!   to T and to the one-time key, when the event names one; NIP-44 to an
//!   app from before it. Once B says `device.link.done`, or after ten
//!   minutes, the wrap is deleted.
//! - B ([`Linker::receive`]): the inner wrap opens with the code; an
//!   account's npub is its nsec's and the sealer's, a confirmation's is
//!   this device's own and so is its sealer; the identity is imported (or
//!   only the secret taken), my devices hear `device.link.done`, the code
//!   is deleted, T and the one-time key are wiped.
//!
//! Which blob goes (decision D16 of internal/pq-plan.md):
//!
//! | B's code event | A holds the secret | blob | outer wrap | B after it |
//! |---|---|---|---|---|
//! | names a key, `account` | yes | v2 `account` with the secret | hybrid | has the secret |
//! | names a key, `account` | no, or A is to be confirmed | v1 | hybrid | as A: none, or to be confirmed |
//! | empty (an old app) | yes or no | v1 | NIP-44 | to be confirmed when the account has a secret |
//! | names a key, `confirm` | yes | v2 `confirm` | hybrid | has the secret |
//! | names a key, `confirm` | no / to be confirmed | nothing is sent (`pq_off` / `pq_needs_confirm`) | | |
//! | not read by this build | | nothing is sent (`link_update_needed`) | | |
//! | names a key whose proof is not of the code | | nothing is sent (`link_code_forged`) | | |
//! | not found | | nothing is sent (`link_not_found`, `no_relay`) | | |
//!
//! The one-time key is bound to the code, not to the fingerprint alone:
//! the event that shows it is signed by T (the messenger checks the
//! signature where it picks the event,
//! `messenger_runtime::tempkey::pick_link_code`, and after a scanned link
//! takes only the event of the T the link names), and its content carries
//! a proof over T, the key and the purpose under a key that only the
//! eight words give (`veydan_recovery::devicelink::offer_mac`). B writes
//! it ([`Linker::start`]); A checks it before it keeps anything of the
//! event ([`Linker::resolve`], `link_code_forged`), after typed words and
//! after a QR alike. Without it the key would be as good as the 44 bits of
//! the fingerprint a person compares by eye: somebody who watches the
//! relay could grind a T′ with the same four words inside the ten
//! minutes, publish a later event with a post-quantum key of his own, and
//! be sent a blob with the layer of the code alone over it. A note sealed
//! to another post-quantum key than B's own does not open on B at all (the
//! messenger's listener holds that one key), and a secret that came in a
//! wrap not sealed to it is not taken. On A the secret never leaves in a
//! NIP-44 wrap: [`Linker::send_blob`], the one place a note of a link is
//! built, refuses a blob that carries it without a one-time key.
//!
//! The module never goes to the relays: the messenger does, through
//! `PeerNotes` and `DeviceLink`, and it owns the post-quantum secret
//! ([`PqAccount`]): the module only carries it. The vault of the account
//! ([`VaultEntry`]): A sends the vault it is bound to along with the nsec —
//! its id, its key and where it lives, with the access to a storage of the
//! user's own — and B enters it in the order of §7 before the identity is
//! imported (storage set up as on A, vault joined, lock opened). A device
//! bound to no vault sends none, and a storage B cannot reach (a folder of
//! another computer, any folder on a phone) is `vault_unreachable`: the
//! person may go on without it, and the vault is joined from the settings
//! of sync.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Serialize;
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::mpsc;
use veydan_recovery::devicelink::{
    self, AccountLink, ConfirmLink, DeviceLinkError, LinkCode, LinkPayload, LinkV2, Opened, LINK_URI_PREFIX,
};
use veydan_recovery::{kdf, rk, KdfParams, PqSecret, SyncKeys};
use veydan_shell::seams::{
    code, pq_code, CloudError, DeviceLink, LinkOffer, Note, PeerNotes, PqAccount, PqAdopted, PqCarried, PqHeld,
    SeamFuture, TempKey,
};
use zeroize::Zeroizing;

use crate::restore::Vault;

/// How long a code, T and the wrap with the nsec live (§6).
pub use veydan_shell::seams::LINK_TTL_SECS;
/// What a device that shows a code waits for: the account, or the
/// post-quantum secret of the account it has.
pub use veydan_shell::seams::LinkPurpose;
/// The type of the note with the nsec, to T.
pub const T_DEVICE_LINK: &str = "device.link";
/// The type of the note of my own devices that ends a link.
pub const T_DEVICE_LINK_DONE: &str = "device.link.done";

/// The words of the errors of a link, beside those of the seams.
pub mod link_code {
    /// No link is under way on this device, or not this side of one.
    pub const LINK_STATE: &str = "link_state";
    /// The ten minutes are over: «Код устарел».
    pub const LINK_EXPIRED: &str = "link_expired";
    /// No live code under these words on the relays.
    pub const LINK_NOT_FOUND: &str = "link_not_found";
    /// What was typed or scanned is not 8 words of the list nor a link.
    pub const LINK_CODE: &str = "link_code";
    /// The other device shows a code this version of the app does not
    /// read: the app is to be updated. Nothing was sent.
    pub const LINK_UPDATE_NEEDED: &str = "link_update_needed";
    /// What came is not what this device waits for: an account to a device
    /// that asked to be confirmed, or the other way round.
    pub const LINK_KIND: &str = "link_kind";
    /// What came is of another account than this device's, or was sealed
    /// by another account than the one it names.
    pub const LINK_OTHER_ACCOUNT: &str = "link_other_account";
    /// The event of the code names a one-time key whose proof is not of
    /// these words: it was not written by the device that shows them (a
    /// later event of somebody who watches the relay), or it was damaged.
    /// Nothing is kept and nothing can be sent; the other device starts
    /// anew, or its QR is scanned (then only its own event is read).
    pub const LINK_CODE_FORGED: &str = "link_code_forged";
}

/// The vault of sync of a device, for a link: what A sends of it and how
/// B enters it. Offered through the shell by the module's setup.
pub trait VaultEntry: Send + Sync {
    /// A: the vault this device is bound to and where it lives; `None`
    /// without a binding.
    fn keys(&self) -> SeamFuture<'_, Option<SyncKeys>>;
    /// A: whether the key of that vault may travel in a blob sealed by
    /// NIP-44 alone (cloud-recovery.md 14.5): no for a vault of Veydan
    /// Cloud that the passphrase of the nsec alone no longer opens — its
    /// key goes only under a one-time key of ML-KEM. Asked only when the
    /// account has a post-quantum secret.
    fn opens_by_nsec(&self) -> SeamFuture<'_, bool> {
        Box::pin(async { Ok(true) })
    }
    /// B: the order of cloud-recovery.md §7 before the identity is
    /// imported — the vault `sync` opened with its key where it lives
    /// (requests to Veydan Cloud signed by `nsec`, in memory), its key row
    /// adopted, the settings of sync set as on A, the lock opened with
    /// `password`. `vault_unreachable` when the storage is not within
    /// reach of this device.
    fn enter<'a>(
        &'a self,
        nsec: &'a Zeroizing<[u8; 32]>,
        sync: &'a SyncKeys,
        pq: Option<&'a PqCarried>,
        password: Option<&'a str>,
    ) -> SeamFuture<'a, ()>;
}

/// The clock of a link, unix seconds; a fake one in the tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn state_error(message: &str) -> CloudError {
    CloudError::new(link_code::LINK_STATE, message)
}

fn expired_error() -> CloudError {
    CloudError::new(link_code::LINK_EXPIRED, "the code is out of date")
}

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

fn code_error(e: DeviceLinkError) -> CloudError {
    let message = match e {
        DeviceLinkError::WordCount(n) => format!("a code is 8 words, not {n}"),
        DeviceLinkError::UnknownWord(i) => format!("word {} is not in the list", i + 1),
        other => other.to_string(),
    };
    CloudError::new(link_code::LINK_CODE, message)
}

fn fingerprint_of(t_pub: &[u8; 32]) -> Vec<String> {
    devicelink::fingerprint(t_pub)
        .iter()
        .map(|w| w.to_string())
        .collect()
}

/// What B shows: the QR, the words, the fingerprint, the end of the time.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkStart {
    /// T, 64 hex.
    pub t_pub: String,
    /// The 8 words of the code, in order.
    pub words: Vec<String>,
    /// `veydan://link/<T.pub>/<words joined by ->`: the content of the QR.
    pub uri: String,
    /// The QR code of `uri` as SVG.
    pub qr_svg: String,
    /// The 4 words of the fingerprint of T.
    pub fingerprint: Vec<String>,
    /// When the code and T end, unix seconds.
    pub expires_at: u64,
    /// What this device waits for.
    pub purpose: LinkPurpose,
}

/// Where the link of B is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    /// No link on this device.
    Idle,
    /// T listens; nothing came yet.
    Waiting,
    /// What the device waits for came and opened: it can be taken.
    Received,
    /// Ten minutes passed with nothing, or what came was not taken within
    /// ten minutes: «Код устарел».
    Expired,
}

/// What became of what A sent (QA 2026-12-10, D8): B says
/// `device.link.done` once it took it; the ten minutes of the wrap may
/// pass without that word — a device closed in the middle of the link —
/// and then A does not say the other device is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SentState {
    /// Sent; the other device has not said it took it yet.
    Waiting,
    /// The other device said `device.link.done`.
    Taken,
    /// The wrap ended without that word.
    Unanswered,
}

/// The answer of `cloud_link_poll`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkPoll {
    /// Where the link is.
    pub state: LinkState,
    /// When it ends, while there is one: the end of the code while the
    /// device waits, and once something came, the end of the time it may
    /// be taken in (ten minutes from when it came).
    pub expires_at: Option<u64>,
    /// The key that came, 64 hex, once [`LinkState::Received`].
    pub npub: Option<String>,
    /// What this device waits for, while there is a link.
    pub purpose: Option<LinkPurpose>,
    /// Whether what came carries the post-quantum secret of the account.
    pub carries_pq: bool,
    /// Why the last thing that came and opened with the code was not
    /// taken (`link_kind`, `link_other_account`, `pq_unsealed`): the
    /// device goes on waiting, the page may say what the other one sent.
    pub refused: Option<String>,
    /// A: what became of the last thing this device sent to another one,
    /// since it was sent; none before (and after a new code was found).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent: Option<SentState>,
}

/// What A found behind the QR or the words.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkTarget {
    /// T, 64 hex.
    pub t_pub: String,
    /// The 4 words of the fingerprint of T, to compare with the new device.
    pub fingerprint: Vec<String>,
    /// Until when the nsec may go, unix seconds.
    pub expires_at: u64,
    /// What the other device waits for: the account, or to be confirmed.
    pub purpose: LinkPurpose,
    /// The other device showed a one-time post-quantum key: what goes to
    /// it goes in a hybrid wrap. `false`: an app from before it, which
    /// gets the account without its post-quantum secret.
    pub sealed: bool,
}

/// A sent what the other device waits for to T.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkSent {
    /// T, 64 hex.
    pub t_pub: String,
    /// When the wrap expires on the relays, unix seconds.
    pub expires_at: u64,
    /// What went: the account, or the confirmation.
    pub purpose: LinkPurpose,
    /// The post-quantum secret of the account went with it.
    pub pq_sent: bool,
    /// The note went in a hybrid wrap.
    pub sealed: bool,
    /// The account has a post-quantum secret that did not go (the other
    /// device runs an app from before it, or this device is itself to be
    /// confirmed): the new device will have to be confirmed.
    pub needs_confirm: bool,
}

/// B took what came.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkDone {
    /// The key of the identity now on this device, 64 hex.
    pub npub: String,
    /// Whether my other devices were told (`device.link.done`); without it
    /// A deletes its wrap after ten minutes.
    pub done_sent: bool,
    /// Whether B entered the vault A sent along, by the order of §7.
    pub vault_joined: bool,
    /// The post-quantum secret of the account came and is this device's.
    pub pq_installed: bool,
    /// Why a secret that came was not taken (`pq_generation_stale`,
    /// `pq_generation_conflict`, `pq_unsealed`, or the word of a failure
    /// of the device): the account is in place and the device is to be
    /// confirmed.
    pub pq_refused: Option<String>,
    /// The device is left to be confirmed: the account has a secret, under
    /// this generation of its record, and this device does not hold it
    /// (nothing came, or what came was refused). The link is done and the
    /// protection is not: the page says «confirm this device».
    pub unconfirmed: Option<u32>,
    /// Nothing came and the relays did not answer whether the account has
    /// a record (`unconfirmed_unknown`): the page does not say «no
    /// protection» (seventh review, S17).
    pub unconfirmed_unknown: bool,
}

/// What goes from A to T.
enum Blob {
    /// The account as every version of the app reads it.
    V1(LinkPayload),
    /// The account with the secret, or the secret alone.
    V2(LinkV2),
}

impl Blob {
    /// Whether the post-quantum secret of the account is inside.
    fn carries_pq(&self) -> bool {
        match self {
            Blob::V1(_) => false,
            Blob::V2(LinkV2::Account(account)) => account.pq.is_some(),
            Blob::V2(LinkV2::Confirm(_)) => true,
        }
    }
}

/// What came to B and opened.
#[derive(Clone)]
enum Received {
    /// The account, as version 1 carries it, and the secret beside it.
    Account {
        payload: Box<LinkPayload>,
        pq: Option<PqSecret>,
        /// The secret came and is not taken, by this word.
        pq_refused: Option<&'static str>,
    },
    /// The secret of the account this device has.
    Confirm { npub: [u8; 32], pq: PqSecret },
}

impl Received {
    fn npub(&self) -> &[u8; 32] {
        match self {
            Received::Account { payload, .. } => &payload.npub,
            Received::Confirm { npub, .. } => npub,
        }
    }

    fn carries_pq(&self) -> bool {
        match self {
            Received::Account { pq, .. } => pq.is_some(),
            Received::Confirm { .. } => true,
        }
    }
}

/// The side of B while a link is under way.
struct NewSide {
    /// Which start this is: a listener of an earlier one changes nothing.
    round: u64,
    t: TempKey,
    t_pub: [u8; 32],
    code_event: Option<String>,
    /// The end of the code; once something came ([`Self::received`]), the
    /// end of the time it is kept for: what came opened is the nsec, the
    /// secret and the key of the vault in memory, and it has a term as
    /// the code had.
    expires_at: u64,
    purpose: LinkPurpose,
    received: Option<Received>,
    refused: Option<&'static str>,
}

/// The side of A once it found T.
struct OldSide {
    code: LinkCode,
    t_pub: [u8; 32],
    expires_at: u64,
    /// What the event of the code offers: never `Unreadable` here.
    offer: LinkOffer,
    sent: bool,
}

fn carried(pq: &PqSecret) -> PqCarried {
    PqCarried { generation: pq.generation(), secret: Zeroizing::new(*pq.secret()) }
}

/// The links of this device, kept by the module between the commands.
#[derive(Default)]
pub struct Sessions {
    new_side: Mutex<Option<NewSide>>,
    old_side: Mutex<Option<OldSide>>,
    rounds: Mutex<u64>,
    /// The end of the last link of B that expired, with nothing or with
    /// what came not taken in time: its T and what came are wiped already,
    /// `poll` says `expired` until a new start. Locked after `new_side`
    /// when both are.
    expired: Mutex<Option<u64>>,
    /// A: T of the last thing sent and what became of it ([`SentState`]).
    sent: Mutex<Option<(String, SentState)>>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A link of this device over the messenger's seams.
#[derive(Clone)]
pub struct Linker {
    notes: Arc<dyn PeerNotes>,
    link: Arc<dyn DeviceLink>,
    entry: Option<Arc<dyn VaultEntry>>,
    /// The post-quantum secret of the account, the messenger's; without
    /// it (a product whose messenger has none) every link is as of old.
    pq: Option<Arc<dyn PqAccount>>,
    sessions: Arc<Sessions>,
    params: KdfParams,
    clock: Clock,
}

impl Linker {
    /// A linker with the production parameters of Argon2id and the clock of
    /// the system.
    pub fn new(
        notes: Arc<dyn PeerNotes>,
        link: Arc<dyn DeviceLink>,
        entry: Option<Arc<dyn VaultEntry>>,
        sessions: Arc<Sessions>,
    ) -> Self {
        Self {
            notes,
            link,
            entry,
            pq: None,
            sessions,
            params: KdfParams::production(),
            clock: Arc::new(system_now),
        }
    }

    /// With the seam of the post-quantum secret of the account.
    pub fn with_pq(mut self, pq: Option<Arc<dyn PqAccount>>) -> Self {
        self.pq = pq;
        self
    }

    /// The same with other parameters and another clock: the tests.
    pub fn with(mut self, params: KdfParams, clock: Clock) -> Self {
        self.params = params;
        self.clock = clock;
        self
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    // ── B: the new device ───────────────────────────────────────────────

    /// A new T, its one-time key and a code (an earlier link of B ends), T
    /// listening, the code on the relays. With no relay nothing is
    /// published and nothing kept. `Confirm` needs an account on this
    /// device (`no_identity`) and a messenger that keeps the secret
    /// (`not_supported`).
    pub async fn start(&self, purpose: LinkPurpose) -> Result<LinkStart, CloudError> {
        self.cancel_new().await;
        let own = match purpose {
            LinkPurpose::Account => None,
            LinkPurpose::Confirm => {
                let pq = self.pq.as_ref().ok_or_else(|| {
                    CloudError::new(code::NOT_SUPPORTED, "the messenger keeps no post-quantum secret in this product")
                })?;
                let account = pq.account().await?;
                Some(unhex32(&account).ok_or_else(|| crypto("the account is not a key"))?)
            }
        };
        let t = TempKey::generate_with_kem()?;
        let t_pub =
            rk::npub_of(t.secret_bytes()).ok_or_else(|| crypto("T is not a key of secp256k1"))?;
        let code = LinkCode::generate().map_err(crypto)?;
        let expires_at = self.now() + LINK_TTL_SECS;
        let uri = devicelink::link_uri(&t_pub, &code);
        let qr_svg = self.link.qr_svg(&uri).await?;
        // The proof that the one-time key is of the device that shows
        // these words: before anything is listened for or published.
        let mac = match self.link.one_time_key(&t) {
            Some(kem) => Some(self.offer_mac(&code, &t_pub, &kem, purpose).await?),
            None => None,
        };
        let heard = self.notes.listen_as(t.again()).await?;
        // A reads the event of the code in every case (it names the
        // one-time key): published only once T listens.
        let code_event = self
            .link
            .publish_code(&t, &code.d_tag(), expires_at, purpose, mac.as_ref())
            .await?;
        let round = {
            let mut rounds = guard(&self.sessions.rounds);
            *rounds += 1;
            *rounds
        };
        *guard(&self.sessions.new_side) = Some(NewSide {
            round,
            t,
            t_pub,
            code_event: Some(code_event),
            expires_at,
            purpose,
            received: None,
            refused: None,
        });
        tokio::spawn(
            self.clone()
                .hear(round, heard, code.clone(), t_pub, expires_at, purpose, own),
        );
        Ok(LinkStart {
            t_pub: hex(&t_pub),
            words: code.words().iter().map(|w| w.to_string()).collect(),
            uri,
            qr_svg,
            fingerprint: fingerprint_of(&t_pub),
            expires_at,
            purpose,
        })
    }

    /// Whether a link that starts here with `purpose` confirms this device
    /// ([`CONFIRMING_KEY`], AL-1): `confirm`, and `account` on a device
    /// that has the account already. The page «Подтвердите это устройство»
    /// starts the link of the account, not the confirmation: the vault the
    /// other device is bound to comes with the secret (QA 2026-12-10, F16),
    /// and an app of 5.2.x that scans the code is answered (its version 1
    /// is taken and the device is left to be confirmed, where a
    /// confirmation would refuse it as `link_kind` and wait). So the device
    /// tells, not the page: a device without an account, or a product whose
    /// messenger keeps no secret, confirms nothing.
    pub async fn confirms_here(&self, purpose: LinkPurpose) -> bool {
        match (purpose, &self.pq) {
            (LinkPurpose::Confirm, _) => true,
            (LinkPurpose::Account, Some(pq)) => pq.account().await.is_ok(),
            (LinkPurpose::Account, None) => false,
        }
    }

    /// The proof of a code event ([`devicelink::offer_mac`]) over T, the
    /// one-time key `kem` (base64, as the event shows it) and `purpose`,
    /// under the key of the code: B writes it, A compares.
    async fn offer_mac(
        &self,
        code: &LinkCode,
        t_pub: &[u8; 32],
        kem: &str,
        purpose: LinkPurpose,
    ) -> Result<[u8; devicelink::OFFER_MAC_LEN], CloudError> {
        let key = B64.decode(kem).map_err(|_| crypto("the one-time key of the code is not base64"))?;
        let word = match purpose {
            LinkPurpose::Account => devicelink::KIND_ACCOUNT,
            LinkPurpose::Confirm => devicelink::KIND_CONFIRM,
        };
        let (code, t_pub, params) = (code.clone(), *t_pub, self.params);
        tokio::task::spawn_blocking(move || devicelink::offer_mac_with(&code, &t_pub, &key, word, &params))
            .await
            .map_err(crypto)?
            .map_err(crypto)
    }

    /// The notes that come to T until one opens and is what the device
    /// waits for, or the time is over. A blob that does not open with the
    /// code is dropped without a trace; one that opens and is not taken
    /// (another kind, another account, a sealer that is not its account)
    /// leaves its word for `poll` and the device goes on waiting. When
    /// the time is over with nothing, T is wiped and the code deleted at
    /// once. What came is kept for ten minutes from when it came and no
    /// longer: not taken by then ([`Self::receive`]), it is wiped with T
    /// in the same way.
    #[allow(clippy::too_many_arguments)]
    async fn hear(
        self,
        round: u64,
        mut heard: mpsc::Receiver<Note>,
        code: LinkCode,
        t_pub: [u8; 32],
        expires_at: u64,
        purpose: LinkPurpose,
        own: Option<[u8; 32]>,
    ) {
        let left = Duration::from_secs(expires_at.saturating_sub(self.now()));
        let deadline = tokio::time::Instant::now() + left;
        loop {
            let note = match tokio::time::timeout_at(deadline, heard.recv()).await {
                Ok(Some(note)) => note,
                Ok(None) => return,
                Err(_) => {
                    drop(heard);
                    self.expire(Some(round)).await;
                    return;
                }
            };
            let Some(opened) = self.open_note(&note, &code, &t_pub, purpose, own.as_ref()).await else {
                continue;
            };
            {
                let mut side = guard(&self.sessions.new_side);
                match (side.as_mut(), opened) {
                    (Some(s), Ok(received)) if s.round == round && self.now() < s.expires_at => {
                        s.received = Some(received);
                        s.refused = None;
                        // The term of what came: the link's own, anew.
                        s.expires_at = self.now() + LINK_TTL_SECS;
                    }
                    (Some(s), Err(word)) if s.round == round => {
                        s.refused = Some(word);
                        continue;
                    }
                    _ => return,
                }
            }
            // Nothing more is listened for. The account, the secret and
            // the key of the vault now lie opened in memory: when nobody
            // takes them in time they go, whether a page asks or not.
            drop(heard);
            tokio::time::sleep(Duration::from_secs(LINK_TTL_SECS)).await;
            self.expire(Some(round)).await;
            return;
        }
    }

    /// What a note to T is: nothing (`None`: not a link note, or it does
    /// not open with the code), what the device waits for, or the word of
    /// why it is not taken.
    async fn open_note(
        &self,
        note: &Note,
        code: &LinkCode,
        t_pub: &[u8; 32],
        purpose: LinkPurpose,
        own: Option<&[u8; 32]>,
    ) -> Option<Result<Received, &'static str>> {
        if note.t != T_DEVICE_LINK {
            return None;
        }
        let sealer = note.from.as_deref().and_then(unhex32)?;
        let blob = B64.decode(note.fields.get("blob")?.as_str()?).ok()?;
        let (code, t_pub, params) = (code.clone(), *t_pub, self.params);
        let opened = tokio::task::spawn_blocking(move || {
            devicelink::open_any_with(&code, &t_pub, &blob, &params)
        })
        .await
        .ok()?
        .ok()?;
        Some(match (purpose, opened) {
            // The account is its sealer's: nobody hands over another's.
            (LinkPurpose::Account, opened) if *opened.npub() != sealer => Err(link_code::LINK_OTHER_ACCOUNT),
            (LinkPurpose::Account, Opened::V1(payload)) => {
                Ok(Received::Account { payload: Box::new(payload), pq: None, pq_refused: None })
            }
            (LinkPurpose::Account, Opened::V2(LinkV2::Account(account))) => {
                // A secret is taken only from a wrap sealed to the
                // one-time key of this device; the account comes anyway.
                let unsealed = account.pq.is_some() && !note.hybrid;
                Ok(Received::Account {
                    payload: Box::new(account.to_v1()),
                    pq: account.pq.clone().filter(|_| !unsealed),
                    pq_refused: unsealed.then_some(pq_code::UNSEALED),
                })
            }
            (LinkPurpose::Account, Opened::V2(LinkV2::Confirm(_))) => Err(link_code::LINK_KIND),
            (LinkPurpose::Confirm, Opened::V2(LinkV2::Confirm(confirm))) => {
                // No nsec here to check the npub against: it must be this
                // device's own account, and so must the signer of the seal.
                if Some(&confirm.npub) != own || Some(&sealer) != own {
                    Err(link_code::LINK_OTHER_ACCOUNT)
                } else if !note.hybrid {
                    Err(pq_code::UNSEALED)
                } else {
                    Ok(Received::Confirm { npub: confirm.npub, pq: confirm.pq.clone() })
                }
            }
            (LinkPurpose::Confirm, _) => Err(link_code::LINK_KIND),
        })
    }

    /// Where the link of B is; a link whose ten minutes are over with
    /// nothing received, or whose ten minutes from the reception are over
    /// with nothing taken, ends here (T and what came wiped, the code
    /// deleted).
    pub async fn poll(&self) -> LinkPoll {
        self.expire(None).await;
        let sent = guard(&self.sessions.sent).as_ref().map(|(_, state)| *state);
        let side = guard(&self.sessions.new_side);
        match side.as_ref() {
            None => {
                let expired = *guard(&self.sessions.expired);
                LinkPoll {
                    state: if expired.is_some() {
                        LinkState::Expired
                    } else {
                        LinkState::Idle
                    },
                    expires_at: expired,
                    npub: None,
                    purpose: None,
                    carries_pq: false,
                    refused: None,
                    sent,
                }
            }
            Some(s) => match &s.received {
                Some(r) => LinkPoll {
                    state: LinkState::Received,
                    expires_at: Some(s.expires_at),
                    npub: Some(hex(r.npub())),
                    purpose: Some(s.purpose),
                    carries_pq: r.carries_pq(),
                    refused: None,
                    sent,
                },
                None => LinkPoll {
                    state: LinkState::Waiting,
                    expires_at: Some(s.expires_at),
                    npub: None,
                    purpose: Some(s.purpose),
                    carries_pq: false,
                    refused: s.refused.map(str::to_string),
                    sent,
                },
            },
        }
    }

    /// Ends the link of B whose time is over — with nothing received, or
    /// with what came not taken within its own term: T and what came are
    /// wiped at once (the side is dropped, and every secret in it wipes
    /// itself) and the code deleted as best it goes; `poll` says `expired`
    /// until a new start. `round` names the listener whose timer ran out
    /// (the one of the code, or the one of what came); without it the
    /// clock decides.
    async fn expire(&self, round: Option<u64>) {
        let side = {
            let mut slot = guard(&self.sessions.new_side);
            let due = slot.as_ref().is_some_and(|s| match round {
                Some(r) => r == s.round,
                None => self.now() >= s.expires_at,
            });
            if !due {
                return;
            }
            let side = slot.take();
            *guard(&self.sessions.expired) = side.as_ref().map(|s| s.expires_at);
            side
        };
        if let Some(side) = side {
            self.delete_code(side).await;
        }
    }

    /// What came, taken.
    ///
    /// The account: after the vault A sent along is entered
    /// ([`VaultEntry`]), or alone when A sent none or the person goes on
    /// without it ([`Vault::Skip`]); the post-quantum secret that came
    /// with it is taken by the messenger after the key and before the
    /// first session of this device, checked against the record of the
    /// account, and a secret that is refused leaves the account in place
    /// ([`LinkDone::pq_refused`]). A closed lock (`locked`), a wrong
    /// secret (`wrong_password`), a storage out of reach
    /// (`vault_unreachable`) and a device with a lock or a vault of its
    /// own (`not_clean`) keep the link for another try.
    ///
    /// The confirmation: the secret is taken by the messenger
    /// ([`PqAccount::adopt`]); one it refuses ends the link with its word
    /// (`pq_generation_stale`, `pq_generation_conflict`), since no second
    /// try of the same blob would end otherwise.
    ///
    /// Then my devices hear `device.link.done`, the code is deleted, T and
    /// the one-time key are wiped.
    ///
    /// What came is taken within ten minutes of when it came: after that
    /// it is wiped as an unanswered code is, and the answer is
    /// `link_expired` (the other device sends again to a new code).
    pub async fn receive(
        &self,
        password: Option<&str>,
        vault: Vault,
    ) -> Result<LinkDone, CloudError> {
        self.expire(None).await;
        let (received, t_pub, purpose) = {
            let side = guard(&self.sessions.new_side);
            let s = side.as_ref().ok_or_else(|| {
                if guard(&self.sessions.expired).is_some() {
                    expired_error()
                } else {
                    state_error("no link is under way on this device")
                }
            })?;
            let r = s
                .received
                .clone()
                .ok_or_else(|| state_error("nothing came from the other device yet"))?;
            (r, s.t_pub, s.purpose)
        };
        let t_hex = hex(&t_pub);
        let (npub, vault_joined, adopted, unsealed, unconfirmed, unconfirmed_unknown) = match received {
            Received::Account { payload, pq, pq_refused } => {
                let expected = hex(&payload.npub);
                let nsec = Zeroizing::new(payload.nsec);
                let vault_joined = match (&self.entry, &payload.sync, vault) {
                    (Some(entry), Some(sync), Vault::Join) => {
                        // The secret that came vouches for a vault made anew
                        // after the one sent (third review, D1).
                        let came = pq.as_ref().map(carried);
                        match entry.enter(&nsec, sync, came.as_ref(), password).await {
                            Ok(()) => true,
                            // A device that has an identity keeps its vault as it
                            // is; `take_over` says whether the identity is this one.
                            Err(e) if e.is(code::IDENTITY_EXISTS) => false,
                            // The storage of the account holds another vault
                            // than the one sent, or none: the account comes
                            // without it, as a restore does, and the device
                            // joins what the storage holds (§7).
                            Err(e) if e.is(crate::escrow::words::VAULT_ABSENT) => false,
                            Err(e) => return Err(e),
                        }
                    }
                    _ => false,
                };
                drop(payload);
                let taken = self.link.take_over(nsec, pq.as_ref().map(carried), password).await?;
                // The identity of the device may be a new one, and the
                // messenger says no word of a change on this road: the
                // watchers of the vault and of a re-creation are woken.
                crate::vault::signer_changed();
                if taken.pubkey != expected {
                    return Err(crypto("the identity taken over is not the one that came"));
                }
                (taken.pubkey, vault_joined, taken.pq, pq_refused, taken.unconfirmed, taken.unconfirmed_unknown)
            }
            Received::Confirm { npub, pq } => {
                let seam = self.pq.as_ref().ok_or_else(|| {
                    CloudError::new(code::NOT_SUPPORTED, "the messenger keeps no post-quantum secret in this product")
                })?;
                let adopted = seam.adopt_by(carried(&pq), veydan_shell::seams::PqRoad::Link).await?;
                // A refusal leaves the device as it was, to be confirmed:
                // under which generation of the record, for the page.
                let unconfirmed = match (&adopted, seam.held().await) {
                    (PqAdopted::Refused(_), Ok(PqHeld::Unconfirmed { record_generation })) => Some(record_generation),
                    _ => None,
                };
                (hex(&npub), false, Some(adopted), None, unconfirmed, false)
            }
        };
        let pq_installed = adopted == Some(PqAdopted::Installed);
        let pq_refused = match adopted {
            Some(PqAdopted::Refused(word)) => Some(pq_code::for_page(&word).to_string()),
            _ => unsealed.map(str::to_string),
        };
        // To the key of the account when this device took its secret (the
        // sender holds it); else in a NIP-44 wrap, which the sender reads
        // whatever it is: an app from before the hybrid wrap, a device to
        // be confirmed, or one whose secret was refused here.
        let done_sent = self.link.send_done(&t_hex, pq_installed).await.is_ok();
        // The side may have reached its term while this ran: what was
        // taken stays taken, and the purpose is the one read at the start.
        let side = guard(&self.sessions.new_side).take();
        let confirm = purpose == LinkPurpose::Confirm;
        if let Some(side) = side {
            self.delete_code(side).await;
        }
        if let (true, Some(word)) = (confirm, &pq_refused) {
            let record = unconfirmed.map_or(String::new(), |g| format!(" (the record of the account is at generation {g})"));
            return Err(CloudError::new(
                word,
                format!("the secret that came is not the one of the account{record}; nothing was changed"),
            ));
        }
        Ok(LinkDone {
            npub,
            done_sent,
            vault_joined,
            pq_installed,
            pq_refused,
            unconfirmed,
            unconfirmed_unknown,
        })
    }

    /// NIP-09 of the code of B, as best it goes; T is wiped with the side.
    async fn delete_code(&self, side: NewSide) {
        if let Some(id) = &side.code_event {
            // The expiration of the event is the cleaning when this fails.
            let _ = self.link.delete_code(&side.t, id).await;
        }
    }

    async fn cancel_new(&self) {
        let side = {
            let mut slot = guard(&self.sessions.new_side);
            *guard(&self.sessions.expired) = None;
            slot.take()
        };
        if let Some(side) = side {
            self.delete_code(side).await;
        }
    }

    // ── A: the old device ───────────────────────────────────────────────

    /// T behind a scanned link or 8 typed words, and the fingerprint to
    /// compare. The event of the code (kind 30078 under `d = sha256(code)`)
    /// is read in both cases: it gives T to the typed words, and to both
    /// what the other device waits for and its one-time post-quantum key.
    /// After a QR only the event of the T it named is taken. An event that
    /// names a one-time key must carry the proof of it under these words
    /// (`link_code_forged` otherwise: somebody else's event, later than
    /// the device's own). No event (`link_not_found`), no relay
    /// (`no_relay`), an event this build does not read
    /// (`link_update_needed`: a later version, or a key without a proof)
    /// and a forged one keep nothing: «try again», and nothing can be
    /// sent. The time to send ends with the code's own
    /// `expiration` on the relays when it is sooner than ten minutes from
    /// now.
    pub async fn resolve(&self, input: &str) -> Result<LinkTarget, CloudError> {
        let input = Zeroizing::new(input.trim().to_string());
        let n = LINK_URI_PREFIX.len();
        let (scanned, code) = match (input.get(..n), input.get(n..)) {
            (Some(head), Some(rest)) if head.eq_ignore_ascii_case(LINK_URI_PREFIX) => {
                // The scheme may come in any case; the rest is the parser's.
                let uri = Zeroizing::new(format!("{LINK_URI_PREFIX}{rest}"));
                let (t_pub, code) = devicelink::parse_link_uri(&uri).map_err(code_error)?;
                (Some(t_pub), code)
            }
            _ => (None, LinkCode::parse(&input).map_err(code_error)?),
        };
        *guard(&self.sessions.old_side) = None;
        *guard(&self.sessions.sent) = None;
        let not_found =
            || CloudError::new(link_code::LINK_NOT_FOUND, "no live code under these words");
        let found = self
            .link
            .find_code(&code.d_tag(), scanned.as_ref().map(|t| hex(t)).as_deref())
            .await?
            .ok_or_else(not_found)?;
        let t_pub = unhex32(&found.t_pub).filter(|t| scanned.is_none_or(|s| s == *t)).ok_or_else(not_found)?;
        let (purpose, sealed) = match &found.offer {
            LinkOffer::Old => (LinkPurpose::Account, false),
            LinkOffer::Key { kem, purpose, mac } => {
                // One rule for the typed words and for a QR: a key is
                // taken only with the proof that the device which shows
                // these words wrote it for this T. A key that does not
                // even read is as forged as one with another proof.
                let forged = || {
                    CloudError::new(
                        link_code::LINK_CODE_FORGED,
                        "the event of the code was not written by the device that shows these words",
                    )
                };
                let ours = self.offer_mac(&code, &t_pub, kem, *purpose).await.map_err(|_| forged())?;
                if !devicelink::offer_mac_matches(&ours, mac) {
                    return Err(forged());
                }
                (*purpose, true)
            }
            LinkOffer::Unreadable => {
                return Err(CloudError::new(
                    link_code::LINK_UPDATE_NEEDED,
                    "the other device shows a code of a newer version of the app",
                ))
            }
        };
        let now = self.now();
        let expires_at = found.expires_at.map_or(now + LINK_TTL_SECS, |end| end.min(now + LINK_TTL_SECS));
        if expires_at <= now {
            return Err(expired_error());
        }
        *guard(&self.sessions.old_side) = Some(OldSide {
            code,
            t_pub,
            expires_at,
            offer: found.offer,
            sent: false,
        });
        Ok(LinkTarget {
            t_pub: hex(&t_pub),
            fingerprint: fingerprint_of(&t_pub),
            expires_at,
            purpose,
            sealed,
        })
    }

    /// The fingerprints matched («Совпадает»): after the secret of the lock
    /// what the other device waits for goes to T in its two wraps (the
    /// table at the top of this file says which); the wrap is deleted once
    /// that device says it is in, or after ten minutes.
    ///
    /// A confirmation goes only from a device that holds the secret of the
    /// account by right: `pq_off` when the account has none, and
    /// `pq_needs_confirm` when this device is itself to be confirmed.
    pub async fn approve(&self, password: Option<&str>) -> Result<LinkSent, CloudError> {
        let (code, t_pub, expires_at, offer) = {
            let side = guard(&self.sessions.old_side);
            let s = side
                .as_ref()
                .ok_or_else(|| state_error("no other device was found yet"))?;
            if s.sent {
                return Err(state_error("the identity went to this device already"));
            }
            if self.now() >= s.expires_at {
                return Err(expired_error());
            }
            (s.code.clone(), s.t_pub, s.expires_at, s.offer.clone())
        };
        let (kem, purpose) = match &offer {
            // Its proof was checked when the event was found (`resolve`).
            LinkOffer::Key { kem, purpose, .. } => (Some(kem.clone()), *purpose),
            _ => (None, LinkPurpose::Account),
        };
        // The gate of the lock stands before the nsec and before the
        // post-quantum secret alike.
        let nsec = self.link.hand_over(password).await?;
        let npub =
            rk::npub_of(&nsec).ok_or_else(|| crypto("the identity is not a key of secp256k1"))?;
        let held = match &self.pq {
            Some(pq) => pq.held().await?,
            None => PqHeld::None,
        };
        let has_secret = !matches!(held, PqHeld::None);
        let secret = match held {
            PqHeld::Secret(c) => Some(
                PqSecret::new(c.generation, *c.secret).ok_or_else(|| crypto("a secret of generation 0"))?,
            ),
            PqHeld::None | PqHeld::Unconfirmed { .. } => None,
        };
        let created_at = self.now();
        let blob = match purpose {
            LinkPurpose::Confirm => {
                drop(nsec);
                let pq = match (secret, has_secret) {
                    (Some(pq), _) => pq,
                    (None, true) => {
                        return Err(CloudError::new(
                            pq_code::NEEDS_CONFIRM,
                            "this device is itself to be confirmed: it holds no secret to confirm another with",
                        ))
                    }
                    (None, false) => {
                        return Err(CloudError::new(pq_code::OFF, "the account has no post-quantum secret"))
                    }
                };
                Blob::V2(LinkV2::Confirm(ConfirmLink { npub, created_at, pq }))
            }
            LinkPurpose::Account => {
                // The secret goes only to a device that showed a one-time
                // key: version 2 for it, version 1 for everybody else.
                let pq = secret.filter(|_| kem.is_some());
                // The key of the vault goes with it. Without the secret
                // the blob is sealed by NIP-44 alone, and the key of a
                // vault under the passphrase v2 stays (14.5): the new
                // device joins by the identity and is led to be
                // confirmed. An account without a secret sends its vault
                // as before, nothing asked.
                let sync = match &self.entry {
                    Some(entry) if pq.is_some() || !has_secret || entry.opens_by_nsec().await? => {
                        entry.keys().await?
                    }
                    _ => None,
                };
                let account = AccountLink { npub, nsec: *nsec, created_at, sync, pq };
                drop(nsec);
                match account.pq.is_some() {
                    true => Blob::V2(LinkV2::Account(account)),
                    false => Blob::V1(account.to_v1()),
                }
            }
        };
        let pq_sent = blob.carries_pq();
        let to = hex(&t_pub);
        self.send_blob(blob, &code, &t_pub, kem.as_deref(), expires_at).await?;
        if let Some(s) = guard(&self.sessions.old_side).as_mut() {
            s.sent = true;
        }
        *guard(&self.sessions.sent) = Some((to.clone(), SentState::Waiting));
        let link = self.link.clone();
        let sessions = self.sessions.clone();
        let until = expires_at;
        let t_hex = to.clone();
        tokio::spawn(async move {
            // Done or not, the wrap with the nsec goes when it served.
            let taken = link.await_done(&t_hex, until).await.unwrap_or(false);
            let _ = link.withdraw(&t_hex).await;
            // The screen says the other device is in on its word alone (D8).
            if let Some((t, state)) = guard(&sessions.sent).as_mut() {
                if *t == t_hex {
                    *state = if taken { SentState::Taken } else { SentState::Unanswered };
                }
            }
        });
        Ok(LinkSent {
            t_pub: to,
            expires_at,
            purpose,
            pq_sent,
            sealed: kem.is_some(),
            needs_confirm: has_secret && !pq_sent,
        })
    }

    /// The one place a note of a link is built and sent: the blob sealed
    /// under the code and T (crates/recovery), in a wrap to T — hybrid, to
    /// T and to the one-time key `kem` its code event named, or NIP-44
    /// without one. A blob that carries the post-quantum secret of the
    /// account never leaves in a NIP-44 wrap (`pq_unsealed`), whoever the
    /// caller is: nothing is sealed and nothing sent.
    async fn send_blob(
        &self,
        blob: Blob,
        code: &LinkCode,
        t_pub: &[u8; 32],
        kem: Option<&str>,
        expires_at: u64,
    ) -> Result<(), CloudError> {
        if blob.carries_pq() && kem.is_none() {
            return Err(CloudError::new(
                pq_code::UNSEALED,
                "the post-quantum secret goes only in a wrap sealed to the one-time key of the other device",
            ));
        }
        let (code, t_pub, params) = (code.clone(), *t_pub, self.params);
        let sealed = tokio::task::spawn_blocking(move || match blob {
            Blob::V2(v2) => devicelink::seal_v2_with(&code, &t_pub, &v2, &params),
            Blob::V1(v1) => {
                let nonce = kdf::random_array()?;
                devicelink::seal_with(&code, &t_pub, &v1, &params, nonce)
            }
        })
        .await
        .map_err(crypto)?
        .map_err(crypto)?;
        let mut fields = Map::new();
        fields.insert("blob".into(), Value::String(B64.encode(&sealed)));
        let mut note = Note::new(T_DEVICE_LINK, fields);
        note.expires_at = Some(expires_at.min(self.now() + LINK_TTL_SECS));
        let to = hex(&t_pub);
        match kem {
            Some(kem) => self.notes.send_to_key_sealed(note, &to, kem).await,
            None => self.notes.send_to_key(note, &to).await,
        }
    }

    /// Ends the link of this device on either side: B deletes its code and
    /// wipes T, A forgets T and deletes a wrap it sent.
    pub async fn cancel(&self) -> Result<(), CloudError> {
        self.cancel_new().await;
        let old = guard(&self.sessions.old_side).take();
        if let Some(old) = old {
            if old.sent {
                self.link.withdraw(&hex(&old.t_pub)).await?;
            }
        }
        Ok(())
    }
}

/// A confirmation of this device by a link is under way: until when, unix
/// seconds (`app_settings`, never synced) — the end of the code and of
/// what comes to it. Set when B starts a confirmation — a link of either
/// purpose on a device that has the account ([`Linker::confirms_here`]) —
/// and cleared when it is taken or cancelled. Its looks at the escrow of the twelve words do
/// not read the escrow for the secret the link brings
/// ([`crate::escrow`], `may_open`): every read is a card «someone has your
/// 12 words» on every other device of the owner (QA 2026-12-10, AL-1).
pub(crate) const CONFIRMING_KEY: &str = "cloud_link_confirming";

/// Whether a confirmation by a link is under way on the device of `db`
/// ([`CONFIRMING_KEY`]).
pub(crate) async fn confirming(db: &sqlx::Pool<sqlx::Sqlite>) -> bool {
    veydan_core::settings::get(db, CONFIRMING_KEY)
        .await
        .and_then(|until| until.parse::<u64>().ok())
        .is_some_and(|until| system_now() < until)
}

/// A confirmation by a link starts on the device of `db` and lasts until
/// `until` (unix seconds); `None`: it ended. As best it goes: a flag not
/// written only lets a look read the escrow as before.
pub(crate) async fn note_confirming(db: &sqlx::Pool<sqlx::Sqlite>, until: Option<u64>) {
    let done = match until {
        Some(until) => veydan_core::settings::set(db, CONFIRMING_KEY, &until.to_string()).await,
        None if veydan_core::settings::get(db, CONFIRMING_KEY).await.is_some() => {
            veydan_core::settings::delete(db, CONFIRMING_KEY).await
        }
        None => Ok(()),
    };
    if let Err(e) = done {
        eprintln!("cloud link: the confirmation under way is not noted: {e}");
    }
}

/// [`note_confirming`] on the data file of the app.
async fn confirming_in<R: Runtime>(app: &AppHandle<R>, until: Option<u64>) {
    if let Some(core) = app.try_state::<veydan_core::Core>() {
        note_confirming(&core.db, until).await;
    }
}

// ── Commands ─────────────────────────────────────────────────────────────

/// The linker of the app: the messenger's seams, the module's sessions.
fn linker<R: Runtime>(app: &AppHandle<R>) -> Result<Linker, CloudError> {
    let stopped = || {
        CloudError::new(
            code::MESSENGER_STOPPED,
            "the messenger does not link devices in this product",
        )
    };
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app).ok_or_else(stopped)?;
    let link = veydan_shell::seam::<dyn DeviceLink, _, _>(app).ok_or_else(stopped)?;
    let entry = veydan_shell::seam::<dyn VaultEntry, _, _>(app);
    let sessions = app
        .try_state::<Arc<Sessions>>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| state_error("the module cloud is not set up"))?;
    let pq = veydan_shell::seam::<dyn PqAccount, _, _>(app);
    Ok(Linker::new(notes, link, entry, sessions).with_pq(pq))
}

/// B: a new T and code, the QR, the words and the fingerprint. `purpose`:
/// `account` (the default: a device without an account takes one) or
/// `confirm` (a device that has the account takes its post-quantum
/// secret). The app's «подтвердить это устройство» is `account` on a device
/// that has the account: it takes the secret and the vault of the other
/// device, and counts as a confirmation under way (AL-1).
#[tauri::command]
pub async fn cloud_link_start<R: Runtime>(
    app: AppHandle<R>,
    purpose: Option<String>,
) -> Result<LinkStart, CloudError> {
    let purpose = match purpose.as_deref() {
        None | Some("account") => LinkPurpose::Account,
        Some("confirm") => LinkPurpose::Confirm,
        Some(other) => {
            return Err(CloudError::new(code::BAD_REQUEST, format!("a link is for an account or a confirmation, not {other:?}")))
        }
    };
    let linker = linker(&app)?;
    // Asked before the start: whether this device had the account when
    // its link began (the app starts the link of the account from «confirm
    // this device»; `Linker::confirms_here`).
    let confirms = linker.confirms_here(purpose).await;
    let started = linker.start(purpose).await?;
    // While B waits for the secret the link brings, its looks at the
    // escrow do not read it for that secret (AL-1); any other start ends
    // a confirmation that was under way.
    let until = confirms.then_some(started.expires_at + LINK_TTL_SECS);
    confirming_in(&app, until).await;
    Ok(started)
}

/// B: where the link is.
#[tauri::command]
pub async fn cloud_link_poll<R: Runtime>(app: AppHandle<R>) -> Result<LinkPoll, CloudError> {
    Ok(linker(&app)?.poll().await)
}

/// B: what came, taken: the identity with the vault A sent along and the
/// post-quantum secret of the account when it came (`pq_installed`,
/// `pq_refused`), or the secret alone for a confirmation (refused as
/// `pq_generation_stale` / `pq_generation_conflict`). `without_vault` is
/// the person's answer to `vault_unreachable`.
#[tauri::command]
pub async fn cloud_link_receive<R: Runtime>(
    app: AppHandle<R>,
    password: Option<String>,
    without_vault: Option<bool>,
) -> Result<LinkDone, CloudError> {
    let password = password.map(Zeroizing::new);
    let done = linker(&app)?
        .receive(
            password.as_deref().map(String::as_str),
            Vault::of(without_vault),
        )
        .await?;
    confirming_in(&app, None).await;
    // The Recovery Key of another account kept here goes with all of that
    // account the module keeps (D5; QA 2026-12-10, SW-1): the account is
    // in place, so a failure is only said, and the guard of the escrow
    // forgets it at its next look.
    if let Err(e) = crate::delete::forget_for_link(&app, &done.npub).await {
        eprintln!("cloud link: what the module kept of the account before was not forgotten: {e}");
    }
    Ok(done)
}

/// A: T behind a scanned link or 8 typed words, what the other device
/// waits for (`purpose`) and whether it showed a one-time key (`sealed`).
#[tauri::command]
pub async fn cloud_link_resolve<R: Runtime>(
    app: AppHandle<R>,
    input: String,
) -> Result<LinkTarget, CloudError> {
    let input = Zeroizing::new(input);
    linker(&app)?.resolve(&input).await
}

/// A: the fingerprints matched; the account, or the confirmation, goes
/// after the secret of the lock. `pq_off` and `pq_needs_confirm` refuse a
/// confirmation this device cannot give.
#[tauri::command]
pub async fn cloud_link_approve<R: Runtime>(
    app: AppHandle<R>,
    password: Option<String>,
) -> Result<LinkSent, CloudError> {
    let password = password.map(Zeroizing::new);
    linker(&app)?
        .approve(password.as_deref().map(String::as_str))
        .await
}

/// Either side: the link ends («Не совпадает», «Отмена»).
#[tauri::command]
pub async fn cloud_link_cancel<R: Runtime>(app: AppHandle<R>) -> Result<(), CloudError> {
    confirming_in(&app, None).await;
    linker(&app)?.cancel().await
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
