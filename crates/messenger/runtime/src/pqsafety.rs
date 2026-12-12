// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The safety code of a pair and my check of it (internal/messenger-wire.md
//! §3, «Код безопасности»; internal/pq-plan.md §7а, task V2).
//!
//! The record of a key (kind 10390) is signed by the key of the account,
//! secp256k1: whoever computes the nsec of a person can publish a record of
//! a greater generation in their name, and the ratchet takes it. Sixty
//! digits two people compare outside the network close that: another key
//! in the place of the person's makes another code.
//!
//! - **The code** (`veydan_pq::SafetyCode`) is of the keys kept here
//!   (`msg_pq_keys`): the person's and the one of my own account, as its
//!   record stands — the key the person seals to, which is what they
//!   compute their code with. None while either is missing.
//! - **The check** (`msg_pq_verified`) is my word that the codes matched,
//!   kept with the mark of the code then. It stands while that mark is the
//!   mark of the code of now: a new key of either side makes another code,
//!   and the check is lost by itself, nothing written.
//! - It reaches my other devices in the header of the snapshot of my
//!   relations (`messenger_dm::snapshot`, field `pq_verified`); a check
//!   made or taken back here owes the list ([`DmService::mark_relations_owed`]),
//!   and the page hears of every check that changed here
//!   ([`UI_EVENT_PQ_VERIFIED`]), one that came by the list among them
//!   (`crate::relations`).
//!
//! [`DmService::mark_relations_owed`]: messenger_dm::DmService::mark_relations_owed

use crate::pqaccount::{code, key_mark_of, refusal};
use crate::pqkeys::{PqKeyChange, PqState};
use messenger_core::traits::{SystemClock, UiEvent};
use messenger_core::{Clock as _, MessengerError, PubKey, Result};
use messenger_store::{pq_keys, pq_verified};
use serde::Serialize;
use veydan_pq::{KemPublicKey, SafetyCode};

/// My check of the safety code with a person changed here: made, taken
/// back, or brought by the snapshot of my relations from another device
/// of mine. `{"peer"}` (hex). The page reads
/// [`crate::MessengerRuntime::pq_peer`] again.
pub const UI_EVENT_PQ_VERIFIED: &str = "pq.verified";

/// How the messages with a person go, as this device can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PqWay {
    /// ML-KEM-768 beside secp256k1: the chat is protected
    /// ([`crate::MessengerRuntime::pq_chat_protected`]).
    Hybrid,
    /// The person has no protection key here, and the relays said so
    /// (once, whenever: `PqKeys::none_ever`).
    ClassicalNoKey,
    /// The person has no protection key here, and no relay has said yet
    /// whether they have one: not known (№5 of the review of 2026-12-12;
    /// a lookup runs behind the question, `pq.peer_key` tells its end).
    Unknown,
    /// Their key is here and this device is ready, and their newest
    /// message came under NIP-44 alone (`DmService::peer_classical`).
    ClassicalLast,
    /// Their key is here, and the protection of this device is not ready
    /// (not [`PqState::Ready`]) and not waiting to be confirmed.
    ClassicalDevice,
    /// Their key is here, and this device is to be confirmed
    /// ([`PqState::NeedsConfirm`]): what it sends goes under both seals,
    /// what comes to it waits for the secret, and the code is checked
    /// once it is confirmed (№9 of the review of 2026-12-12).
    Unconfirmed,
}

/// The protection key of a person, as this device took it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PqPeerKey {
    pub generation: u32,
    /// Hex SHA-256 of the ML-KEM-768 public key: the page draws the
    /// fingerprint from it.
    pub mark: String,
    /// When this device first took a key of this generation.
    pub first_seen_at: i64,
    /// When a relay last brought this very key.
    pub confirmed_at: i64,
}

/// What this device knows of the protection of the conversation with a
/// person ([`crate::MessengerRuntime::pq_peer`]). Times in seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PqPeer {
    pub way: PqWay,
    /// `None` without a key of the person.
    pub key: Option<PqPeerKey>,
    /// The changes of their key seen, oldest first
    /// ([`crate::MessengerRuntime::pq_key_changes`]).
    pub changes: Vec<PqKeyChange>,
    /// The twelve groups of five digits; `None` without both keys, or on a
    /// device that is not ready.
    pub code: Option<Vec<String>>,
    /// The mark of that code (hex SHA-256 of `d`): the page sends it back
    /// with «the codes match», so that the check is of the code the person
    /// read, not of one that came while they compared.
    pub code_mark: Option<String>,
    /// The QR of the code, an SVG (`messenger_links::qr`) of the text
    /// `veydan:safety:1:<hex d>`; `None` without both keys.
    pub qr: Option<String>,
    /// When the codes were said to match, while the code is still the
    /// one checked, on a device that is ready.
    pub verified_at: Option<i64>,
    /// A check stands here whose code is no longer the code of the keys
    /// kept: a key changed since. Told on a device that is not ready too
    /// (№9 of the review of 2026-12-12, point 3), where no code is shown:
    /// the comparison only says the keys are not those checked, it never
    /// vouches for one. `false` without both keys.
    pub verified_lost: bool,
    /// With `verified_lost`: when the check that no longer stands was
    /// made. The changes of their key after it are what the warning of
    /// the chat tells, in place of their quiet lines (№26).
    pub lost_check_at: Option<i64>,
}

