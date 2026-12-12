// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The second wrap of the lock put back under the Recovery Key of the
//! cloud (internal/cloud-recovery.md §4). A reset of the lock in a
//! mismatch carries the box `cloud` — the Recovery Key among it — to a new
//! key, and the row of that key has no second wrap: the twelve words would
//! not open the lock, and the next change of the PIN would issue words of
//! the lock's own while the escrow and the shares of the trusted people
//! stay under the words of the cloud. The key in the box is all the wrap
//! needs ([`Lock::recovery_restore_v2`]), so the module writes it back
//! when it hears the lock ([`crate::recovery::watch`]: `Reset`, and
//! `Unlocked` for a reset whose wrap was not written before the app
//! stopped, or of another device).
//!
//! Only under the key in force of the account ([`in_force`]), and only
//! while the account holds no escrow but the one of that key ([`alone`]).
//! The key leaves the box only when the account is forgotten
//! (`delete::erase_box`) and the box is not synced: a device keeps the key
//! it had after another device issued new words, and after another
//! identity was imported. A wrap under such a key would let retired words
//! open the lock, on every device the row reaches.
//!
//! One set of words per account (platform-spec 8.1, `recovery_holder`).
//! The lock made words of its own wherever its row had no second wrap —
//! a PIN changed between a reset and the put-back, a put-back that waits
//! (words that wait, a doubt, no key on this device), a PIN set after the
//! words of an account without a lock, the button of the lock's settings
//! — and the person wrote down words that open the lock and not the
//! account, under a status that looked healthy. So the row itself says
//! that its recovery is the account's, and the lock issues none while it
//! does: the module says so when the account has its words ([`mark`]:
//! the key in the box is the signing identity's ([`Holder`]), or the
//! server names a recovery of the account), the word travels with the row to every
//! device and product, and a row without a second wrap waits for the
//! put-back and never for a substitute. What a wrap in place is under is
//! judged apart ([`judge`]) and told by the status ([`lock_words`]):
//! `under` the words of the account, or `other` — the fork of before,
//! which only a reissue heals, on the person's word.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};
use veydan_core::Core;
use veydan_lock::Lock;
use veydan_shell::seams::{code, CloudError, LockBox, Signer, VaultHosts};

use crate::escrow::{self, EscrowStore, HeldEscrows, HttpEscrowStore, BOX};
use crate::reissue;
use crate::restore::lock_error;

/// The key of the box: whose the Recovery Key in the box is, JSON of
/// [`Holder`].
pub const KEY_HOLDER: &str = "lock.holder";
/// The key of the box: what the second wrap of the lock was found to be
/// under, JSON of [`Judged`].
pub const KEY_JUDGED: &str = "lock.judged";

/// The key of the box: the identity whose account was found gone, and
/// for which the lock was told so ([`mark`]), JSON of [`Gone`].
pub const KEY_GONE: &str = "lock.gone";

/// Whose the Recovery Key at `address` is: the identity that issued it
/// on this device or restored the account with it ([`own`]) — or, for a
/// key that was in the box before this record existed, the identity
/// whose account the box keeps and to which the storage answers for the
/// escrow of the key ([`attribute`]).
/// The key leaves the box only with the account (`delete::erase_box`), so
/// after another identity is imported the box still holds the key of the
/// previous one — and this says so, long after the account kept in the
/// box was asked again as the new identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Holder {
    npub: String,
    address: String,
    /// The lock was told once that the account of the identity in use
    /// has no such key ([`Lock::recovery_release`]); not told again, or
    /// two devices of one vault would write the row in turns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    released: bool,
}

/// The identity `npub` has no account, as the server answered, and the
/// row of the lock was let go of on that answer
/// ([`Lock::recovery_release`]). Said once: a row that is held again
/// after that is held by another device — one that signs as another
/// identity, whose account has its words —, and letting it go again
/// would have the two write the row in turns, an op in the log and a
/// request each round, with a lock that issues words of its own every
/// time the row says that nobody holds it (review of pq/fork, round 4,
/// B1). Forgotten when this device itself says that the account holds
/// the recovery ([`own`], a hold of [`mark`]), and when the box keeps an
/// account of that identity again ([`mark`]; round 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Gone {
    npub: String,
}

/// What the second wrap with the salt `salt` was found to be under,
/// judged against the key at `address`: one derivation per wrap and key,
/// kept so that the status reads it and derives nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Judged {
    salt: String,
    address: String,
    under: bool,
}

async fn load_json<T: serde::de::DeserializeOwned>(boxed: &dyn LockBox, key: &str) -> Result<Option<T>, CloudError> {
    let Some(bytes) = boxed.get(key).await? else {
        return Ok(None);
    };
    // A value that does not read is of another build: as none.
    Ok(serde_json::from_slice(&bytes).ok())
}

async fn save_json<T: Serialize>(boxed: &dyn LockBox, key: &str, value: &T) -> Result<(), CloudError> {
    let json = serde_json::to_vec(value).map_err(|e| CloudError::new(code::CRYPTO, e.to_string()))?;
    boxed.put(key, &json).await
}

/// The Recovery Key at `address` was issued, or typed for a restore, by
/// the identity `npub` on this device: whose it is is known from here on
/// ([`Holder`]).
pub(crate) async fn own(boxed: &dyn LockBox, npub: &str, address: &str) -> Result<(), CloudError> {
    // The account has its words, by this device: what was said of an
    // account that was gone is over ([`Gone`]).
    boxed.delete(KEY_GONE).await?;
    let holder = Holder { npub: npub.to_string(), address: address.to_string(), released: false };
    if load_json::<Holder>(boxed, KEY_HOLDER).await?.as_ref() == Some(&holder) {
        return Ok(());
    }
    save_json(boxed, KEY_HOLDER, &holder).await
}

/// Whose the Recovery Key at `address` is, when the box says so
/// ([`Holder`]): the identity, hex. `None`: the box names no owner of a
/// key at that address (a key from before the record, or none).
pub(crate) async fn holder_of(boxed: &dyn LockBox, address: &str) -> Result<Option<String>, CloudError> {
    Ok(load_json::<Holder>(boxed, KEY_HOLDER).await?.filter(|h| h.address == address).map(|h| h.npub))
}

/// Whose the Recovery Key in the box is ([`Holder`]), whatever its
/// address: the identity, hex.
pub(crate) async fn holder(boxed: &dyn LockBox) -> Result<Option<String>, CloudError> {
    Ok(load_json::<Holder>(boxed, KEY_HOLDER).await?.map(|h| h.npub))
}

/// What the passes of this module keep in memory for the status: one
/// pass at a time ([`settle`], [`follow`]), and why the last put-back
/// stopped at the account ([`lock_words`]).
#[derive(Default)]
pub struct Passes {
    lane: tokio::sync::Mutex<()>,
    stopped: std::sync::Mutex<Option<&'static str>>,
}

impl Passes {
    /// The lane of the passes, for what must not run beside one: the
    /// account let go of on this device (`delete::unbind`) — a pass that
    /// read the key before the box was erased would hold the row after
    /// the lock was told that nobody does.
    pub(crate) async fn alone(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lane.lock().await
    }
}

/// `lock_words_wait` of the status: the storage could not be asked (no
/// network, no answer, the messenger off).
pub const WAIT_OFFLINE: &str = "offline";
/// `lock_words_wait`: the account does not confirm the key of this
/// device (its escrow is gone or replaced, an older escrow of this device
/// waits for its `DELETE`, or the storage does not tell that it is the
/// only one), or this device cannot tell that the key is its account's.
/// Another escrow the storage names is [`WAIT_OTHER_ESCROW`].
pub const WAIT_NOT_CONFIRMED: &str = "not_confirmed";
/// `lock_words_wait`: words wait on this device for the person's word.
pub const WAIT_WORDS: &str = "words_wait";
/// `lock_words_wait`: the account holds the escrow of other words beside
/// the one of this key, as the storage tells for every host of its bucket
/// ([`beside`]): two sets of words stand, and the wrap waits for the
/// person to say which — new words replace every other set (row 168 of
/// internal/pq-plan.md).
pub const WAIT_OTHER_ESCROW: &str = "other_escrow";
/// `lock_words_wait`: this device holds no Recovery Key (the words were
/// issued on another one).
pub const WAIT_NO_KEY: &str = "no_key_here";

/// The escrow at the address of the key stands, as a storage host
/// answered now; and what that same host tells of the account
/// ([`EscrowStore::head_held`]): `None` from a host that does not tell.
struct Stands {
    held: Option<HeldEscrows>,
}

/// Whether the account confirms that `rk` is its Recovery Key in force,
/// for the identity in use:
///
/// - by what this device knows ([`escrow::EscrowState`]): the escrow it
///   wrote or read last is the one of this key, and no look found it
///   replaced on another device ([`escrow::replaced_elsewhere`]: the
///   look that finds the escrow gone and another one of the account in
///   its place, row 134 of the plan);
/// - asked now: an escrow stands at the address of the key and belongs to
///   the identity that signs (`HEAD` by the identity: vstore answers only
///   the owner, spec/vstore.md §8). A reissue on another device deletes
///   the escrow of the old words, and a key of another identity has its
///   escrow under another owner.
///
/// Nothing is taken on trust from an earlier look: the question is asked
/// each time, and only where the row lacks a second wrap ([`put_back`]) —
/// not at an ordinary unlock. A failure of the network is an error: the
/// caller does nothing and comes again.
async fn in_force(store: &dyn EscrowStore, boxed: &dyn LockBox, address: &str) -> Result<Option<Stands>, CloudError> {
    let Some(state) = escrow::load_state(boxed).await? else {
        return Ok(None);
    };
    if state.address != address || state.replaced_at.is_some() {
        return Ok(None);
    }
    let (etag, held) = store.head_held(address).await?;
    Ok(etag.map(|_| Stands { held }))
}

/// Whether the account holds no escrow but the one at `address`, as far
/// as this device can tell; a doubt is «no», and the wrap is left to the
/// person (a reissue writes it).
///
/// An escrow that stands and a state that says nothing do not make a key
/// the one in force: a build before «one set of words per account» wrote
/// the escrow of retired words back beside the one that replaced it, and
/// the old escrow of a reissue stands until its `DELETE` is answered
/// ([`reissue::retire`]). So:
///
/// - no older escrow of this device waits for its `DELETE`;
/// - the storage host that answered for the escrow tells what the
///   account holds now, and it is that one escrow: `"escrow"` of `GET
///   /vault/v1/usage?escrow=1` (spec/vstore.md §6), read from the bucket
///   at the request — not the line `escrow` of the breakdown, which is
///   of the host's last reconciliation and of the escrows written
///   through that one host. vstore judges the word `alone` of a `PUT`
///   only for an address it does not hold (§8), so an escrow that stands
///   cannot ask it;
/// - and the host speaks for every host of its bucket (`across_hosts`).
///   A host that does not (the bucket holds no list of the account's
///   escrows yet) or does not tell at all (vstore before 0.4.2) leaves a
///   doubt.
async fn alone(boxed: &dyn LockBox, address: &str, stands: &Stands) -> Result<bool, CloudError> {
    if reissue::load_retired(boxed).await?.iter().any(|old| !old.deleted && old.address != address) {
        return Ok(false);
    }
    Ok(stands.held.as_ref().is_some_and(|held| held.across_hosts && held.ids.len() == 1 && held.ids[0] == address))
}

/// Why [`alone`] said no, when it is no doubt: the host that answered for
/// every host of its bucket names another escrow of the account beside
/// the one at `address` — the escrow of retired words written back by a
/// build before «one set of words per account», or of words that wait on
/// another device — and no older escrow of this device waits for its
/// `DELETE` (that one the hourly pass deletes, [`reissue::retire`]). Two
/// sets of words stand, and which one is in force is the person's to say:
/// new words replace every other set, and their wrap comes with them
/// (row 168 of internal/pq-plan.md).
async fn beside(boxed: &dyn LockBox, address: &str, stands: &Stands) -> Result<bool, CloudError> {
    if reissue::load_retired(boxed).await?.iter().any(|old| !old.deleted && old.address != address) {
        return Ok(false);
    }
    Ok(stands.held.as_ref().is_some_and(|held| held.across_hosts && held.ids.iter().any(|id| id != address)))
}

/// How a try of the put-back ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PutBack {
    /// The wrap was written.
    Written,
    /// No lock, or a second wrap in place; or the lock wrote none after
    /// all (a wrap came meanwhile).
    NotNeeded,
    /// The box holds no Recovery Key.
    NoKey,
    /// A reissue is under way: which key is in force is settled first.
    WordsWait,
    /// A product without the seams of the messenger: nobody to ask.
    NoSeams,
    /// The account does not confirm the key, or this device cannot tell
    /// that it holds no other escrow.
    NotConfirmed,
    /// The account holds the escrow of other words beside the key's
    /// ([`beside`]).
    Beside,
}