/// The x-only key of an account, its 32 bytes.
fn xonly(pubkey: &PubKey) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(pubkey.as_hex(), &mut out).map_err(|_| MessengerError::Invalid("expected a 64-hex public key".into()))?;
    Ok(out)
}

/// The key of a row, when it reads (the ratchet keeps only keys that do:
/// the record is parsed before it is applied).
fn kem_of(row: &pq_keys::PqKeyRow) -> Option<KemPublicKey> {
    KemPublicKey::from_bytes(&row.kem_key).ok()
}

impl crate::MessengerRuntime {
    /// The safety code of `me` and `peer` from the keys kept here, `None`
    /// while either is missing — and while this device is not
    /// [`PqState::Ready`]: only then is the record of my account the key
    /// of the secret this device holds. Before, it is the record as the
    /// relays brought it, which whoever has my nsec can replace (the
    /// device goes to `NeedsConfirm` on a greater generation), and a code
    /// of that record would vouch for their key on both screens (the
    /// review in two lenses, 1).
    async fn pq_safety_code(&self, me: &PubKey, peer: &PubKey) -> Result<Option<SafetyCode>> {
        if self.pq.state(me).await? != PqState::Ready {
            return Ok(None);
        }
        self.pq_code_of_kept(me, peer).await
    }

    /// The code of the two keys kept here, whatever the state of this
    /// device: shown and checked only on a ready one
    /// ([`Self::pq_safety_code`]); on another, compared with a check that
    /// stands, to tell that the keys are no longer those checked.
    async fn pq_code_of_kept(&self, me: &PubKey, peer: &PubKey) -> Result<Option<SafetyCode>> {
        let (Some(mine), Some(theirs)) = (pq_keys::get(&self.store, me.as_hex()).await?, pq_keys::get(&self.store, peer.as_hex()).await?) else {
            return Ok(None);
        };
        let (Some(my_kem), Some(their_kem)) = (kem_of(&mine), kem_of(&theirs)) else { return Ok(None) };
        Ok(Some(SafetyCode::of(&xonly(me)?, &my_kem, &xonly(peer)?, &their_kem)))
    }

    /// The protection of the conversation with `peer`: the way of the
    /// messages, their key as taken here and its changes, the safety code
    /// of the pair with its QR, and my check of it (`verified_at` while
    /// the mark of the check is the mark of the code of now,
    /// `verified_lost` when a check stands whose code is gone). Without a
    /// key of the person their key is asked for behind the answer, and the
    /// way says whether the relays ever said they have none.
    pub async fn pq_peer(&self, peer: &PubKey) -> Result<PqPeer> {
        let me = self.pq_me().await?;
        let row = pq_keys::get(&self.store, peer.as_hex()).await?;
        let kem = row.as_ref().and_then(kem_of);
        let state = self.pq.state(&me).await?;
        let ready = state == PqState::Ready;
        let way = if self.pq_chat_protected(peer).await? {
            PqWay::Hybrid
        } else if kem.is_none() {
            if self.pq.none_ever(peer).await? {
                PqWay::ClassicalNoKey
            } else {
                PqWay::Unknown
            }
        } else if matches!(state, PqState::NeedsConfirm { .. }) {
            PqWay::Unconfirmed
        } else if !ready {
            PqWay::ClassicalDevice
        } else {
            PqWay::ClassicalLast
        };
        let key = match (&row, &kem) {
            (Some(r), Some(k)) => {
                Some(PqPeerKey { generation: r.generation, mark: key_mark_of(k), first_seen_at: r.first_seen_at, confirmed_at: r.confirmed_at })
            }
            _ => None,
        };
        let kept = self.pq_code_of_kept(&me, peer).await?;
        let check = pq_verified::get(&self.store, peer.as_hex()).await?.filter(|c| !c.mark.is_empty());
        let (verified_at, verified_lost, lost_check_at) = match (&kept, check) {
            (Some(kept), Some(check)) if check.mark == kept.mark() => (ready.then_some(check.at), false, None),
            (Some(_), Some(check)) => (None, true, Some(check.at)),
            _ => (None, false, None),
        };
        let now = kept.filter(|_| ready);
        // Nothing held of the person: their key is asked for behind the
        // answer (at most once an hour, `PqKeys::ensure_behind`), as the
        // opening of their chat does; its end is told as `pq.peer_key`.
        if kem.is_none() && peer != &me && self.session_pubkey().await.is_some() && self.pq_asked_at_home(peer).await? {
            self.pq.ensure_behind(peer, None, &me);
        }
        Ok(PqPeer {
            way,
            key,
            changes: self.pq_key_changes(peer).await?,
            qr: now.as_ref().and_then(|c| messenger_links::qr::svg(&c.qr())),
            code: now.as_ref().map(SafetyCode::groups),
            code_mark: now.as_ref().map(SafetyCode::mark),
            verified_at,
            verified_lost,
            lost_check_at,
        })
    }