/// Puts the second wrap of the lock back under the Recovery Key in the
/// box, where a lock is set, its row has none, the box holds the key, the
/// account confirms the key ([`in_force`]) and holds no other escrow
/// ([`alone`]). Nothing while a reissue is under way (`reissue.pending`):
/// which key is in force is settled first ([`reissue::resume`]), and the
/// next unlock or pass comes here again. Nothing in a product without
/// the seams of the messenger: nobody to ask. A wrap in place is never
/// replaced — the lock looks again inside its transaction. True when the
/// wrap was written.
#[cfg(test)]
pub(crate) async fn put_back<R: Runtime>(app: &AppHandle<R>) -> Result<bool, CloudError> {
    Ok(try_put_back(app).await? == PutBack::Written)
}

/// [`put_back`], with where it stopped.
async fn try_put_back<R: Runtime>(app: &AppHandle<R>) -> Result<PutBack, CloudError> {
    let Some(lock) = app.try_state::<Lock>() else {
        return Ok(PutBack::NotNeeded);
    };
    // What most unlocks and passes end at: a row with its second wrap.
    if !lock.enabled().await || lock.has_recovery().await.map_err(lock_error)? {
        return Ok(PutBack::NotNeeded);
    }
    let boxed = veydan_shell::seams::lock_box(app, BOX);
    let Some(rk) = escrow::load_rk(boxed.as_ref()).await? else {
        return Ok(PutBack::NoKey);
    };
    if reissue::load_pending(boxed.as_ref()).await?.is_some() {
        return Ok(PutBack::WordsWait);
    }
    let (Some(hosts), Some(signer)) = (
        veydan_shell::seam::<dyn VaultHosts, _, _>(app),
        veydan_shell::seam::<dyn Signer, _, _>(app),
    ) else {
        return Ok(PutBack::NoSeams);
    };
    let store = HttpEscrowStore::new(hosts, signer);
    let address = escrow::address_of_key(&rk)?;
    let Some(stands) = in_force(&store, boxed.as_ref(), &address).await? else {
        return Ok(PutBack::NotConfirmed);
    };
    if !alone(boxed.as_ref(), &address, &stands).await? {
        return Ok(match beside(boxed.as_ref(), &address, &stands).await? {
            true => PutBack::Beside,
            false => PutBack::NotConfirmed,
        });
    }
    match lock.recovery_restore_v2(rk.as_bytes()).await.map_err(lock_error)? {
        true => Ok(PutBack::Written),
        false => Ok(PutBack::NotNeeded),
    }
}

/// What the server says now of the account of the identity that signs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountNow {
    /// It has one; whether it names a recovery (`recovery.configured`).
    Stands { configured: bool },
    /// It has none (`not_activated`): deleted, here or on another device.
    Gone,
    /// It could not be asked, or answered for another identity.
    Unknown,
}

/// Asks the server for the account of `me` and keeps the answer in the
/// box, as `cloud_account_refresh` does.
async fn account_now<R: Runtime>(app: &AppHandle<R>, boxed: &dyn LockBox, me: &str) -> AccountNow {
    match crate::account::refresh(crate::client(app).as_ref(), boxed).await {
        Ok(Some(account)) if account.npub == me => {
            AccountNow::Stands { configured: account.recovery.is_some_and(|r| r.configured) }
        }
        Ok(None) => AccountNow::Gone,
        Ok(Some(_)) | Err(_) => AccountNow::Unknown,
    }
}