    /// Whether the home set may be asked for the key of `peer`: not for a
    /// person known here only by a chat on a private server — the question
    /// would tell the home set whom I talk to there (as their profile and
    /// inbox list: `Meta::peers`, internal/messenger-wire.md, «собеседник
    /// только частного чата дома не спрашивается»); the opening of that
    /// chat asks its server. A contact, the peer of a home chat and a
    /// person of no chat at all are asked for.
    async fn pq_asked_at_home(&self, peer: &PubKey) -> Result<bool> {
        if self.contacts.is_contact(peer).await? || self.dm.chat(&messenger_dm::DmPeer::home(peer.clone()).chat_id()).await?.is_some() {
            return Ok(true);
        }
        let private = self.dm.list_chats(true).await?.into_iter().any(|c| c.server_id.is_some() && c.peer_pubkey.as_deref() == Some(peer.as_hex()));
        Ok(!private)
    }

    /// The codes match: by the QR of the person's screen (`qr`, its text),
    /// or on the word of the person who compared the digits shown with
    /// the mark `shown` (`code_mark` of [`Self::pq_peer`]). Keeps the mark
    /// of the code of now, owes the snapshot of my relations, tells
    /// [`UI_EVENT_PQ_VERIFIED`]. Refused, nothing written:
    /// `pq_device_not_ready` on a device that is not ready, `pq_no_code`
    /// without both keys, `pq_code_mismatch` for a QR that is not this
    /// code (another pair's, one of a key that changed, or no safety code
    /// at all) and for a word whose mark is not the code of now (a key
    /// came while the person compared, or no mark was sent).
    pub async fn pq_verify(&self, peer: &PubKey, qr: Option<&str>, shown: Option<&str>) -> Result<()> {
        let me = self.pq_me().await?;
        if self.pq.state(&me).await? != PqState::Ready {
            return Err(refusal(code::DEVICE_NOT_READY, "this device is not ready: confirm it before checking a safety code"));
        }
        let Some(now) = self.pq_safety_code(&me, peer).await? else {
            return Err(refusal(code::NO_CODE, "no safety code: a protection key of the pair is missing"));
        };
        match qr {
            Some(text) if !now.matches_qr(text) => {
                let what = if SafetyCode::is_qr(text) { "the QR is of another code" } else { "the QR is no safety code" };
                return Err(refusal(code::CODE_MISMATCH, what));
            }
            Some(_) => {}
            None if shown != Some(now.mark().as_str()) => {
                return Err(refusal(code::CODE_MISMATCH, "the code compared is not the code of now"));
            }
            None => {}
        }
        pq_verified::put(&self.store, peer.as_hex(), &now.mark(), SystemClock.now().secs()).await?;
        self.pq_verified_changed(peer).await
    }

    /// The check of `peer` taken back (an empty mark, so that it reaches
    /// my other devices), owed to the snapshot and told like a check.
    /// Nothing to take back: nothing done.
    pub async fn pq_unverify(&self, peer: &PubKey) -> Result<()> {
        self.pq_me().await?;
        if pq_verified::get(&self.store, peer.as_hex()).await?.is_none_or(|c| c.mark.is_empty()) {
            return Ok(());
        }
        pq_verified::put(&self.store, peer.as_hex(), "", SystemClock.now().secs()).await?;
        self.pq_verified_changed(peer).await
    }

    async fn pq_verified_changed(&self, peer: &PubKey) -> Result<()> {
        self.dm.mark_relations_owed().await?;
        let _ = self.ui.send(verified_told(peer));
        Ok(())
    }
}

/// [`UI_EVENT_PQ_VERIFIED`] of `peer`.
pub(crate) fn verified_told(peer: &PubKey) -> UiEvent {
    UiEvent { name: UI_EVENT_PQ_VERIFIED.into(), payload: serde_json::json!({ "peer": peer.as_hex() }) }
}