/// Tells the lock whose its recovery is (platform-spec 8.1,
/// `recovery_holder`):
///
/// - the box holds a Recovery Key of the identity that signs
///   ([`Holder`]),
///   or the account of that identity kept in the box names a recovery
///   (`recovery.configured` of the server: the words were issued on
///   another device, and trusted people hold shares of them): the
///   account has its words, and the row is told so
///   ([`Lock::recovery_hold`]) — once the server, asked now, says that
///   the account stands ([`account_now`]). A key in the box does not
///   say so: the account may have been deleted on another device, whose
///   card this one missed, and a row held for an account that is gone
///   has no recovery at all — the lock issues no words, and no pass has
///   a key to wrap (review of pq/fork, round 2, 2). What cannot be asked
///   now is asked by the next pass. From there on the lock issues no
///   words of its own, on any device or product the row reaches; no wrap
///   is touched, and what opens the lock today keeps opening it;
/// - the row is held and the box keeps no account — an answer
///   `not_activated` erased it, or this device never asked: the row
///   came by sync —, with the key of this identity in the box or with
///   no key at all: asked now, and when the account is gone the row is
///   let go of ([`Lock::recovery_release`]). A device without the key
///   is asked too: its row may be the only one left that says so — the
///   vault lived in the storage that went with the account, and the
///   release of the device that deleted it never arrives —, and a lock
///   set there later would have no recovery at all (review of pq/fork,
///   round 3). An account that stands is kept in the box by its answer,
///   and is not asked for again; one that is gone is said once per
///   identity ([`Gone`]): a row held again after that is another
///   device's to speak for, and this one neither asks nor lets go until
///   it holds the row itself or the box keeps an account of this
///   identity again. The key stays in the box: an answer
///   of a server is not the person's word to forget it (the card of the
///   bot and the deletion on this device are, `delete::unbind`), and no
///   pass wraps a lock under a key whose escrow is gone ([`in_force`]).
///   Whose it was is forgotten ([`Holder`]), in either case of an
///   account found gone: the key is of no account, and no pass asks for
///   it again. An account that stands after all (another server
///   answered) gets its key back by [`attribute`];
/// - the key in the box is of another identity than the one that signs
///   (a key was imported over the previous account), and the account of
///   the identity in use — asked since: the box keeps that one now, or
///   none — names no recovery: the lock is told once that nobody holds
///   its recovery ([`Lock::recovery_release`]) and issues its own words
///   again where its row has no second wrap.
///
/// A key whose identity this device cannot tell (no account in the box,
/// or the account of another identity) says nothing either way.
pub(crate) async fn mark<R: Runtime>(app: &AppHandle<R>) -> Result<(), CloudError> {
    let (Some(lock), Some(signer)) = (app.try_state::<Lock>(), veydan_shell::seam::<dyn Signer, _, _>(app)) else {
        return Ok(());
    };
    let boxed = veydan_shell::seams::lock_box(app, BOX);
    let rk = escrow::load_rk(boxed.as_ref()).await?;
    let kept = crate::account::read(boxed.as_ref()).await?;
    let me = signer.pubkey().await?;
    let mine = kept.as_ref().is_some_and(|kept| kept.npub == me);
    let configured = mine && kept.as_ref().is_some_and(|kept| kept.trusted == Some(true));
    let mut own = false;
    if let Some(rk) = &rk {
        let address = escrow::address_of_key(rk)?;
        let holder = load_json::<Holder>(boxed.as_ref(), KEY_HOLDER).await?.filter(|h| h.address == address);
        match holder {
            Some(holder) if holder.npub == me => own = true,
            // Asked as the identity in use: the box keeps its account,
            // or none (`account::refresh` on `not_activated`).
            Some(mut holder) if !holder.released && !configured && kept.as_ref().is_none_or(|kept| kept.npub == me) => {
                lock.recovery_release().await.map_err(lock_error)?;
                holder.released = true;
                save_json(boxed.as_ref(), KEY_HOLDER, &holder).await?;
            }
            _ => {}
        }
    }
    let held = lock.recovery_held().await.map_err(lock_error)?;
    // What was said of this identity ([`Gone`]) is over with an account
    // of it in the box: the account is there again — activated anew, its
    // words issued on another device, so this one never holds the row
    // itself —, and one that goes after that is said again (round 5).
    // An identity that has no account keeps none in the box: the two
    // devices of B1 stay as they were.
    let said = load_json::<Gone>(boxed.as_ref(), KEY_GONE).await?.is_some_and(|gone| gone.npub == me);
    if said && mine {
        boxed.delete(KEY_GONE).await?;
    }
    // Asked where the row is about to say that the account holds its
    // recovery, and where it says so while the box keeps no account —
    // with the key of this identity or without any.
    // Not again of a row this device let go of for this identity and
    // another device holds since.
    let ask = if held {
        kept.is_none() && !said
    } else {
        own || configured
    };
    if !ask {
        return Ok(());
    }
    match account_now(app, boxed.as_ref(), &me).await {
        AccountNow::Stands { configured } if !held && (own || configured) => {
            lock.recovery_hold().await.map_err(lock_error)?;
            boxed.delete(KEY_GONE).await?;
        }
        AccountNow::Gone => {
            if held {
                lock.recovery_release().await.map_err(lock_error)?;
                save_json(boxed.as_ref(), KEY_GONE, &Gone { npub: me.clone() }).await?;
            }
            if own {
                // The key is of no account now: no pass asks for it again.
                boxed.delete(KEY_HOLDER).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A key that was in the box before anything said whose it is (issued
/// by a build before [`Holder`]): it is the signing identity's when the
/// box keeps the account of that identity and the storage answers to it
/// for the escrow of the key — the escrow this device wrote or read last
/// and no look found replaced ([`in_force`]: vstore answers a `HEAD`
/// only to the owner). A key of the identity before this one, whose
/// escrow has another owner, is never taken for the account's in use:
/// its lock would wait for a wrap no pass may write. Asked once per key;
/// what cannot be asked now is asked by the next pass.
async fn attribute<R: Runtime>(app: &AppHandle<R>) -> Result<(), CloudError> {
    let boxed = veydan_shell::seams::lock_box(app, BOX);
    let Some(rk) = escrow::load_rk(boxed.as_ref()).await? else {
        return Ok(());
    };
    let address = escrow::address_of_key(&rk)?;
    if load_json::<Holder>(boxed.as_ref(), KEY_HOLDER).await?.is_some_and(|h| h.address == address) {
        return Ok(());
    }
    let (Some(hosts), Some(signer)) = (
        veydan_shell::seam::<dyn VaultHosts, _, _>(app),
        veydan_shell::seam::<dyn Signer, _, _>(app),
    ) else {
        return Ok(());
    };
    let me = signer.pubkey().await?;
    if !crate::account::read(boxed.as_ref()).await?.is_some_and(|kept| kept.npub == me) {
        return Ok(());
    }
    let store = HttpEscrowStore::new(hosts, signer);
    if in_force(&store, boxed.as_ref(), &address).await?.is_some() {
        own(boxed.as_ref(), &me, &address).await?;
    }
    Ok(())
}

/// The second wrap as the row stores it: its salt names it.
async fn wrap_salt<R: Runtime>(app: &AppHandle<R>) -> Result<Option<String>, CloudError> {
    let Some(core) = app.try_state::<Core>() else {
        return Ok(None);
    };
    match veydan_lock::recovery_wrap(&core.db).await.map_err(lock_error)? {
        Some((Some(salt), Some(_))) => Ok(Some(salt)),
        _ => Ok(None),
    }
}

/// The key of the box when this device knows it to be the signing
/// identity's ([`Holder`]), with its address.
async fn own_key<R: Runtime>(
    app: &AppHandle<R>,
    boxed: &dyn LockBox,
) -> Result<Option<(veydan_recovery::RecoveryKey, String)>, CloudError> {
    let Some(rk) = escrow::load_rk(boxed).await? else {
        return Ok(None);
    };
    let Some(signer) = veydan_shell::seam::<dyn Signer, _, _>(app) else {
        return Ok(None);
    };
    let address = escrow::address_of_key(&rk)?;
    let me = signer.pubkey().await?;
    let holder = load_json::<Holder>(boxed, KEY_HOLDER).await?;
    Ok(holder.is_some_and(|h| h.address == address && h.npub == me).then_some((rk, address)))
}

/// Finds what the second wrap of the lock is under, once per wrap and
/// key ([`Judged`]): the Recovery Key of this device opens it — the
/// words of the account open the lock —, or it does not. The second is
/// said only of a key the account confirms as its one key in force
/// ([`in_force`], [`alone`], asked now): then the lock is under other
/// words than the account's — words of its own from before the row said
/// who holds its recovery, or retired ones —, and the status leads the
/// person to a reissue. Nothing is written to the lock: a wrap in place
/// is replaced only on the person's word. A key that is not confirmed
/// judges nothing (its own words may be the retired ones), and nothing
/// is judged while a reissue is under way: its step 6 puts the lock
/// under words the box does not hold yet.
pub(crate) async fn judge<R: Runtime>(app: &AppHandle<R>) -> Result<(), CloudError> {
    let Some(lock) = app.try_state::<Lock>() else {
        return Ok(());
    };
    if !lock.enabled().await {
        return Ok(());
    }
    let Some(salt) = wrap_salt(app).await? else {
        return Ok(());
    };
    let boxed = veydan_shell::seams::lock_box(app, BOX);
    let Some((rk, address)) = own_key(app, boxed.as_ref()).await? else {
        return Ok(());
    };
    if reissue::load_pending(boxed.as_ref()).await?.is_some() {
        return Ok(());
    }
    if load_json::<Judged>(boxed.as_ref(), KEY_JUDGED).await?.is_some_and(|j| j.salt == salt && j.address == address) {
        return Ok(());
    }
    let under = match lock.recovery_is_under(rk.as_bytes()).await.map_err(lock_error)? {
        None => return Ok(()),
        Some(under) => under,
    };
    if !under {
        let (Some(hosts), Some(signer)) = (
            veydan_shell::seam::<dyn VaultHosts, _, _>(app),
            veydan_shell::seam::<dyn Signer, _, _>(app),
        ) else {
            return Ok(());
        };
        let store = HttpEscrowStore::new(hosts, signer);
        let Some(stands) = in_force(&store, boxed.as_ref(), &address).await? else {
            return Ok(());
        };
        if !alone(boxed.as_ref(), &address, &stands).await? {
            return Ok(());
        }
    }
    save_json(boxed.as_ref(), KEY_JUDGED, &Judged { salt, address, under }).await
}

/// `lock_words` and `lock_words_wait` of the status of the Recovery Key
/// (`cloud_recovery_status`): whether the words of the account open the
/// lock of this device.
///
/// - `no_lock`: no lock is set; one set later gets no words of its own,
///   and the module wraps the key of the account around it;
/// - `under`: this device found the second wrap to open with its key;
/// - `none`: a lock without a second wrap — no words open it until the
///   module writes the wrap; why it has not, when known, is the second
///   word: [`WAIT_NO_KEY`], [`WAIT_WORDS`], [`WAIT_NOT_CONFIRMED`],
///   [`WAIT_OTHER_ESCROW`] (only new words end it), [`WAIT_OFFLINE`];
/// - `other`: the second wrap is under other words than the account's
///   in force (the fork): both sets work as before, and a reissue makes
///   them one;
/// - `unknown`: this device cannot tell — it holds no key, or not one it
///   knows as the signing identity's, or the wrap was not judged yet.
pub(crate) async fn lock_words<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<(&'static str, Option<&'static str>), CloudError> {
    let Some(lock) = app.try_state::<Lock>() else {
        return Ok(("no_lock", None));
    };
    if !lock.enabled().await {
        return Ok(("no_lock", None));
    }
    let boxed = veydan_shell::seams::lock_box(app, BOX);
    let Some(salt) = wrap_salt(app).await? else {
        if lock.has_recovery().await.map_err(lock_error)? {
            // A wrap this build does not read out (no data file at hand).
            return Ok(("unknown", None));
        }
        if escrow::load_rk(boxed.as_ref()).await?.is_none() {
            return Ok(("none", Some(WAIT_NO_KEY)));
        }
        if reissue::load_pending(boxed.as_ref()).await?.is_some() {
            return Ok(("none", Some(WAIT_WORDS)));
        }
        let own = own_key(app, boxed.as_ref()).await?;
        let state = escrow::load_state(boxed.as_ref()).await?;
        let confirmed = match (&own, &state) {
            (Some((_, address)), Some(state)) => state.address == *address && state.replaced_at.is_none(),
            _ => false,
        };
        if !confirmed {
            return Ok(("none", Some(WAIT_NOT_CONFIRMED)));
        }
        let stopped = app.try_state::<Passes>().and_then(|p| *p.stopped.lock().unwrap_or_else(|p| p.into_inner()));
        return Ok(("none", stopped));
    };
    let Some((_, address)) = own_key(app, boxed.as_ref()).await? else {
        return Ok(("unknown", None));
    };
    match load_json::<Judged>(boxed.as_ref(), KEY_JUDGED).await?.filter(|j| j.salt == salt && j.address == address) {
        Some(judged) if judged.under => Ok(("under", None)),
        Some(_) => Ok(("other", None)),
        None => Ok(("unknown", None)),
    }
}

/// The refusals that are the ordinary state of a device: the lock closed,
/// the messenger off, no identity, no network.
fn routine(e: &CloudError) -> bool {
    [code::LOCKED, code::MESSENGER_STOPPED, code::NO_IDENTITY, code::NO_HOST, code::TRANSPORT]
        .iter()
        .any(|word| e.is(word))
}

/// The pass of this module, what stops a part of it said in the log: a
/// key from before this build is found to be the identity's or not
/// ([`attribute`]), the
/// lock is told whose its recovery is ([`mark`]), the second wrap is put
/// back where the row has none ([`put_back`]), and what a wrap in place
/// is under is found ([`judge`]).
pub(crate) async fn settle<R: Runtime>(app: &AppHandle<R>) {
    let passes = app.try_state::<Passes>();
    let _lane = match &passes {
        Some(passes) => Some(passes.lane.lock().await),
        None => None,
    };
    said(attribute(app).await, "whose the Recovery Key of this device is was not asked");
    said(mark(app).await, "the lock was not told whose its recovery is");
    let put = try_put_back(app).await;
    if let Some(passes) = &passes {
        *passes.stopped.lock().unwrap_or_else(|p| p.into_inner()) = match &put {
            Ok(PutBack::NotConfirmed) => Some(WAIT_NOT_CONFIRMED),
            Ok(PutBack::Beside) => Some(WAIT_OTHER_ESCROW),
            Err(e) if !e.is(code::LOCKED) => Some(WAIT_OFFLINE),
            _ => None,
        };
    }
    said(put.map(|_| ()), "the second wrap of the lock was not put back");
    said(judge(app).await, "what the second wrap of the lock is under was not found");
}

/// What the row of the lock says changed (a synced row, a wrap stored):
/// [`mark`] and [`judge`], without the put-back — a row that came
/// without a second wrap waits for the next unlock or pass, as before.
pub(crate) async fn follow<R: Runtime>(app: &AppHandle<R>) {
    let passes = app.try_state::<Passes>();
    let _lane = match &passes {
        Some(passes) => Some(passes.lane.lock().await),
        None => None,
    };
    said(mark(app).await, "the lock was not told whose its recovery is");
    said(judge(app).await, "what the second wrap of the lock is under was not found");
}

fn said(done: Result<(), CloudError>, what: &str) {
    if let Err(e) = done {
        if !routine(&e) {
            eprintln!("cloud: {what}: {e}");
        }
    }
}

/// [`settle`] in the background, after the lock was reset or opened.
pub(crate) fn later(app: AppHandle) {
    tauri::async_runtime::spawn(async move { settle(&app).await });
}

/// [`follow`] in the background, after the row of the lock changed.
pub(crate) fn follow_later(app: AppHandle) {
    tauri::async_runtime::spawn(async move { follow(&app).await });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use tauri::test::MockRuntime;
    use veydan_core::{db, Core, Directory, Schema};
    use veydan_recovery::RecoveryKey;
    use veydan_shell::seams::{CloudReach, Http, HttpRequest, HttpResponse, SeamFuture, StorageHost, WireEvent};
    use veydan_sync_host::config::{save_binding, VaultBinding};

    use crate::api::{CloudApi, HttpCloud};
    use crate::escrow::testing::{signer, FakeVstore};
    use crate::escrow::{EscrowState, Sources};
    use crate::recovery::{
        cloud_recovery_key_cancel, cloud_recovery_key_confirm, cloud_recovery_key_reissue, cloud_recovery_key_show_once,
        cloud_recovery_status,
    };
    use crate::reissue::{Env, Issued, NoShares};

    const PIN: &str = "4821";
    /// The base where `/vault/` of the fake host answers the client of the cloud.
    const BASE: &str = "https://cloud.example.com";

    /// vstore with its owners (spec/vstore.md §8): `HEAD` and `DELETE`
    /// answer only the npub that put the object, a `PUT` over another
    /// owner's is `409`; every signer has an account. And with what it
    /// tells an account of its escrows (§6): `GET /vault/v1/usage?escrow=1`
    /// of the storage host names the escrows of the signer as they stand
    /// now.
    #[derive(Default)]
    struct Owned {
        inner: Arc<FakeVstore>,
        owners: Mutex<HashMap<String, String>>,
        /// The bucket holds no list of the account's escrows: the host
        /// speaks for its own rows alone (`across_hosts: false`).
        one_host: Mutex<bool>,
        /// The accounts of vcloud, by npub, with their `recovery.configured`
        /// (`GET /cloud/v1/account`): an identity not among them is
        /// `not_activated`. None: the server of the tests answers nothing
        /// of accounts (`404 not_found`), as one that cannot be asked.
        accounts: Mutex<Option<HashMap<String, bool>>>,
        /// How many times the account was asked for.
        account_asks: Mutex<u32>,
    }

    fn answer(status: u16) -> HttpResponse {
        HttpResponse { status, headers: Vec::new(), body: b"{\"error\":{\"code\":\"not_found\"}}".to_vec() }
    }

    fn signer_of(request: &HttpRequest) -> Option<String> {
        let auth = request.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("authorization"))?;
        let json = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, auth.1.strip_prefix("Nostr ")?).ok()?;
        serde_json::from_slice::<WireEvent>(&json).ok().map(|event| event.pubkey)
    }

    impl VaultHosts for Owned {
        fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>> {
            self.inner.storage_hosts()
        }
        fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
            if request.method == "GET" && request.url.starts_with(&format!("{}/vault/v1/usage", crate::escrow::testing::HOST)) {
                return Box::pin(self.usage(request));
            }
            // The address without the words of a `PUT` (`?alone=1&keep=…`).
            let tail = request.url.rsplit('/').next().unwrap_or_default();
            let id = tail.split('?').next().unwrap_or_default().to_string();
            if let (true, Some(me)) = (request.method != "GET", signer_of(&request)) {
                let owners = self.owners.lock().expect("owners");
                match (request.method.as_str(), owners.get(&id)) {
                    (_, Some(owner)) if *owner == me => {}
                    ("PUT", None) => {}
                    ("PUT", Some(_)) => return Box::pin(async { Ok(answer(409)) }),
                    _ => return Box::pin(async { Ok(answer(404)) }),
                }
                *self.inner.identity.lock().expect("identity") = Some(me.clone());
                drop(owners);
                let (method, inner) = (request.method.clone(), self.inner.clone());
                return Box::pin(async move {
                    let answered = inner.send(request).await?;
                    // The owners follow what the store holds: a `PUT` it
                    // refused wrote nothing, and what a write with
                    // `replace` removed is nobody's.
                    let held = inner.objects.lock().expect("objects");
                    let mut owners = self.owners.lock().expect("owners");
                    if method == "PUT" && held.contains_key(&id) {
                        owners.entry(id).or_insert(me);
                    }
                    owners.retain(|address, _| held.contains_key(address));
                    Ok(answered)
                });
            }
            self.inner.send(request)
        }
    }

    impl Owned {
        /// `GET /vault/v1/usage` of the storage host: the escrows of the
        /// signer among those the store holds, in its order.
        async fn usage(&self, request: HttpRequest) -> Result<HttpResponse, CloudError> {
            let Some(me) = signer_of(&request) else {
                return Ok(answer(401));
            };
            *self.inner.identity.lock().expect("identity") = Some(me.clone());
            let mut answered = VaultHosts::send(self.inner.as_ref(), request).await?;
            let Ok(mut usage) = serde_json::from_slice::<serde_json::Value>(&answered.body) else {
                return Ok(answered);
            };
            if let Some(held) = usage.get_mut("escrow") {
                let owners = self.owners.lock().expect("owners");
                let mine: Vec<serde_json::Value> = held["ids"]
                    .as_array()
                    .map(|ids| ids.iter().filter(|id| owners.get(id.as_str().unwrap_or_default()) == Some(&me)).cloned().collect())
                    .unwrap_or_default();
                held["records"] = mine.len().into();
                held["ids"] = mine.into();
                held["across_hosts"] = (!*self.one_host.lock().expect("one_host")).into();
            }
            answered.body = usage.to_string().into_bytes();
            Ok(answered)
        }
    }

    impl Owned {
        /// vcloud has the account of `signer`, which names a recovery or
        /// not (`recovery.configured`).
        async fn account_of(&self, signer: &Arc<dyn Signer>, configured: bool) {
            let npub = signer.pubkey().await.expect("pubkey");
            self.accounts.lock().expect("accounts").get_or_insert_with(HashMap::new).insert(npub, configured);
        }

        /// vcloud has the account of `signer` no more: deleted.
        async fn account_gone(&self, signer: &Arc<dyn Signer>) {
            let npub = signer.pubkey().await.expect("pubkey");
            self.accounts.lock().expect("accounts").get_or_insert_with(HashMap::new).remove(&npub);
        }
    }

    /// `/vault/v1/usage` at the base of the cloud, for its client: its
    /// breakdown counts one escrow whatever stands — the count of a
    /// reconciliation an hour old, which the put-back does not go by.
    impl Http for Owned {
        fn reach(&self) -> SeamFuture<'_, CloudReach> {
            Box::pin(async { Ok(CloudReach::Veydan { hosts: vec![BASE.to_string()] }) })
        }
        fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
            if request.method == "GET" && request.url == format!("{BASE}/cloud/v1/account") {
                *self.account_asks.lock().expect("account_asks") += 1;
                let accounts = self.accounts.lock().expect("accounts");
                let (Some(accounts), Some(me)) = (accounts.as_ref(), signer_of(&request)) else {
                    return Box::pin(async { Ok(answer(404)) });
                };
                let answered = match accounts.get(&me) {
                    Some(configured) => HttpResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: serde_json::json!({
                            "npub": me, "state": "paid", "plan": "plus",
                            "recovery": { "configured": configured },
                        })
                        .to_string()
                        .into_bytes(),
                    },
                    None => HttpResponse {
                        status: 404,
                        headers: Vec::new(),
                        body: b"{\"error\":{\"code\":\"not_activated\"}}".to_vec(),
                    },
                };
                return Box::pin(async move { Ok(answered) });
            }
            if request.method != "GET" || request.url != format!("{BASE}/vault/v1/usage") || signer_of(&request).is_none() {
                return Box::pin(async { Ok(answer(404)) });
            }
            let body = serde_json::json!({
                "as_of": 1_796_000_600u64, "host": "eu-1", "plan": "free", "state": "free", "until": null,
                "table_serial": 1, "max_object_bytes": 67108864,
                "pools": { "text": { "used": 1, "limit": 536870912, "objects": 1 },
                           "files": { "used": 5, "limit": 2147483648u64, "objects": 1 } },
                "breakdown": [
                    { "prefix": "blobs/", "pool": "files", "bytes": 5, "objects": 1 },
                    { "prefix": "escrow", "pool": "text", "bytes": 2588, "objects": 1 },
                ],
                "reconciled_at": 1_796_000_000u64,
            });
            Box::pin(async move { Ok(HttpResponse { status: 200, headers: Vec::new(), body: body.to_string().into_bytes() }) })
        }
    }

    /// A device: a data file with a lock, a binding to a vault, and the
    /// app over them with the seams of the messenger — the hosts of the
    /// vault and the signer the commands and the watcher find — and the
    /// client of the cloud over the same host.
    struct Device {
        handle: AppHandle<MockRuntime>,
        pool: sqlx::Pool<sqlx::Sqlite>,
        signer: Arc<dyn Signer>,
        store: HttpEscrowStore,
        dir: Arc<tempfile::TempDir>,
        _app: tauri::App<MockRuntime>,
    }

    impl Device {
        /// A new device; with `pin`, behind a lock.
        async fn new(owned: &Arc<Owned>, signer: Arc<dyn Signer>, pin: Option<&str>) -> Self {
            let dir = Arc::new(tempfile::tempdir().expect("dir"));
            let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
            let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
            let binding = VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x77; 32]),
            };
            save_binding(&pool, &binding).await.expect("binding");
            let lock = Lock::new(pool.clone());
            lock.open_default().await.expect("open");
            lock.ensure_key().await.expect("the key row");
            if let Some(pin) = pin {
                lock.set(Some(pin.into()), None, Some("pin".into()), None).await.expect("set");
            }
            Self::over(pool, lock, owned, signer, dir)
        }

        /// The app over a data file and its lock.
        fn over(
            pool: sqlx::Pool<sqlx::Sqlite>,
            lock: Lock,
            owned: &Arc<Owned>,
            signer: Arc<dyn Signer>,
            dir: Arc<tempfile::TempDir>,
        ) -> Self {
            let app = tauri::test::mock_app();
            let handle = app.handle().clone();
            handle.manage(lock);
            handle.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
            // What `recovery::watch` puts in place for the passes.
            handle.manage(Passes::default());
            let hosts: Arc<dyn VaultHosts> = owned.clone();
            let cloud: Arc<dyn CloudApi> = Arc::new(HttpCloud::new(owned.clone(), signer.clone()));
            veydan_shell::seams::provide(&handle, hosts.clone());
            veydan_shell::seams::provide(&handle, signer.clone());
            veydan_shell::seams::provide(&handle, cloud);
            let store = HttpEscrowStore::new(hosts, signer.clone());
            Self { handle, pool, signer, store, dir, _app: app }
        }

        fn lock(&self) -> tauri::State<'_, Lock> {
            self.handle.state::<Lock>()
        }

        fn boxed(&self) -> Arc<dyn LockBox> {
            veydan_shell::seams::lock_box(&self.handle, BOX)
        }

        fn sources(&self) -> Sources<'_> {
            Sources { lock: self.lock().inner(), db: &self.pool, signer: self.signer.as_ref(), pq: None, api: None, notes: None }
        }

        /// The first key of the cloud on this device, or a new one in
        /// place of the one it holds.
        async fn issue(&self, secret: &str, anew: bool) -> Issued {
            let boxed = self.boxed();
            let env = Env { sources: self.sources(), store: &self.store, boxed: boxed.as_ref(), shares: &NoShares };
            match anew {
                false => reissue::first_setup(&env, secret, false).await.expect("the first key"),
                true => reissue::reissue(&env, secret, false).await.expect("a new key"),
            }
        }

        /// What `watch` does with the escrow on an event of the lock.
        async fn refresh(&self) -> bool {
            crate::overwritten::refresh(&self.sources(), &self.store, self.boxed().as_ref(), false).await.expect("refresh")
        }

        /// The daily look at the escrow (`recovery::start_daily`).
        async fn check(&self) -> bool {
            crate::overwritten::check(&self.sources(), &self.store, self.boxed().as_ref()).await.expect("check")
        }

        async fn vault_id(&self) -> String {
            sqlx::query_scalar("SELECT vault_id FROM password_vault").fetch_one(&self.pool).await.expect("vault id")
        }

        /// Another device changes the PIN — the same key under a wrap
        /// this PIN does not open — while this one keeps its own lock: a
        /// mismatch, the session still holding the key the box is under.
        /// The reset of it carries the box to a new key, whose row has no
        /// second wrap.
        async fn reset_that_carries(&self) {
            let lock = self.lock();
            let hash: Option<String> = sqlx::query_scalar("SELECT lock_hash FROM password_vault")
                .fetch_one(&self.pool)
                .await
                .expect("hash");
            let theirs = Lock::new(self.pool.clone());
            theirs.open_default().await.expect("open");
            assert!(theirs.unlock(PIN).await.expect("unlock"));
            theirs.set(Some("9999".into()), Some(PIN.into()), Some("pin".into()), None).await.expect("their PIN");
            sqlx::query("UPDATE password_vault SET lock_hash = ?").bind(hash).execute(&self.pool).await.expect("hash");
            lock.refresh_after_sync().await;
            let status = lock.status().await;
            assert_eq!(status.vault, "mismatch");
            assert!(status.secrets_unread && status.reset_carries);
            lock.reset(PIN, false, |_| Box::pin(async { Ok(()) })).await.expect("the reset carries");
            assert!(!lock.status().await.has_recovery, "the new row has no second wrap");
        }

        /// The account of `npub` as the server answered it a while ago,
        /// kept in the box (`account::refresh`): `trusted` is its
        /// `recovery.configured`.
        async fn account_kept_of(&self, npub: &str, trusted: Option<bool>) {
            let kept = crate::account::KeptAccount {
                v: 1,
                npub: npub.to_string(),
                state: crate::api::AccountState::Paid,
                plan: "plus".into(),
                until: None,
                grace_until: None,
                limits: Default::default(),
                usage: None,
                last_seen_at: None,
                refreshed_at: 1,
                trusted,
                deal: None,
            };
            crate::account::write(self.boxed().as_ref(), &kept).await.expect("account");
        }

        /// [`Device::account_kept_of`] the identity of this device.
        async fn account_kept(&self, trusted: Option<bool>) {
            let me = self.signer.pubkey().await.expect("pubkey");
            self.account_kept_of(&me, trusted).await;
        }

        /// `lock_words` and `lock_words_wait` of `cloud_recovery_status`.
        async fn lock_words(&self) -> (&'static str, Option<&'static str>) {
            let status = cloud_recovery_status(self.handle.clone()).await.expect("status");
            (status.lock_words, status.lock_words_wait)
        }

        /// The first PIN, or another one in place of `current`, as the
        /// command `lock_set` sets it (crates/shell/src/lock.rs:
        /// `Lock::set`): the words of the lock it hands out, if any.
        async fn pin(&self, new: &str, current: Option<&str>) -> Option<String> {
            self.lock()
                .set(Some(new.into()), current.map(str::to_string), Some("pin".into()), None)
                .await
                .expect("the PIN is set")
        }

        /// The button «new recovery key» of the lock's settings
        /// (`lock_recovery_regenerate` → `Lock::recovery_regenerate`) is
        /// refused as `recovery_held`.
        async fn no_words_by_the_button(&self, pin: &str) {
            let refused = self.lock().recovery_regenerate(pin).await.expect_err("refused");
            assert!(matches!(refused, veydan_lock::Error::RecoveryHeld), "{refused}");
        }

        /// The row as a reset on another device left it and sync brought
        /// it: without a second wrap.
        async fn row_without_a_second_wrap(&self) {
            sqlx::query("UPDATE password_vault SET recovery_salt = NULL, recovery_wrapped_key = NULL")
                .execute(&self.pool)
                .await
                .expect("no second wrap");
        }
    }

    /// Review of pq/lock-rescue, rounds 5 (6) and 6 (1): a reset of the
    /// lock in a mismatch carries what a key at hand reads — the box
    /// `cloud` of the real lock among it — to a new key, whose row has no
    /// second wrap. Through the box of the lock the app runs, the command
    /// of the status and what the watcher does on `Event::Reset`: the key
    /// is still issued, the escrow is written again with the new key of
    /// the lock, and the second wrap is put back under the key the box
    /// carried — the words of the cloud open the lock again, and a change
    /// of the PIN issues no words of the lock's own (it did: new words on
    /// the screen, the escrow and the shares under the old ones, and a
    /// status that looked healthy). Round 8 (1), and round 7 of
    /// pq/recreate-fixes: not on a doubt — the storage host tells that
    /// the account holds this one escrow, and speaks for every host of
    /// its bucket; one that does not tell (vstore before 0.4.2), or that
    /// speaks for itself alone, leaves the wrap to wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_a_reset_that_carried_the_box_of_the_cloud_its_words_open_the_lock_and_no_others_are_issued() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let lock = d.lock();
        let issued = d.issue(PIN, false).await;
        let words = issued.words.clone();
        lock.recovery_check(&words).await.expect("the words open the lock");
        let (_, before) = lock.require_open().expect("open");
        // The vault id of the key of the lock the escrow carries.
        let escrow_of = || async {
            let rk = RecoveryKey::from_words(&words).expect("rk");
            let bytes = d.store.get(&rk.escrow_auth().expect("auth")).await.expect("get");
            let there = escrow::open(&rk, bytes).await.expect("open");
            there.lock.as_ref().map(|l| l.vault_id.clone())
        };
        assert_eq!(escrow_of().await, Some(before.clone()));

        d.reset_that_carries().await;
        let (_, after) = lock.require_open().expect("open");
        assert_ne!(after, before);
        assert!(lock.recovery_check(&words).await.is_err(), "the words do not open the lock yet");

        let status = cloud_recovery_status(d.handle.clone()).await.expect("status");
        assert!(status.issued, "the key came with the box");
        assert_eq!(status.generation, issued.generation);
        assert_eq!(status.lock_recovery_version, None);
        assert!(!status.escrow_unreadable && !status.escrow_blocked);

        // What `watch` does on `Event::Reset` (`refresh_escrow`), over the
        // same lock and its box.
        assert!(d.refresh().await, "written again");
        assert_eq!(escrow_of().await, Some(after));
        assert!(!d.refresh().await, "as written");
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 1);

        // And the other thing `watch` does on `Event::Reset`: the second
        // wrap, under the key the box carried — once the storage host
        // says that the account holds this one escrow. The PIN is changed
        // after it, and the lock issues no words of its own.
        *owned.inner.before_the_words.lock().expect("before_the_words") = true;
        assert!(!put_back(&d.handle).await.expect("asked"), "a host that does not tell what the account holds: a doubt");
        *owned.inner.before_the_words.lock().expect("before_the_words") = false;
        *owned.one_host.lock().expect("one_host") = true;
        assert!(!put_back(&d.handle).await.expect("asked"), "a host that speaks for itself alone: a doubt");
        assert!(!lock.status().await.has_recovery);
        *owned.one_host.lock().expect("one_host") = false;
        let asked = owned.inner.count("GET");
        assert!(put_back(&d.handle).await.expect("the second wrap"));
        assert!(owned.inner.count("GET") > asked, "the storage host was asked what the account holds");
        let shown = lock
            .set(Some("1357".into()), Some(PIN.into()), Some("pin".into()), None)
            .await
            .expect("a new PIN");
        assert_eq!(shown, None, "no words but those of the cloud");
        lock.recovery_check(&words).await.expect("the words of the cloud open the lock again");
        let status = cloud_recovery_status(d.handle.clone()).await.expect("status");
        assert!(status.issued);
        assert_eq!(status.lock_recovery_version, Some(2));
        assert!(!put_back(&d.handle).await.expect("once"), "a wrap in place is left alone");
        assert!(!d.refresh().await, "the key of the lock did not change");
        d.pool.close().await;
    }

    /// What is left alone: a device without a lock (its escrow says
    /// `lock: null`), a row that has a second wrap, and a row without one
    /// while a reissue is under way — the key in force is settled first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_wrap_is_not_put_back_without_a_lock_over_a_wrap_or_under_a_reissue() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), None).await;
        let (lock, boxed) = (d.lock(), d.boxed());
        assert!(!put_back(&d.handle).await.expect("no key in the box"));

        let issued = d.issue("", false).await;
        assert!(!lock.status().await.has_recovery);
        assert!(!put_back(&d.handle).await.expect("no lock"), "a device without a lock has no wrap to make");
        assert!(!lock.status().await.has_recovery);

        // The lock is set after the key of the cloud: it issues no words
        // of its own (the row says that the account holds its recovery,
        // path C of the fork of words), and its row waits for the wrap.
        assert_eq!(d.pin(PIN, None).await, None, "no words of the lock beside those of the account");
        assert!(!lock.status().await.has_recovery);

        // No second wrap, and a reissue under way.
        boxed.put(reissue::KEY_PENDING, b"{}").await.expect("pending");
        assert!(put_back(&d.handle).await.is_err(), "a mark that does not read stops it");
        let pending = serde_json::json!({
            "rk_hex": "00".repeat(16), "generation": 2, "address": "ab", "fingerprint": "f",
            "sealed_sha256": "s", "written_at": 0, "started_at": 0
        });
        boxed.put(reissue::KEY_PENDING, pending.to_string().as_bytes()).await.expect("pending");
        assert!(!put_back(&d.handle).await.expect("a reissue under way"));
        assert!(!lock.status().await.has_recovery);
        boxed.delete(reissue::KEY_PENDING).await.expect("settled");
        assert!(put_back(&d.handle).await.expect("put back"));
        lock.recovery_check(&issued.words).await.expect("the words of the cloud open the lock");
        assert!(!put_back(&d.handle).await.expect("a wrap in place"), "a wrap in place is left alone");
        lock.recovery_check(&issued.words).await.expect("the wrap is as it was");
        d.pool.close().await;
    }

    /// Review round 7 (major): the key leaves the box only with the
    /// account and the box is not synced, so a device keeps the words it
    /// had after another device issued new ones. Device A holds the old
    /// key, B the new; a reset leaves the row without a second wrap. A
    /// wrote the wrap under its retired key — retired paper opened the
    /// lock on every device the row reached, the words in force did not,
    /// and B, seeing a wrap, did nothing. A asks the account first: the
    /// escrow of its key is gone, and nothing is written. B's key is
    /// confirmed, and B puts the wrap back. Nothing either while the
    /// account cannot be asked, or when the look of A found its words
    /// replaced (`escrow::refresh` → `write_vanished`, the real path).
    ///
    /// Round 8 (1): a build before «one set of words per account» writes
    /// the escrow of A's words back, and the daily look of A, finding it
    /// standing, takes its mark back — the escrow answers and the state
    /// says nothing, yet the account holds two escrows. Neither device
    /// writes a wrap then: which words are in force is the person's to
    /// say (a reissue).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_whose_words_were_replaced_elsewhere_puts_no_wrap_back_and_the_one_in_force_does() {
        let owned = Arc::new(Owned::default());
        let a = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let b = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let old = a.issue(PIN, false).await;
        // B holds the same words, as after a restore with them, and
        // issues new ones: the escrow of the old ones is deleted.
        let (a_box, b_box) = (a.boxed(), b.boxed());
        let rk = escrow::load_rk(a_box.as_ref()).await.expect("box").expect("the key of A");
        let state = escrow::load_state(a_box.as_ref()).await.expect("box").expect("the state of A");
        escrow::save_rk(b_box.as_ref(), &rk, old.generation).await.expect("the key on B");
        escrow::save_state(b_box.as_ref(), &state).await.expect("the state on B");
        let new = b.issue(PIN, true).await;
        let old_address = escrow::address_of_key(&rk).expect("address");
        assert!(!owned.inner.objects.lock().expect("objects").contains_key(&old_address), "the old escrow is gone");

        // The reset, as each device has it: A by its own, B by sync.
        a.reset_that_carries().await;
        b.row_without_a_second_wrap().await;

        assert!(!put_back(&a.handle).await.expect("asked"), "the key of A is not in force");
        assert!(!a.lock().status().await.has_recovery, "nothing was written under retired words");

        // The account cannot be asked: nothing, and the next unlock asks again.
        *owned.inner.fail_read.lock().expect("fail_read") = true;
        assert!(put_back(&b.handle).await.is_err(), "unsure");
        assert!(!b.lock().status().await.has_recovery);
        *owned.inner.fail_read.lock().expect("fail_read") = false;
        assert!(put_back(&b.handle).await.expect("asked"), "the key of B is in force");
        b.lock().recovery_check(&new.words).await.expect("the words in force open the lock");
        assert!(b.lock().recovery_check(&old.words).await.is_err(), "the retired ones do not");

        // The look of A after its reset: its escrow is gone and another
        // one of the account stands — replaced, and nothing is written.
        assert!(!a.refresh().await, "not written back beside the one that replaced it");
        assert!(escrow::replaced_elsewhere(a_box.as_ref()).await.expect("box"), "the look says so");
        // An escrow stands at the address of A's key again: a build
        // before the words of a `PUT` writes one it finds gone. The state
        // of A still says «replaced»: nothing.
        let sealed = {
            let history = owned.inner.history.lock().expect("history");
            history.iter().rev().find(|(address, _)| *address == old_address).map(|(_, body)| body.clone()).expect("sealed")
        };
        a.store.put(&old_address, &sealed).await.expect("written back by an older build");
        let heads = owned.inner.count("HEAD");
        assert!(!put_back(&a.handle).await.expect("judged"), "replaced elsewhere");
        assert_eq!(owned.inner.count("HEAD"), heads, "not asked at all");

        // The daily look of A finds its escrow standing and takes the
        // mark back. The escrow answers, the state says nothing — and the
        // account holds two: no wrap, on either device.
        a.check().await;
        assert!(!escrow::replaced_elsewhere(a_box.as_ref()).await.expect("box"), "the mark is taken back");
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 2, "both stand");
        assert!(!put_back(&a.handle).await.expect("asked"), "two escrows: not the device's to say");
        assert!(!a.lock().status().await.has_recovery);
        assert!(owned.inner.count("HEAD") > heads, "the escrow of A answered");
        b.row_without_a_second_wrap().await;
        assert!(!put_back(&b.handle).await.expect("asked"), "nor the other device's");
        assert!(!b.lock().status().await.has_recovery);
        a.pool.close().await;
        b.pool.close().await;
    }

    /// Review round 7: another identity is imported on the device, and
    /// the box still holds the Recovery Key of the previous one (nothing
    /// clears it). The escrow of that key belongs to the previous npub:
    /// asked by the identity in use, vstore has nothing at the address,
    /// and no wrap is written under the words of another account. A state
    /// of the escrow that is of another key refuses without asking.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_key_of_another_identity_puts_no_wrap_back() {
        let owned = Arc::new(Owned::default());
        let first = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let issued = first.issue(PIN, false).await;
        first.row_without_a_second_wrap().await;

        // The same data file, the app signing as another identity.
        let lock = Lock::new(first.pool.clone());
        lock.open_default().await.expect("open");
        assert!(lock.unlock(PIN).await.expect("unlock"));
        let other = Device::over(first.pool.clone(), lock, &owned, signer([0x43; 32]), first.dir.clone());
        assert!(!put_back(&other.handle).await.expect("asked"), "not a key of this identity");
        assert!(!other.lock().status().await.has_recovery);
        let heads = owned.inner.count("HEAD");

        // The escrow the box remembers is of another key: not asked at all.
        let boxed = other.boxed();
        let state = escrow::load_state(boxed.as_ref()).await.expect("box").expect("state");
        let of_another = EscrowState { address: "ab".repeat(32), ..state.clone() };
        escrow::save_state(boxed.as_ref(), &of_another).await.expect("state");
        assert!(!put_back(&first.handle).await.expect("judged"), "the state is of another key");
        boxed.delete(escrow::KEY_ESCROW_STATE).await.expect("no state");
        assert!(!put_back(&first.handle).await.expect("judged"), "no state: never written or read here");
        assert_eq!(owned.inner.count("HEAD"), heads, "nothing was asked");

        // The identity of the key, and the state as it was: the wrap is put back.
        escrow::save_state(boxed.as_ref(), &state).await.expect("state");
        assert!(put_back(&first.handle).await.expect("asked"));
        first.lock().recovery_check(&issued.words).await.expect("the words open the lock");
        first.pool.close().await;
    }

    /// Review round 8 (1, 4): the old escrow of a reissue stands until
    /// its `DELETE` is answered (`reissue::retire`). The device that
    /// issued the words knows its older escrow still waits: no wrap
    /// (and the host, asked, names both). The hourly pass (`recovery::settle`) deletes it and
    /// puts the wrap back in the same run — the row would wait for the
    /// next unlock otherwise.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wrap_waits_for_the_old_escrow_of_a_reissue_to_go_and_the_hourly_pass_puts_it_back() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let old = d.issue(PIN, false).await;
        *owned.inner.fail_delete.lock().expect("fail_delete") = true;
        let new = d.issue(PIN, true).await;
        let boxed = d.boxed();
        let waiting = reissue::load_retired(boxed.as_ref()).await.expect("box");
        assert!(waiting.iter().any(|old| !old.deleted), "the old escrow was not deleted");
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 2, "both stand");

        // The row loses its second wrap (a reset on another device, by sync).
        d.row_without_a_second_wrap().await;
        assert!(!put_back(&d.handle).await.expect("asked"), "an older escrow of this device stands");
        assert!(!d.lock().status().await.has_recovery);

        // The pass while the storage still refuses the delete: nothing.
        let _ = crate::recovery::settle(&d.handle).await;
        assert!(!d.lock().status().await.has_recovery);

        // The storage is back: the pass deletes the old escrow and writes the wrap.
        *owned.inner.fail_delete.lock().expect("fail_delete") = false;
        crate::recovery::settle(&d.handle).await.expect("the pass");
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 1, "the old escrow is gone");
        assert!(d.lock().status().await.has_recovery, "put back by the pass");
        d.lock().recovery_check(&new.words).await.expect("the words in force open the lock");
        assert!(d.lock().recovery_check(&old.words).await.is_err(), "the retired ones do not");
        d.pool.close().await;
    }

    /// Review round 8 (5), on the tree with «one set of words per
    /// account»: through the commands of the app. Words issued anew wait
    /// for the person's word with the wrap of the lock made for the key
    /// row of then (`recovery_store_wrap_v2`, by its vault id). A reset
    /// that carries the box makes another key row, without a second wrap:
    /// the put-back waits behind the words that wait — no wrap under the
    /// old words, nothing asked of the storage — and the confirmation,
    /// whose wrap is of a row that is gone, asks the secret of the lock
    /// once more and ends under the new words. Given up instead, the old
    /// words stay in force and the pass puts their wrap back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_wait_keep_the_wrap_from_being_put_back_and_their_confirmation_ends_after_a_reset() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let (lock, boxed) = (d.lock(), d.boxed());
        let first = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(first.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        lock.recovery_check(&first.words).await.expect("the first words open the lock");

        for confirmed in [false, true] {
            let shown = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
            let row = d.vault_id().await;
            let pending = reissue::load_pending(boxed.as_ref()).await.expect("box").expect("words wait");
            assert_eq!(pending.wrap.as_ref().map(|w| w.vault_id.clone()), Some(row.clone()), "the wrap is of this key row");

            d.reset_that_carries().await;
            assert_ne!(d.vault_id().await, row, "another key row");
            assert!(reissue::load_pending(boxed.as_ref()).await.expect("box").is_some(), "the words came with the box");
            let heads = owned.inner.count("HEAD");
            assert!(!put_back(&d.handle).await.expect("judged"), "words wait: the key in force is settled first");
            assert!(!lock.status().await.has_recovery);
            assert_eq!(owned.inner.count("HEAD"), heads, "nothing was asked");

            if confirmed {
                // The wrap the words were shown with is of a row that is gone.
                let asked = cloud_recovery_key_confirm(shown.token.clone(), None, d.handle.clone()).await.err().map(|e| e.code);
                assert_eq!(asked.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
                assert!(!lock.status().await.has_recovery, "the row is as the reset left it");
                assert!(!put_back(&d.handle).await.expect("judged"), "the confirmation is under way");
                assert!(!lock.status().await.has_recovery);
                cloud_recovery_key_confirm(shown.token.clone(), Some(PIN.into()), d.handle.clone()).await.expect("confirmed");
                lock.recovery_check(&shown.words).await.expect("the new words open the lock");
                assert!(lock.recovery_check(&first.words).await.is_err(), "the old ones do not");
                assert!(reissue::load_pending(boxed.as_ref()).await.expect("box").is_none(), "ended");
                assert!(!put_back(&d.handle).await.expect("judged"), "a wrap in place");
                lock.recovery_check(&shown.words).await.expect("as the confirmation left it");
            } else {
                // Given up: the old words are in force, and the pass —
                // the escrow of the others deleted, the one left named
                // by the host — puts their wrap back.
                cloud_recovery_key_cancel(Some(shown.token.clone()), d.handle.clone()).await.expect("given up");
                crate::recovery::settle(&d.handle).await.expect("the pass");
                assert_eq!(owned.inner.objects.lock().expect("objects").len(), 1, "the escrow of the words given up is gone");
                lock.recovery_check(&first.words).await.expect("the words in force open the lock again");
                assert!(lock.recovery_check(&shown.words).await.is_err(), "the ones given up do not");
            }
        }
        d.pool.close().await;
    }

    // ── One set of words per account (the fork of words, 2026-12-07) ────────
    //
    // The lock issued words of its own wherever its row had no second
    // wrap while the account had words: two sets, one opening the lock
    // and not the account, under a status that looked healthy. Each test
    // is a path to that, through the commands of the module
    // (`cloud_recovery_key_*`, `cloud_recovery_status`), the pass the
    // watcher runs (`settle` on `Event::Unlocked` and `Event::Reset`,
    // `follow` on `Event::Changed`) and the lock as `lock_set` and
    // `lock_recovery_regenerate` call it. Paths D and F are also told in
    // crates/shell/src/lock.rs and crates/sync-host/src/system.rs, path G
    // in tests/restore_order.rs.

    /// Path C: the words of the account are issued on a device without
    /// a lock, and the PIN is set later. The lock issued its own 12
    /// words then (its row had no wrap, and nothing said the account had
    /// words). The confirmation of the words tells the row, the first
    /// PIN hands out none, and the pass of the unlock wraps the key of
    /// the account around the lock: its words open it. Words that only
    /// wait are not the account's yet (path H, left as it is: a lock set
    /// in that window gets words of its own, and the confirmation puts
    /// the wrap of the account in their place).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lock_set_after_the_words_of_an_account_without_one_issues_none_and_gets_their_wrap() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), None).await;
        let lock = d.lock();
        let shown = cloud_recovery_key_show_once(None, None, None, None, d.handle.clone()).await.expect("shown");
        assert!(!lock.recovery_held().await.expect("row"), "words that wait are not the account's yet");
        cloud_recovery_key_confirm(shown.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        assert!(lock.recovery_held().await.expect("row"), "the row says that the account holds the recovery");
        assert_eq!(d.lock_words().await, ("no_lock", None));

        assert_eq!(d.pin(PIN, None).await, None, "no words of the lock beside those of the account");
        assert!(!lock.status().await.has_recovery);
        d.no_words_by_the_button(PIN).await;
        assert_eq!(d.lock_words().await, ("none", None), "the wrap is on its way");
        // What `watch` does on the `Event::Unlocked` of that `set`.
        settle(&d.handle).await;
        lock.recovery_check(&shown.words).await.expect("the words of the account open the lock");
        assert_eq!(d.lock_words().await, ("under", None));
        assert_eq!(cloud_recovery_status(d.handle.clone()).await.expect("status").lock_recovery_version, Some(2));
        d.pool.close().await;
    }

    /// Review of pq/fork, round 2 (4): the lock was set before the
    /// account had words — it issued its own —, then turned off: the row
    /// keeps the second wrap. The words of the account are issued without
    /// a lock, where step 6 only told the row who holds its recovery, and
    /// the lock set again opened with the words of before: `other`, and a
    /// second reissue to heal it. Step 6 without a lock drops a second
    /// wrap that is not under the new key: the lock set later gets the
    /// wrap of the account's key, and the old words open nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_words_of_an_account_issued_with_the_lock_off_leave_no_wrap_of_other_words_in_its_row() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), None).await;
        let lock = d.lock();
        let own = d.pin(PIN, None).await.expect("the words of the lock: the account has none yet");
        lock.set(None, Some(PIN.into()), None, None).await.expect("the lock is turned off");
        assert!(lock.has_recovery().await.expect("row"), "the row keeps the second wrap");

        let shown = cloud_recovery_key_show_once(None, None, None, None, d.handle.clone()).await.expect("shown");
        assert!(lock.has_recovery().await.expect("row"), "words that wait change nothing");
        cloud_recovery_key_confirm(shown.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        assert!(lock.recovery_held().await.expect("row"));
        assert!(!lock.has_recovery().await.expect("row"), "the wrap under the words of before went");
        assert_eq!(d.lock_words().await, ("no_lock", None));

        assert_eq!(d.pin(PIN, None).await, None, "no words of the lock beside those of the account");
        // What `watch` does on the `Event::Unlocked` of that `set`.
        settle(&d.handle).await;
        lock.recovery_check(&shown.words).await.expect("the words of the account open the lock");
        assert!(matches!(lock.recovery_check(&own).await, Err(veydan_lock::Error::RecoveryInvalid)), "and no others");
        assert_eq!(d.lock_words().await, ("under", None));

        // New words with the lock off again: the wrap under the ones they
        // replace goes too.
        lock.set(None, Some(PIN.into()), None, None).await.expect("off");
        let anew = cloud_recovery_key_reissue(None, None, None, None, d.handle.clone()).await.expect("reissued");
        cloud_recovery_key_confirm(anew.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        assert!(!lock.has_recovery().await.expect("row"), "retired words open no lock set later");
        assert_eq!(d.pin(PIN, None).await, None);
        settle(&d.handle).await;
        lock.recovery_check(&anew.words).await.expect("the words in force open the lock");
        assert!(matches!(lock.recovery_check(&shown.words).await, Err(veydan_lock::Error::RecoveryInvalid)));
        assert_eq!(d.lock_words().await, ("under", None));
        d.pool.close().await;
    }

    /// Path A: a reset carried the box to a new key row, without a
    /// second wrap, and the PIN is changed before the put-back wrote the
    /// wrap — the storage does not answer. The lock issued its own words
    /// at that change. The new row says what the old one said, the change
    /// of the PIN hands out no words, the status says that the wrap waits
    /// for the storage, and the next pass writes it under the key of the
    /// account.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pin_changed_before_the_wrap_is_put_back_issues_no_words_and_the_wrap_comes_after() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let lock = d.lock();
        let shown = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        assert_eq!(d.lock_words().await, ("under", None), "said when the confirmation returns");

        d.reset_that_carries().await;
        assert!(lock.recovery_held().await.expect("row"), "the new row says it as the old one did");
        *owned.inner.fail_read.lock().expect("fail_read") = true;
        settle(&d.handle).await;
        assert!(!lock.status().await.has_recovery, "the storage did not answer: nothing is written");
        assert_eq!(d.lock_words().await, ("none", Some(WAIT_OFFLINE)));

        assert_eq!(d.pin("1357", Some(PIN)).await, None, "no words of the lock in the gap");
        assert!(!lock.status().await.has_recovery);
        d.no_words_by_the_button("1357").await;

        *owned.inner.fail_read.lock().expect("fail_read") = false;
        settle(&d.handle).await;
        lock.recovery_check(&shown.words).await.expect("the words of the account open the lock again");
        assert_eq!(d.lock_words().await, ("under", None));
        d.pool.close().await;
    }

    /// Path B: new words wait for the person's word, a reset leaves the
    /// row without a second wrap, and the put-back waits behind them —
    /// for as long as they wait. The lock issued its own words at the
    /// next change of the PIN. It hands out none, the status says what
    /// the wrap waits for, and the person's word ends it: the new words
    /// open the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_wait_leave_the_lock_without_words_of_its_own_until_the_persons_word() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let lock = d.lock();
        let first = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(first.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        let anew = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
        assert_eq!(d.lock_words().await, ("under", None), "the words in force are the first ones");

        d.reset_that_carries().await;
        settle(&d.handle).await;
        assert!(!lock.status().await.has_recovery, "words wait: the key in force is settled first");
        assert_eq!(d.lock_words().await, ("none", Some(WAIT_WORDS)));
        assert_eq!(d.pin("1357", Some(PIN)).await, None, "no words of the lock while those of the account wait");
        d.no_words_by_the_button("1357").await;
        settle(&d.handle).await;
        assert!(!lock.status().await.has_recovery);

        // The wrap the words were shown with is of a row that is gone:
        // the secret of the lock is asked once more.
        let asked = cloud_recovery_key_confirm(anew.token.clone(), None, d.handle.clone()).await.err().map(|e| e.code);
        assert_eq!(asked.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
        cloud_recovery_key_confirm(anew.token.clone(), Some("1357".into()), d.handle.clone()).await.expect("confirmed");
        lock.recovery_check(&anew.words).await.expect("the new words open the lock");
        assert!(lock.recovery_check(&first.words).await.is_err(), "the old ones do not");
        assert_eq!(d.lock_words().await, ("under", None));
        d.pool.close().await;
    }

    /// Path E: a device that holds no Recovery Key — the words were
    /// issued on another one, or an ordinary reset emptied its box. Its
    /// put-back has nothing to write, and the lock issued its own words
    /// at the next change of the PIN. The row that sync brought says that
    /// the account holds the recovery (the journey of the column:
    /// crates/sync-host/src/system.rs), and the lock issues none; the
    /// status says that the wrap is another device's to write. Where the
    /// row says nothing yet, the account of the signing identity kept in
    /// the box does, when it names a recovery (`recovery.configured`); an
    /// account that names none, and the account of another identity, do
    /// not — the lock keeps its own words there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_the_key_issues_no_words_of_the_lock_while_the_account_has_its_own() {
        let owned = Arc::new(Owned::default());
        let me = signer([0x42; 32]);

        // The row as sync brought it after a reset on the device of the
        // words: the account holds the recovery, and no second wrap.
        let b = Device::new(&owned, me.clone(), Some(PIN)).await;
        sqlx::query("UPDATE password_vault SET recovery_holder = 1, recovery_salt = NULL, recovery_wrapped_key = NULL")
            .execute(&b.pool)
            .await
            .expect("the row of sync");
        b.lock().refresh_after_sync().await;
        settle(&b.handle).await;
        assert!(!b.lock().status().await.has_recovery, "no key here: nothing to write");
        assert_eq!(b.lock_words().await, ("none", Some(WAIT_NO_KEY)));
        assert_eq!(b.pin("1357", Some(PIN)).await, None, "no words of the lock on a device without the key");
        b.no_words_by_the_button("1357").await;
        assert!(!b.lock().status().await.has_recovery);

        // A row that says nothing, and the account of this identity
        // names a recovery: the lock is told.
        let c = Device::new(&owned, me.clone(), None).await;
        c.account_kept(Some(true)).await;
        assert!(!c.lock().recovery_held().await.expect("row"));
        settle(&c.handle).await;
        assert!(!c.lock().recovery_held().await.expect("row"), "not before the server says that the account stands");
        owned.account_of(&me, true).await;
        settle(&c.handle).await;
        assert!(c.lock().recovery_held().await.expect("row"), "the account names a recovery");
        // A held row whose account the box keeps asks nobody at an unlock.
        let asks = *owned.account_asks.lock().expect("account_asks");
        settle(&c.handle).await;
        follow(&c.handle).await;
        assert_eq!(*owned.account_asks.lock().expect("account_asks"), asks);
        assert_eq!(c.pin(PIN, None).await, None);
        assert_eq!(c.lock_words().await, ("none", Some(WAIT_NO_KEY)));

        // The device without the key learns that the account is gone
        // (its card was missed, the daily refresh erased the account
        // kept in the box), and no release can come by sync: its row is
        // let go of, and the lock issues its own words again. A server
        // that cannot be asked changes nothing, and an account that
        // stands is kept by its answer and the row with it.
        let g = Device::new(&owned, me.clone(), Some(PIN)).await;
        sqlx::query("UPDATE password_vault SET recovery_holder = 1, recovery_salt = NULL, recovery_wrapped_key = NULL")
            .execute(&g.pool)
            .await
            .expect("the row of sync");
        g.lock().refresh_after_sync().await;
        settle(&g.handle).await;
        assert!(g.lock().recovery_held().await.expect("row"), "the account stands");
        assert!(crate::account::read(g.boxed().as_ref()).await.expect("box").is_some(), "kept by its answer");
        crate::account::erase(g.boxed().as_ref()).await.expect("no account kept");
        *owned.accounts.lock().expect("accounts") = None;
        settle(&g.handle).await;
        assert!(g.lock().recovery_held().await.expect("row"), "nothing on a server that does not answer");
        owned.account_gone(&me).await;
        settle(&g.handle).await;
        assert!(!g.lock().recovery_held().await.expect("row"), "the account is gone: the row is let go of");
        let own = g.pin("1357", Some(PIN)).await.expect("the words of the lock again");
        g.lock().recovery_check(&own).await.expect("they open it");
        // Said once (round 4, B1): a row another device holds after that
        // is not asked about and not let go of again.
        let asks = *owned.account_asks.lock().expect("account_asks");
        g.lock().recovery_hold().await.expect("the row of sync, held by another device");
        settle(&g.handle).await;
        assert!(g.lock().recovery_held().await.expect("row"), "not let go of twice");
        assert_eq!(*owned.account_asks.lock().expect("account_asks"), asks, "nor asked about");
        // Until this device says itself that the account holds the
        // recovery: the account is there again and names one.
        g.lock().recovery_release().await.expect("the row of sync");
        owned.account_of(&me, true).await;
        g.account_kept(Some(true)).await;
        settle(&g.handle).await;
        assert!(g.lock().recovery_held().await.expect("row"), "held by this device");
        crate::account::erase(g.boxed().as_ref()).await.expect("no account kept");
        owned.account_gone(&me).await;
        settle(&g.handle).await;
        assert!(!g.lock().recovery_held().await.expect("row"), "gone again: said again");
        // And until it issues the words of the account itself.
        g.lock().recovery_hold().await.expect("the row of sync");
        owned.account_of(&me, false).await;
        let shown = cloud_recovery_key_show_once(Some("1357".into()), None, None, None, g.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, g.handle.clone()).await.expect("confirmed");
        crate::account::erase(g.boxed().as_ref()).await.expect("no account kept");
        owned.account_gone(&me).await;
        settle(&g.handle).await;
        assert!(!g.lock().recovery_held().await.expect("row"), "the words issued here ended what was said before");
        g.pool.close().await;
        // What the box says of another identity (the one before a key
        // was imported) says nothing of the one that signs.
        let h = Device::new(&owned, me.clone(), Some(PIN)).await;
        let before = signer([0x43; 32]).pubkey().await.expect("pubkey");
        save_json(h.boxed().as_ref(), KEY_GONE, &Gone { npub: before.clone() }).await.expect("said for another identity");
        h.lock().recovery_hold().await.expect("the row of sync");
        settle(&h.handle).await;
        assert!(!h.lock().recovery_held().await.expect("row"), "the account of this identity is gone: said");
        h.pool.close().await;
        // Round 5: the account was gone (said), came back with its words
        // issued on another device — the row comes held, the box keeps
        // the account, this device holds nothing itself — and went again,
        // its card missed. What was said of the first time is over with
        // the account the box kept since: the row is let go of again.
        let i = Device::new(&owned, me.clone(), Some(PIN)).await;
        i.lock().recovery_hold().await.expect("the row of sync");
        settle(&i.handle).await;
        assert!(!i.lock().recovery_held().await.expect("row"), "gone: said once");
        i.lock().recovery_hold().await.expect("the row of sync, held by the device that issued the words");
        owned.account_of(&me, true).await;
        i.account_kept(Some(true)).await;
        settle(&i.handle).await;
        assert!(i.lock().recovery_held().await.expect("row"));
        crate::account::erase(i.boxed().as_ref()).await.expect("the daily refresh: no account kept");
        owned.account_gone(&me).await;
        settle(&i.handle).await;
        assert!(!i.lock().recovery_held().await.expect("row"), "gone a second time: said again");
        // The account of another identity in the box ends nothing said
        // of this one (B1 stays closed).
        i.lock().recovery_hold().await.expect("the row of sync");
        i.account_kept_of(&before, Some(true)).await;
        settle(&i.handle).await;
        crate::account::erase(i.boxed().as_ref()).await.expect("no account kept");
        settle(&i.handle).await;
        assert!(i.lock().recovery_held().await.expect("row"), "not let go of twice");
        i.pool.close().await;
        owned.account_of(&me, true).await;

        // An account that names none: the lock keeps its own words.
        let e = Device::new(&owned, me.clone(), None).await;
        owned.account_of(&me, false).await;
        e.account_kept(Some(false)).await;
        settle(&e.handle).await;
        assert!(!e.lock().recovery_held().await.expect("row"));
        let own = e.pin(PIN, None).await.expect("the words of the lock");
        e.lock().recovery_check(&own).await.expect("they open it");

        // The account of another identity, kept from before a key was
        // imported: it says nothing of this one.
        let f = Device::new(&owned, me, None).await;
        let other = signer([0x43; 32]).pubkey().await.expect("pubkey");
        f.account_kept_of(&other, Some(true)).await;
        settle(&f.handle).await;
        assert!(!f.lock().recovery_held().await.expect("row"));
        assert!(f.pin(PIN, None).await.is_some(), "the words of the lock");
        for device in [&b, &c, &e, &f] {
            device.pool.close().await;
        }
    }

    /// A fork made before the row said who holds its recovery: the
    /// account has its words, and the lock is under 12 words of its own.
    /// Nothing is taken from the person: both sets open what they opened.
    /// The pass finds the key of the box to be the identity's — the box
    /// keeps its account and the storage answers it for the escrow, not
    /// on the kept account alone —, tells the row, and the status names
    /// the fork (`other`); the lock issues no further words. The heal is
    /// the reissue of the words of the account, on the person's word:
    /// after it one set opens the lock and the account, and the old words
    /// of both open nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lock_under_its_own_words_beside_the_accounts_is_named_and_a_reissue_makes_them_one() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), None).await;
        let (lock, boxed) = (d.lock(), d.boxed());
        let cloud = cloud_recovery_key_show_once(None, None, None, None, d.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(cloud.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        // As a build before this one left it: the row says nothing, the
        // box does not say whose its key is — and the lock set after the
        // words of the account issued its own.
        assert!(lock.recovery_release().await.expect("as before"));
        boxed.delete(KEY_HOLDER).await.expect("as before");
        let own = d.pin(PIN, None).await.expect("the fork: words of the lock beside those of the account");

        // Nothing says whose the key is: no account in the box.
        settle(&d.handle).await;
        assert!(!lock.recovery_held().await.expect("row"));
        assert_eq!(d.lock_words().await, ("unknown", None));
        // The account of this identity, and a storage that does not
        // answer: not on the word of the kept account alone.
        d.account_kept(None).await;
        *owned.inner.fail_read.lock().expect("fail_read") = true;
        settle(&d.handle).await;
        assert!(!lock.recovery_held().await.expect("row"));
        *owned.inner.fail_read.lock().expect("fail_read") = false;
        let heads = owned.inner.count("HEAD");
        settle(&d.handle).await;
        assert!(owned.inner.count("HEAD") > heads, "the storage was asked for the escrow of the key");
        assert!(!lock.recovery_held().await.expect("row"), "nor before the server says that the account stands");
        owned.account_of(&d.signer, false).await;
        settle(&d.handle).await;
        assert!(lock.recovery_held().await.expect("row"), "the key is this identity's: the row is told");
        lock.recovery_check(&own).await.expect("the wrap is not touched");
        assert!(lock.recovery_check(&cloud.words).await.is_err());
        assert_eq!(d.lock_words().await, ("other", None), "the fork is named");

        // No further words of the lock; what opened it keeps opening it.
        assert_eq!(d.pin("1357", Some(PIN)).await, None);
        d.no_words_by_the_button("1357").await;
        lock.recovery_check(&own).await.expect("as before");
        let asked = owned.inner.count("HEAD");
        settle(&d.handle).await;
        assert_eq!(d.lock_words().await, ("other", None));
        assert_eq!(owned.inner.count("HEAD"), asked, "judged once per wrap and key");

        // The heal: new words of the account, on the person's word.
        let anew = cloud_recovery_key_reissue(Some("1357".into()), None, None, None, d.handle.clone()).await.expect("shown");
        lock.recovery_check(&own).await.expect("until the person's word, nothing changes");
        assert_eq!(d.lock_words().await, ("other", None));
        cloud_recovery_key_confirm(anew.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        lock.recovery_check(&anew.words).await.expect("one set of words opens the lock");
        assert!(lock.recovery_check(&own).await.is_err(), "the words of the lock are retired");
        assert!(lock.recovery_check(&cloud.words).await.is_err(), "and the old ones of the account");
        assert_eq!(d.lock_words().await, ("under", None));
        d.pool.close().await;
    }

    /// Row 168 of the plan: the account holds the escrow of other words
    /// beside the one of this key — words of a build before «one set of
    /// words per account» written back, or words that wait on another
    /// device. The put-back stops at [`alone`], and the status says why
    /// (`other_escrow`), not `not_confirmed`: the way on is new words on
    /// the person's word, which replace every other set, and the wrap
    /// comes with them — through the commands the screen calls: the
    /// reissue refused beside two escrows (`escrow_full`), then sent
    /// `anyway`. A host that speaks for itself alone is a doubt, and an
    /// older escrow of this device that waits for its `DELETE` is the
    /// hourly pass's to delete: both stay `not_confirmed`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_escrow_beside_the_words_is_named_and_new_words_put_the_wrap_back() {
        let owned = Arc::new(Owned::default());
        let a = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let b = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let old = a.issue(PIN, false).await;
        // B holds the same words, as after a restore with them, and issues
        // new ones: the escrow of the old ones is deleted.
        let (a_box, b_box) = (a.boxed(), b.boxed());
        let rk = escrow::load_rk(a_box.as_ref()).await.expect("box").expect("the key of A");
        let state = escrow::load_state(a_box.as_ref()).await.expect("box").expect("the state of A");
        escrow::save_rk(b_box.as_ref(), &rk, old.generation).await.expect("the key on B");
        escrow::save_state(b_box.as_ref(), &state).await.expect("the state on B");
        let new = b.issue(PIN, true).await;
        let old_address = escrow::address_of_key(&rk).expect("address");
        // A build before «one set of words per account» writes the escrow
        // of A's words back, and the daily look of A takes its mark back.
        let sealed = {
            let history = owned.inner.history.lock().expect("history");
            history.iter().rev().find(|(address, _)| *address == old_address).map(|(_, body)| body.clone()).expect("sealed")
        };
        a.store.put(&old_address, &sealed).await.expect("written back by an older build");
        a.check().await;
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 2, "both stand");
        a.row_without_a_second_wrap().await;
        b.row_without_a_second_wrap().await;

        for d in [&a, &b] {
            settle(&d.handle).await;
            assert!(!d.lock().status().await.has_recovery, "two escrows: not the device's to say");
            assert_eq!(d.lock_words().await, ("none", Some(WAIT_OTHER_ESCROW)));
        }
        *owned.one_host.lock().expect("one_host") = true;
        settle(&b.handle).await;
        assert_eq!(b.lock_words().await, ("none", Some(WAIT_NOT_CONFIRMED)), "a doubt is no other escrow");
        *owned.one_host.lock().expect("one_host") = false;

        // The way on the screen offers: new words, refused beside the two,
        // then on the person's word to issue anew.
        let full = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, b.handle.clone()).await.expect_err("two stand");
        assert_eq!(full.code, escrow::words::ESCROW_FULL);
        let anew = cloud_recovery_key_reissue(Some(PIN.into()), Some(true), None, None, b.handle.clone()).await.expect("issued anew");
        cloud_recovery_key_confirm(anew.token.clone(), None, b.handle.clone()).await.expect("confirmed");
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 1, "one set of words");
        b.lock().recovery_check(&anew.words).await.expect("the new words open the lock");
        assert!(b.lock().recovery_check(&new.words).await.is_err());
        assert!(b.lock().recovery_check(&old.words).await.is_err());
        assert_eq!(b.lock_words().await, ("under", None));
        a.pool.close().await;
        b.pool.close().await;
    }

    /// Row 168: an older escrow of this device that waits for its `DELETE`
    /// stands beside the one in force too, and it is not another set:
    /// the hourly pass deletes it and puts the wrap back by itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_escrow_of_this_device_waiting_for_its_delete_is_not_called_another_set() {
        let owned = Arc::new(Owned::default());
        let d = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        d.issue(PIN, false).await;
        *owned.inner.fail_delete.lock().expect("fail_delete") = true;
        d.issue(PIN, true).await;
        assert_eq!(owned.inner.objects.lock().expect("objects").len(), 2, "both stand");
        d.row_without_a_second_wrap().await;
        settle(&d.handle).await;
        assert_eq!(d.lock_words().await, ("none", Some(WAIT_NOT_CONFIRMED)));
        *owned.inner.fail_delete.lock().expect("fail_delete") = false;
        crate::recovery::settle(&d.handle).await.expect("the pass");
        assert_eq!(d.lock_words().await, ("under", None));
        d.pool.close().await;
    }

    /// The states a cycle of sync finds: the lock of the device.
    struct OfDevice<'a>(&'a Lock);

    impl veydan_sync_host::States for OfDevice<'_> {
        fn state(&self, ty: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
            (ty == std::any::TypeId::of::<Lock>()).then_some(self.0 as _)
        }
    }

    const SYNCED: &[&str] = &["password_vault", "setting", "label"];
    const PLAN: veydan_sync_host::Plan = veydan_sync_host::Plan {
        collect: &[veydan_sync_host::Step::rows("rows", None, "app", SYNCED)],
        apply: &[veydan_sync_host::Step::rows("rows", None, "app", SYNCED)],
        late: &[],
    };

    /// A device whose key row goes through whole cycles of sync
    /// (`veydan_sync_host::cycle`, what the app runs) over a folder vault.
    struct Syncing {
        device: Device,
        sync: veydan_sync_host::SyncManager,
    }

    impl Syncing {
        async fn new(owned: &Arc<Owned>, signer: Arc<dyn Signer>, folder: &std::path::Path, vault_id: &str, vmk: &veydan_sync::Vmk) -> Self {
            let dir = Arc::new(tempfile::tempdir().expect("dir"));
            let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
            let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, veydan_sync_host::SCHEMA, schema])
                .await
                .expect("db");
            let lock = Lock::new(pool.clone());
            lock.open_default().await.expect("open");
            let cfg = veydan_sync_host::SyncConfig {
                enabled: true,
                backend: "folder".into(),
                folder_path: folder.to_string_lossy().into_owned(),
                ..veydan_sync_host::SyncConfig::default()
            };
            veydan_sync_host::config::save_config(&pool, &cfg).await.expect("config");
            let sync = veydan_sync_host::SyncManager::new(veydan_sync_host::Registry::new().finish(&PLAN).expect("registry"));
            sync.mark_ready();
            veydan_sync_host::join::bind(&pool, sync.registry(), vault_id, vmk).await.expect("bound");
            Self { device: Device::over(pool, lock, owned, signer, dir), sync }
        }

        async fn cycle(&self) {
            let lock = self.device.lock();
            let core = self.device.handle.state::<Core>();
            veydan_sync_host::cycle(veydan_sync_host::Host::States(&OfDevice(lock.inner())), core.inner(), &self.sync)
                .await
                .expect("a cycle");
        }

        /// The op the key row stands at.
        async fn head(&self) -> Option<veydan_sync::Hlc> {
            veydan_sync_host::state::load_row_state(&self.device.pool, veydan_sync_host::VAULT_KEY_ENTITY, veydan_lock::ROW_ID)
                .await
                .expect("state")
                .and_then(|state| state.head_hlc)
        }
    }

    /// Review of pq/fork, round 4 (B1): two devices of one vault sign as
    /// two identities — X as one without an account of the cloud, Y as
    /// the one whose account has the words. Y tells the row that the
    /// account holds its recovery; X, whose box keeps no account, asks,
    /// hears `not_activated` and lets the row go; Y holds it again; X
    /// lets it go again — an op in the log and a request each round, for
    /// good, and while the row says 0 a change of the lock issues words
    /// of its own. X says so once: what its identity has not, it does
    /// not say again of a row another device holds. Through whole cycles
    /// of sync and the pass the watcher runs on `Changed`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_identities_over_one_key_row_do_not_write_it_in_turns() {
        let owned = Arc::new(Owned::default());
        let (ix, iy) = (signer([0x41; 32]), signer([0x42; 32]));
        owned.account_of(&iy, false).await;
        let folder = tempfile::tempdir().expect("folder");
        let (engine, vmk) =
            veydan_sync::Engine::create(Box::new(veydan_sync::LocalDir::new(folder.path())), "of the vault", "maker")
                .await
                .expect("vault");
        let vault_id = engine.vault_id().to_string();
        let x = Syncing::new(&owned, ix, folder.path(), &vault_id, &vmk).await;
        x.device.lock().ensure_key().await.expect("the key row");
        x.cycle().await;
        x.cycle().await;
        let y = Syncing::new(&owned, iy, folder.path(), &vault_id, &vmk).await;
        y.cycle().await;
        y.cycle().await;
        assert_eq!(x.device.vault_id().await, y.device.vault_id().await, "one key row");

        // The words of the account of Y, issued without a lock: the row
        // says who holds its recovery, and the word reaches X.
        let shown = cloud_recovery_key_show_once(None, None, None, None, y.device.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, y.device.handle.clone()).await.expect("confirmed");
        assert!(y.device.lock().recovery_held().await.expect("row"));
        y.cycle().await;
        x.cycle().await;
        assert!(x.device.lock().recovery_held().await.expect("row"), "the word of Y, on X");

        // What `watch` does on the `Changed` of a synced row, and the
        // cycles between the two devices, round after round.
        let mut rounds = Vec::new();
        for _ in 0..4 {
            follow(&x.device.handle).await;
            x.cycle().await;
            y.cycle().await;
            follow(&y.device.handle).await;
            y.cycle().await;
            x.cycle().await;
            rounds.push((x.head().await, y.head().await, *owned.account_asks.lock().expect("account_asks")));
        }
        assert!(x.device.lock().recovery_held().await.expect("row"), "the account of Y holds the recovery");
        assert!(y.device.lock().recovery_held().await.expect("row"));
        for round in &rounds[1..] {
            assert_eq!(round, &rounds[0], "no op and no request after the first round");
        }
        for device in [&x, &y] {
            device.device.pool.close().await;
        }
    }

    /// Review of pq/fork, round 2 (2): the account is deleted on device A,
    /// which lets go of its lock; device B misses the card of the bot and
    /// keeps the key in its box. B told its row again that the account
    /// holds the recovery — the key was there —, the row went back to A,
    /// and a lock set on A after that had no recovery at all: no words of
    /// its own, the button refused, no key anywhere for a wrap. B asks the
    /// server before it says so: the account is gone, the row stays let
    /// go of, and the lock issues its own words again. A row B still held
    /// when it learns that the account is gone (the answer erased the
    /// account kept in the box) is let go of by the pass. A server that
    /// cannot be asked changes nothing either way. The key stays in the
    /// box: no pass wraps a lock under it (its escrow is gone).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_account_deleted_on_another_device_is_not_held_again_by_the_one_that_missed_it() {
        let owned = Arc::new(Owned::default());
        let me = signer([0x42; 32]);
        owned.account_of(&me, false).await;
        let b = Device::new(&owned, me.clone(), Some(PIN)).await;
        let (lock, boxed) = (b.lock(), b.boxed());
        let shown = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, b.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, b.handle.clone()).await.expect("confirmed");
        b.account_kept(Some(false)).await;
        assert!(lock.recovery_held().await.expect("row"));

        // A deleted the account: the escrow went with it, and the row of
        // A, let go of (`delete::unbind`), came to B by sync.
        owned.account_gone(&me).await;
        owned.inner.objects.lock().expect("objects").clear();
        owned.owners.lock().expect("owners").clear();
        sqlx::query("UPDATE password_vault SET recovery_holder = 0").execute(&b.pool).await.expect("the row of sync");
        lock.refresh_after_sync().await;
        // What `watch` does on `Event::Changed`, and at the next unlock.
        follow(&b.handle).await;
        settle(&b.handle).await;
        assert!(!lock.recovery_held().await.expect("row"), "not held again for an account that is gone");
        assert_eq!(crate::account::read(boxed.as_ref()).await.expect("box"), None, "the answer was kept");
        assert!(escrow::load_rk(boxed.as_ref()).await.expect("box").is_some(), "the key stays in the box");
        // And is of no account: the server is not asked at every pass.
        assert_eq!(load_json::<Holder>(boxed.as_ref(), KEY_HOLDER).await.expect("box"), None);
        *owned.accounts.lock().expect("accounts") = Some(HashMap::from([(me.pubkey().await.expect("pubkey"), false)]));
        follow(&b.handle).await;
        assert!(!lock.recovery_held().await.expect("row"), "the key of an account that is gone holds no row of a new one");
        owned.account_gone(&me).await;
        lock.recovery_check(&shown.words).await.expect("the wrap in place is not touched");
        // A lock whose row lost its wrap gets its own words again.
        b.row_without_a_second_wrap().await;
        settle(&b.handle).await;
        assert!(!lock.status().await.has_recovery, "no wrap under a key whose escrow is gone");
        let own = b.pin("1357", Some(PIN)).await.expect("the words of the lock");
        lock.recovery_check(&own).await.expect("they open it");

        // Another device that missed it, its row still held: the account
        // kept in its box is erased by the answer of the server (the daily
        // refresh), and the pass lets go of the row.
        let owned = Arc::new(Owned::default());
        owned.account_of(&me, false).await;
        let c = Device::new(&owned, me.clone(), Some(PIN)).await;
        let shown = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, c.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, c.handle.clone()).await.expect("confirmed");
        c.account_kept(Some(false)).await;
        // The server cannot be asked: the row stays as it is.
        *owned.accounts.lock().expect("accounts") = None;
        crate::account::erase(c.boxed().as_ref()).await.expect("no account kept");
        settle(&c.handle).await;
        assert!(c.lock().recovery_held().await.expect("row"), "nothing on a server that does not answer");
        owned.account_gone(&me).await;
        settle(&c.handle).await;
        assert!(!c.lock().recovery_held().await.expect("row"), "the account is gone: the row is let go of");
        // And an account that stands keeps its row: asked, kept, held.
        let d = Device::new(&owned, me.clone(), Some(PIN)).await;
        owned.account_of(&me, false).await;
        owned.inner.objects.lock().expect("objects").clear();
        owned.owners.lock().expect("owners").clear();
        let shown = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, d.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, d.handle.clone()).await.expect("confirmed");
        settle(&d.handle).await;
        assert!(d.lock().recovery_held().await.expect("row"));
        assert!(crate::account::read(d.boxed().as_ref()).await.expect("box").is_some(), "the account was asked for and kept");
        for device in [&b, &c, &d] {
            device.pool.close().await;
        }
    }

    /// What is not called a fork: a device whose words were replaced on
    /// another one keeps its retired key (the box is not synced), and
    /// the row that sync brings is under the words in force — which its
    /// key does not open. A key the account does not confirm judges
    /// nothing: the status says `unknown`, not `other`, and sends nobody
    /// to issue words anew because a device fell behind. The device of
    /// the words in force says `under`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retired_key_does_not_call_the_lock_under_the_words_in_force_a_fork() {
        let owned = Arc::new(Owned::default());
        let a = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let b = Device::new(&owned, signer([0x42; 32]), Some(PIN)).await;
        let old = a.issue(PIN, false).await;
        settle(&a.handle).await;
        assert_eq!(a.lock_words().await, ("under", None));
        // B holds the same words, as after a restore with them, and
        // issues new ones: the escrow of the old ones is deleted.
        let (a_box, b_box) = (a.boxed(), b.boxed());
        let rk = escrow::load_rk(a_box.as_ref()).await.expect("box").expect("the key of A");
        let state = escrow::load_state(a_box.as_ref()).await.expect("box").expect("the state of A");
        escrow::save_rk(b_box.as_ref(), &rk, old.generation).await.expect("the key on B");
        escrow::save_state(b_box.as_ref(), &state).await.expect("the state on B");
        let new = b.issue(PIN, true).await;
        settle(&b.handle).await;
        assert_eq!(b.lock_words().await, ("under", None));

        // The row of A as sync brings it from B: under the new words.
        let in_force = RecoveryKey::from_words(&new.words).expect("rk");
        a.row_without_a_second_wrap().await;
        assert!(a.lock().recovery_restore_v2(in_force.as_bytes()).await.expect("the wrap of B"));
        settle(&a.handle).await;
        a.lock().recovery_check(&new.words).await.expect("the words in force open the lock of A");
        assert_eq!(a.lock_words().await, ("unknown", None), "a retired key judges nothing");
        a.pool.close().await;
        b.pool.close().await;
    }

    /// Whose the key of the box is (the owner's decision 6): the box
    /// keeps the Recovery Key of the identity that issued it after
    /// another one is imported. The lock is told that the account holds
    /// its recovery only for the identity that signs: the key of the
    /// previous one says nothing for this one. And a row the previous
    /// identity left held is let go of — once — when the account of the
    /// identity in use was asked and names no recovery; while the box
    /// still keeps the previous account, or when the account in use
    /// names a recovery, the row stays as it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_key_of_another_identity_holds_no_lock_and_a_row_it_held_is_let_go_once() {
        let owned = Arc::new(Owned::default());
        let first = Device::new(&owned, signer([0x42; 32]), None).await;
        let shown = cloud_recovery_key_show_once(None, None, None, None, first.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(shown.token.clone(), None, first.handle.clone()).await.expect("confirmed");
        first.account_kept(None).await;
        assert!(first.lock().recovery_held().await.expect("row"));

        // The same data file, the app signing as another identity.
        let lock = Lock::new(first.pool.clone());
        lock.open_default().await.expect("open");
        let other = Device::over(first.pool.clone(), lock, &owned, signer([0x43; 32]), first.dir.clone());
        // The box still keeps the account of the previous identity: the
        // one in use was not asked yet, and nothing is said either way.
        settle(&other.handle).await;
        assert!(other.lock().recovery_held().await.expect("row"), "not before the account in use was asked");
        // Asked, and it names a recovery (its words were issued on
        // another device): the row stays held, for this account.
        other.account_kept(Some(true)).await;
        settle(&other.handle).await;
        assert!(other.lock().recovery_held().await.expect("row"), "the account in use has its words");
        // It names none: the row is let go of, and the lock issues its
        // own words.
        other.account_kept(Some(false)).await;
        settle(&other.handle).await;
        assert!(!other.lock().recovery_held().await.expect("row"), "nobody holds the recovery of this lock");
        let own = other.pin(PIN, None).await.expect("the words of the lock");
        other.lock().recovery_check(&own).await.expect("they open it");
        assert_eq!(other.lock_words().await, ("unknown", None), "the key of the box is not this identity's");
        // Once: a row that another device of the vault holds again is
        // not written in turns.
        assert!(other.lock().recovery_hold().await.expect("as sync brings it"));
        settle(&other.handle).await;
        assert!(other.lock().recovery_held().await.expect("row"), "told once");

        // A key from before the box said whose it is, on a device that
        // signs as another identity than the one that issued it: the box
        // keeps the account of the identity in use, and the storage does
        // not answer it for the escrow of the key — the key is not taken
        // for its account's, and its lock keeps its own words.
        let owned = Arc::new(Owned::default());
        let old = Device::new(&owned, signer([0x44; 32]), None).await;
        let issued = cloud_recovery_key_show_once(None, None, None, None, old.handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(issued.token.clone(), None, old.handle.clone()).await.expect("confirmed");
        assert!(old.lock().recovery_release().await.expect("as before"));
        old.boxed().delete(KEY_HOLDER).await.expect("as before");
        let lock = Lock::new(old.pool.clone());
        lock.open_default().await.expect("open");
        let later = Device::over(old.pool.clone(), lock, &owned, signer([0x45; 32]), old.dir.clone());
        later.account_kept(None).await;
        settle(&later.handle).await;
        assert!(!later.lock().recovery_held().await.expect("row"), "not the key of this identity");
        assert!(later.pin(PIN, None).await.is_some(), "the lock keeps its own words");
        first.pool.close().await;
        old.pool.close().await;
    }
}
