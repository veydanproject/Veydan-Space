// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The devices of the vault: the card this device writes of itself
//! (`devices/<id>/card.bin`, internal/platform-spec.md 9.8, «Карточка
//! устройства»), the list the status shows — whether each device holds
//! the post-quantum secret of the account — and the forget of a device
//! (decision D31 of internal/pq-plan.md: a dead device holds nothing; the
//! list says «not confirmed» and offers «remove»). A forget hides a device
//! from the list of every device until it writes again; it deletes nothing
//! — no log, no mark, no row: a log gone stops the collection for good and
//! loses rows (`gc::check_listing`, `Engine::read_every_log`).

use crate::cycle::StorageDevice;
use crate::{config, SyncManager};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use veydan_core::{settings, AppError, BoxFuture, CmdResult, Core};
use veydan_sync::card::{card_key, trim_forgot, CardCopies, DeviceCard, Forgot};
use veydan_sync::carry::{last_writes, written_key, CARRIED_PREFIX};
use veydan_sync::engine::is_broken;
use veydan_sync::log::seq_from_key;
use veydan_sync::{device_from_key, Engine, SyncError};

/// What this device forgot: `[{id, at, seq, card_at, written}]`, the
/// newest first, no more than [`veydan_sync::card::FORGOT_MAX`]. It goes
/// into the card.
pub const FORGOT_KEY: &str = "sync_device_forgot";
/// The card this device wrote last, with the vault and the id it wrote it
/// under: what decides whether it is written again.
pub const CARD_KEY: &str = "sync_device_card";
/// What the last list read of the names and cards of the devices, with the
/// times the storage gave them: what the next list need not read again.
pub const READS_KEY: &str = "sync_device_reads";
/// What this device knows of the shares of the twelve words in force on
/// it, `true` or `false`, for its card (`words_shared`): noted by the look
/// at the vault of Veydan Cloud ([`note_words_shared`]); absent where it
/// keeps no words in force or knows nothing of their shares.
pub const WORDS_SHARED_KEY: &str = "sync_card_words_shared";
/// A card that did not change is written again after 20 hours: a device
/// that runs the app writes into its vault within every day
/// (internal/cloud-recovery.md 14.13, the look before a start anew).
pub const CARD_REFRESH_SECS: u64 = 20 * 60 * 60;
/// On a storage that tells no times the names and cards are read again
/// after an hour, or when the person asks for the status of sync.
pub const READS_MAX_AGE_SECS: u64 = 60 * 60;

/// The words of a refused forget (`sync_device_forget`), for the UI.
pub mod refusal {
    /// The command came without the person's word (`confirm`).
    pub const UNCONFIRMED: &str = "device_forget_unconfirmed";
    /// The id is this device's: the way is «leave sync».
    pub const OWN: &str = "device_own";
    /// The vault lists no such device. One forgotten already is listed,
    /// flagged `forgotten`: forgetting it again takes what the vault shows
    /// of it now.
    pub const NOT_LISTED: &str = "device_not_listed";
    /// It holds the key of the account, or its card says it holds a
    /// secret and this device does not know the record to tell: forgetting
    /// it cuts nothing; the way is a reset of the key and a re-creation of
    /// the vault.
    pub const CONFIRMED: &str = "device_confirmed";
    /// No vault is joined.
    pub const NOT_JOINED: &str = "sync_not_joined";
    /// The vault did not answer, or refused this device, or the card of the
    /// device did not come.
    pub const UNREACHABLE: &str = "vault_unreachable";
}

/// What this device holds of the post-quantum secret of its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqStanding {
    /// The account has no secret as far as this device knows.
    None,
    /// This device holds the secret of this generation.
    Holds(u32),
    /// The account has a secret and this device is to be confirmed;
    /// `record`: the generation of the record it knows, 0 for none.
    Unconfirmed { record: u32 },
}

/// What the card needs of the product: the standing of the secret, from
/// the messenger (the shell asks the seam `PqAccount`), and the build.
pub trait PqSource: Send + Sync {
    /// Asked now; none when it cannot be told (no messenger in the
    /// product, the messenger not up).
    fn standing(&self) -> BoxFuture<'_, Option<PqStanding>>;
    /// What names the key of the secret this device holds (`held_fp` of
    /// the card): asked when the standing is [`PqStanding::Holds`]; none
    /// when the product cannot tell.
    fn held_mark(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    /// The copies of the secret this device made (`copies` of the card):
    /// asked when the standing is [`PqStanding::Holds`]; none when the
    /// product cannot tell.
    fn copies(&self) -> BoxFuture<'_, Option<CardCopies>> {
        Box::pin(async { None })
    }
    /// The product and its version.
    fn build(&self) -> String;
}

/// Whether the device holds the key of the account, as far as this one can
/// tell (`StorageDevice::key`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKey {
    /// Its card says it holds the generation of the record this device
    /// knows, or a later one.
    Confirmed,
    /// Its card says it holds no secret, or an earlier generation, as of
    /// its time (`card_at`).
    Unconfirmed,
    /// No card (a build before cards, a product without the messenger), a
    /// card that could not be read, a carried log, an id this install used
    /// before, or the record unknown here (a product without the
    /// messenger, the messenger not up, an account without protection).
    #[default]
    Unknown,
}

/// Unix seconds of the clock of this device.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The standing of this device, when the product told how to ask it.
pub async fn standing(sync: &SyncManager) -> Option<PqStanding> {
    sync.pq_source()?.standing().await
}

/// The generation of the record this device knows.
fn known_record(standing: Option<PqStanding>) -> Option<u32> {
    match standing? {
        PqStanding::Holds(g) => Some(g),
        PqStanding::Unconfirmed { record } if record > 0 => Some(record),
        _ => None,
    }
}

/// What the card of another device says, against the record this device
/// knows (`mine`).
pub fn key_of(card: Option<&DeviceCard>, mine: Option<u32>) -> DeviceKey {
    let (Some(card), Some(mine)) = (card, mine) else {
        return DeviceKey::Unknown;
    };
    let record = mine.max(card.record);
    match card.held {
        Some(g) if g >= record => DeviceKey::Confirmed,
        _ => DeviceKey::Unconfirmed,
    }
}

/// Whether `id` is the log [`veydan_sync::carry::carry_left`] made up.
pub fn is_carried(id: &str) -> bool {
    id.starts_with(CARRIED_PREFIX)
}

/// [`CARD_KEY`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Written {
    vault: String,
    device: String,
    card: DeviceCard,
}

pub async fn load_forgot(db: &sqlx::SqlitePool) -> Vec<Forgot> {
    settings::get_json(db, FORGOT_KEY).await.unwrap_or_default()
}

/// The forgets of a device that moves to the successor of its vault
/// (`join::move_to_successor`): kept, so that a re-creation does not bring
/// back the devices the person forgot. The seq of each log and the card of
/// each device are the same there (the carry keeps the numbers of the
/// files and copies each card with its own `at`), but the times the server
/// gave the old vault are not the times of the new one: they are dropped,
/// and the forget there is told by the seq and the card alone.
pub fn rebased_forgot(forgot: Vec<Forgot>) -> Vec<Forgot> {
    forgot
        .into_iter()
        .map(|f| Forgot { written: None, ..f })
        .collect()
}

/// Writes the card of this device into the vault of `engine` when the
/// account has a secret (an account without one gets no new object,
/// platform-spec 9.8) and it changed, or [`CARD_REFRESH_SECS`] went by
/// since it was written, or the clock of the device went back since
/// (`force`: whatever its age). An account that lost its secret here
/// writes once more over a card it wrote: `held: null`. Whether it was
/// written.
pub async fn publish_card(
    engine: &Engine,
    db: &sqlx::SqlitePool,
    sync: &SyncManager,
    standing: Option<PqStanding>,
    now: u64,
    force: bool,
) -> CmdResult<bool> {
    let last: Option<Written> = settings::get_json(db, CARD_KEY).await;
    let here = |w: &Written| w.vault == engine.vault_id() && w.device == engine.device_id();
    let (held, record) = match standing {
        None => return Ok(false),
        // No new object: only a card that said «holds» is written over.
        Some(PqStanding::None) => match &last {
            Some(w) if here(w) && w.card.held.is_some() => (None, 0),
            _ => return Ok(false),
        },
        Some(PqStanding::Holds(g)) => (Some(g), g),
        Some(PqStanding::Unconfirmed { record }) => (None, record),
    };
    let source = sync.pq_source();
    let build = source.as_ref().map(|s| s.build()).unwrap_or_default();
    // Beside a secret held: which key it is (two devices that made a
    // secret each under one generation hold two).
    let held_fp = match (&source, held) {
        (Some(source), Some(_)) => source.held_mark().await,
        _ => None,
    };
    // And the copies of it this device made: the other devices tell by
    // them that the account has one.
    let copies = match (&source, held) {
        (Some(source), Some(_)) => source.copies().await,
        _ => None,
    };
    // And whether shares of the twelve words kept here are out: a device
    // that keeps none tells by it whether the vault may be made anew there.
    let words_shared = match held {
        Some(_) => settings::get_json::<bool>(db, WORDS_SHARED_KEY).await,
        None => None,
    };
    let card = DeviceCard::new(held, record, now, &build, load_forgot(db).await)
        .with_held_fp(held_fp)
        .with_copies(copies)
        .with_words_shared(words_shared);
    let fresh = last.as_ref().is_some_and(|w| {
        here(w)
            && w.card.same_as(&card)
            && w.card.at <= now
            && now < w.card.at.saturating_add(CARD_REFRESH_SECS)
    });
    if fresh && !force {
        return Ok(false);
    }
    write_card(engine, db, card).await?;
    Ok(true)
}

async fn write_card(engine: &Engine, db: &sqlx::SqlitePool, card: DeviceCard) -> CmdResult<()> {
    engine
        .write_device_card(&card)
        .await
        .map_err(AppError::other)?;
    let written = Written {
        vault: engine.vault_id().to_string(),
        device: engine.device_id().to_string(),
        card,
    };
    settings::set_json(db, CARD_KEY, &written).await
}

/// How long a leave waits for the last card.
const LAST_CARD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Before this device leaves its vault: a card that said «holds» is
/// written over with `held: null`, when the vault answers within
/// [`LAST_CARD_WAIT`] and the app does not stand still for an update the
/// network asks for (it writes nothing into the vault then). Otherwise the
/// card stays as it was (platform-spec 9.8). Nothing fails the leave.
pub async fn withdraw_card(core: &Core, sync: &SyncManager, now: u64) {
    if sync.stands_still() {
        return;
    }
    let db = &core.db;
    let Some(last) = settings::get_json::<Written>(db, CARD_KEY).await else {
        return;
    };
    let bound = config::load_binding(db).await;
    if last.card.held.is_none() || bound.is_none_or(|b| b.vault_id != last.vault) {
        return;
    }
    let write = async {
        let engine = crate::cycle::open_engine(core).await?;
        if engine.device_id() != last.device {
            return Ok(());
        }
        let card = DeviceCard::new(
            None,
            last.card.record,
            now,
            &last.card.build,
            last.card.forgot.clone(),
        );
        write_card(&engine, db, card).await
    };
    match tokio::time::timeout(LAST_CARD_WAIT, write).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("sync: the last card of this device was not written: {e}"),
        Err(_) => eprintln!(
            "sync: the last card of this device was not written: the vault did not answer"
        ),
    }
}

/// What a list read of the card of a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub(crate) enum CardRead {
    /// The listing shows none.
    None,
    Card {
        card: DeviceCard,
    },
    /// It is there and does not open, or did not come: the device is
    /// «unknown», never «without a card».
    Unreadable,
}

/// What a list read of one device, with the times the storage gave the
/// objects (none on a storage that tells no times).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Read {
    name: String,
    name_listed: bool,
    #[serde(default)]
    name_time: Option<u64>,
    card: CardRead,
    #[serde(default)]
    card_time: Option<u64>,
    /// What the mark of the carry says (`Written::at`), none when there is
    /// none or it does not open; read again when the storage dates it anew.
    #[serde(default)]
    written: Option<u64>,
    #[serde(default)]
    written_time: Option<u64>,
}

/// The form of [`Reads`]: a card is kept as this build reads it, so one
/// kept by a build that did not know a field of the card has lost it, and
/// is read again. 1: `words_shared` (QA of rc.3, 2026-12-11: a computer
/// still on rc.3 kept the phone's card without it, and after its update
/// took it from what it kept for up to 20 hours).
const READS_FORM: u32 = 1;

/// [`READS_KEY`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Reads {
    /// [`READS_FORM`]; 0 from a build before it.
    #[serde(default)]
    form: u32,
    vault: String,
    /// When the names and cards were read in full, the clock of this device.
    at: u64,
    devices: BTreeMap<String, Read>,
}

/// The list of devices read from the vault now, and what the forget needs
/// of each: the seq of its log, its card, its last write.
pub(crate) struct Survey {
    pub devices: Vec<StorageDevice>,
    pub seqs: BTreeMap<String, u64>,
    pub cards: BTreeMap<String, CardRead>,
    pub last_write: BTreeMap<String, u64>,
}

/// Whether the device wrote after the forget `f`, told against what the
/// vault showed of it then, each by its own clock: a card with another
/// `at`, a file of its log past the seq, a write the server dates later.
/// A card that does not read says nothing.
fn came_back(f: &Forgot, card: Option<&CardRead>, written: Option<u64>, seq: Option<u64>) -> bool {
    let by_card = matches!(card, Some(CardRead::Card { card }) if f.card_at != Some(card.at));
    let by_seq = match (f.seq, seq) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(then), Some(now)) => now > then,
    };
    let by_server = matches!((f.written, written), (Some(then), Some(now)) if now > then);
    by_card || by_seq || by_server
}

/// Reads the list of devices from the vault: the names, the cards, the
/// times of the last writes where the storage tells them, the forgets of
/// every card. A name or a card is read again only when the storage dates
/// it anew (Veydan Cloud), or, on a storage that tells no times, an hour
/// after the last read or when `fresh` (the screen of the devices asked; a
/// forget); `fresh` changes nothing where the times are told. A card
/// that does not come is an error under `strict` (the forget needs it), and
/// «unreadable» in the list. The name of this device is its own, never read
/// (it is written anew every cycle). What this device forgot of a device that wrote
/// again since is dropped from its list.
pub(crate) async fn survey(
    engine: &Engine,
    db: &sqlx::SqlitePool,
    own_name: &str,
    standing: Option<PqStanding>,
    fresh: bool,
    strict: bool,
    now: u64,
) -> veydan_sync::Result<Survey> {
    let storage = engine.storage();
    let dated = storage.list_dated("devices/").await?;
    let told_times = dated.is_some();
    let (keys, times): (BTreeSet<String>, BTreeMap<String, u64>) = match dated {
        Some(dated) => (
            dated.iter().map(|(k, _)| k.clone()).collect(),
            dated.into_iter().collect(),
        ),
        None => (
            storage.list("devices/").await?.into_iter().collect(),
            BTreeMap::new(),
        ),
    };
    let mut seqs: BTreeMap<String, u64> = BTreeMap::new();
    for key in keys.iter().filter(|k| k.contains("/log/")) {
        if let (Some(id), Some(seq)) = (device_from_key(key), seq_from_key(key)) {
            let entry = seqs.entry(id.to_string()).or_insert(0);
            *entry = (*entry).max(seq);
        }
    }
    let ids: BTreeSet<String> = keys
        .iter()
        .filter_map(|k| device_from_key(k))
        .map(str::to_string)
        .collect();
    let own = engine.device_id().to_string();
    let former: BTreeSet<String> = config::former_device_ids(db).await.into_iter().collect();

    // The reads of before, of this vault; on a storage without times only
    // while young.
    let before = settings::get_json::<Reads>(db, READS_KEY)
        .await
        .filter(|r| r.vault == engine.vault_id() && r.form == READS_FORM);
    let young = before
        .as_ref()
        .is_some_and(|r| r.at <= now && now < r.at.saturating_add(READS_MAX_AGE_SECS));
    let keep = |cached_time: Option<u64>, time: Option<u64>, cached_listed: bool, listed: bool| {
        // The times of the server tell every write: asked or not, what
        // they date as before is as it was read.
        (told_times || !fresh)
            && cached_listed == listed
            && match told_times {
                true => cached_time.is_some() && cached_time == time,
                false => young,
            }
    };
    let mut reads = Reads {
        form: READS_FORM,
        vault: engine.vault_id().to_string(),
        at: match (told_times, young && !fresh) {
            (false, true) => before.as_ref().map(|r| r.at).unwrap_or(now),
            _ => now,
        },
        devices: BTreeMap::new(),
    };
    let mut cards: BTreeMap<String, CardRead> = BTreeMap::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut marks: BTreeMap<String, u64> = BTreeMap::new();
    for id in &ids {
        let cached = before.as_ref().and_then(|r| r.devices.get(id));
        let name_key = format!("devices/{id}/name.bin");
        let (name_listed, name_time) = (keys.contains(&name_key), times.get(&name_key).copied());
        let name = match cached {
            _ if *id == own => own_name.to_string(),
            Some(c) if keep(c.name_time, name_time, c.name_listed, name_listed) => c.name.clone(),
            _ if !name_listed => String::new(),
            _ => engine
                .read_device_name(id)
                .await
                .unwrap_or(None)
                .unwrap_or_default(),
        };
        let key = card_key(id);
        let (card_listed, card_time) = (keys.contains(&key), times.get(&key).copied());
        let mut stored = true;
        let card = match cached {
            Some(c)
                if keep(
                    c.card_time,
                    card_time,
                    c.card != CardRead::None,
                    card_listed,
                ) =>
            {
                c.card.clone()
            }
            _ if !card_listed => CardRead::None,
            _ => match engine.read_device_card(id).await {
                Ok(Some(card)) => CardRead::Card { card },
                Ok(None) => CardRead::None,
                // What does not open stays so until the card is written
                // again; what did not come is read again next time.
                Err(e) if is_broken(&e) => CardRead::Unreadable,
                Err(e) if strict => return Err(e),
                Err(_) => {
                    stored = false;
                    CardRead::Unreadable
                }
            },
        };
        // The mark of the carry, where the storage dates it: what it says
        // stands for the objects the carry wrote ([`last_writes`]).
        let mark_time = times.get(&written_key(id)).copied();
        let (written, written_time) = match (mark_time, cached) {
            (None, _) => (None, None),
            (Some(time), Some(c)) if c.written_time == Some(time) => (c.written, Some(time)),
            (Some(time), _) => match engine.read_written(id).await {
                Ok(mark) => (mark.map(|m| m.at), Some(time)),
                Err(e) if is_broken(&e) => (None, Some(time)),
                // Read again next time.
                Err(_) => (None, None),
            },
        };
        if let Some(at) = written {
            marks.insert(id.clone(), at);
        }
        if stored {
            reads.devices.insert(
                id.clone(),
                Read {
                    name: name.clone(),
                    name_listed,
                    name_time,
                    card: card.clone(),
                    card_time,
                    written,
                    written_time,
                },
            );
        }
        names.insert(id.clone(), name);
        cards.insert(id.clone(), card);
    }
    settings::set_json(db, READS_KEY, &reads)
        .await
        .map_err(|e| SyncError::Storage(e.to_string()))?;
    // When each device last wrote, by the server: its newest object, or
    // what the carry said of it in the vault it was carried from
    // (platform-spec 9.8, QA 2026-12-10, R4-3).
    let last_write = last_writes(&times, &marks);

    // Every forget: of this device's own list and of every card. A device
    // is hidden while one of them stands.
    let mine = load_forgot(db).await;
    let mut forgets: BTreeMap<String, Vec<Forgot>> = BTreeMap::new();
    let theirs = cards.values().flat_map(|c| match c {
        CardRead::Card { card } => card.forgot.as_slice(),
        _ => &[],
    });
    for f in mine.iter().chain(theirs) {
        forgets.entry(f.id.clone()).or_default().push(f.clone());
    }
    let back = |f: &Forgot| {
        came_back(
            f,
            cards.get(&f.id),
            last_write.get(&f.id).copied(),
            seqs.get(&f.id).copied(),
        )
    };
    let kept: Vec<Forgot> = mine.iter().filter(|f| !back(f)).cloned().collect();
    if kept.len() != mine.len() {
        settings::set_json(db, FORGOT_KEY, &kept)
            .await
            .map_err(|e| SyncError::Storage(e.to_string()))?;
    }
    let record = known_record(standing);
    let devices = ids
        .iter()
        .map(|id| {
            let card = match cards.get(id) {
                Some(CardRead::Card { card }) => Some(card),
                _ => None,
            };
            let is_own = *id == own;
            let is_former = former.contains(id);
            let key = match (is_own, is_former || is_carried(id)) {
                (true, _) => match standing {
                    Some(PqStanding::Holds(_)) => DeviceKey::Confirmed,
                    Some(PqStanding::Unconfirmed { .. }) => DeviceKey::Unconfirmed,
                    _ => DeviceKey::Unknown,
                },
                (false, true) => DeviceKey::Unknown,
                (false, false) => key_of(card, record),
            };
            let generation = match (is_own, standing) {
                (true, Some(PqStanding::Holds(g))) => Some(g),
                (true, _) => None,
                (false, _) => card.and_then(|c| c.held),
            };
            let standing_forget = forgets
                .get(id)
                .is_some_and(|all| all.iter().any(|f| !back(f)));
            let name = names.get(id).cloned().unwrap_or_default();
            StorageDevice {
                id: id.clone(),
                name,
                own: is_own,
                key,
                generation,
                card_at: card.map(|c| c.at),
                last_write_at: last_write.get(id).copied(),
                former_own: is_former,
                carried: is_carried(id),
                // What this device itself judges to hold the key is never
                // hidden, whoever forgot it.
                forgotten: !is_own && key != DeviceKey::Confirmed && standing_forget,
                held_fp: card.filter(|c| !is_own && c.held.is_some()).and_then(|c| c.held_fp.clone()),
                copies: card.filter(|_| !is_own).and_then(|c| c.copies),
                words_shared: card.filter(|_| !is_own).and_then(|c| c.words_shared),
                build: card.map(|c| c.build.trim()).filter(|b| !b.is_empty()).map(str::to_string),
            }
        })
        .collect();
    Ok(Survey {
        devices,
        seqs,
        cards,
        last_write,
    })
}

/// [`survey`], kept as the list of the status (`sync_devices`).
pub async fn refresh(
    engine: &Engine,
    db: &sqlx::SqlitePool,
    own_name: &str,
    standing: Option<PqStanding>,
    fresh: bool,
    now: u64,
) -> CmdResult<Vec<StorageDevice>> {
    let survey = survey(engine, db, own_name, standing, fresh, false, now)
        .await
        .map_err(AppError::other)?;
    let json = serde_json::to_string(&survey.devices).map_err(AppError::other)?;
    let words_before = words_shared_elsewhere(db, now).await;
    let escrows_before = escrows_elsewhere(db).await;
    settings::set(db, "sync_devices", &json).await?;
    if words_shared_elsewhere(db, now).await != words_before {
        words_told().notify_one();
    }
    if escrows_elsewhere(db).await != escrows_before {
        escrow_told().notify_one();
    }
    Ok(survey.devices)
}

/// What each other device says, in its card, of the escrow of the twelve
/// words it wrote (`copies.escrow`), by its id: what [`escrow_told`] is
/// woken by when it changes.
async fn escrows_elsewhere(db: &sqlx::SqlitePool) -> Vec<(String, u32)> {
    let devices: Vec<StorageDevice> = settings::get_json(db, "sync_devices").await.unwrap_or_default();
    devices
        .iter()
        .filter(|d| !d.own && !d.carried)
        .filter_map(|d| Some((d.id.clone(), d.copies?.escrow?)))
        .collect()
}

/// Woken when what a card of another device says of the escrow of the
/// twelve words it wrote changed ([`escrows_elsewhere`]): another device
/// may have issued new words, whose confirmation deletes the escrow of the
/// words before. The module of the escrow asks then whether the escrow of
/// this device still stands, so that a device whose words were replaced
/// learns it within the cycle that brought the card, not at its daily
/// look (№3 of the review of 2026-12-12, the review of the seams).
pub fn escrow_told() -> &'static tokio::sync::Notify {
    static TOLD: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    TOLD.get_or_init(tokio::sync::Notify::new)
}

/// Woken when what the cards of the other devices say of the shares of
/// the twelve words changed ([`words_shared_elsewhere`]): the look at the
/// vault of Veydan Cloud waits on it, so that the remedy follows the card
/// of the keeper within a cycle, not within the hour of its next look.
pub fn words_told() -> &'static tokio::sync::Notify {
    static TOLD: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    TOLD.get_or_init(tokio::sync::Notify::new)
}

/// What the other devices of the vault say, in their cards, of the copies
/// of the secret they made: the greatest generation of each
/// ([`CardCopies`]), from the list the last cycle kept (`sync_devices`).
/// A copy is a string the person keeps (a key backup) or the one escrow of
/// the account (the twelve words): it lives on when the device that made
/// it is forgotten, so every card counts but the log a re-creation made
/// up. Nothing without a joined vault, or before a list was kept.
pub async fn account_copies(db: &sqlx::SqlitePool) -> CardCopies {
    let devices: Vec<StorageDevice> = settings::get_json(db, "sync_devices").await.unwrap_or_default();
    devices
        .iter()
        .filter(|d| !d.own && !d.carried)
        .filter_map(|d| d.copies)
        .fold(CardCopies::default(), CardCopies::max)
}

/// Notes for the card of this device what it knows of the shares of the
/// twelve words in force on it ([`WORDS_SHARED_KEY`]): `None` where it
/// keeps none or knows nothing of their shares. The next cycle writes the
/// card when it changed.
pub async fn note_words_shared(db: &sqlx::SqlitePool, shared: Option<bool>) {
    if settings::get_json::<bool>(db, WORDS_SHARED_KEY).await == shared {
        return;
    }
    let _ = match shared {
        Some(shared) => settings::set_json(db, WORDS_SHARED_KEY, &shared).await,
        None => settings::delete(db, WORDS_SHARED_KEY).await,
    };
}

/// What the other devices of the vault say, in their cards, of the shares
/// of the twelve words each keeps in force (`words_shared`), from the list
/// the last cycle kept: `Some(true)` when one says they are, or may be,
/// out; `Some(false)` when those that say anything say none went out;
/// `None` when none says anything. Only a device that holds the secret of
/// the record known here (`key` confirmed) and wrote — its card or anything
/// else — within [`WORDS_CARD_SECS`] by the clock of `now` counts (a date
/// more than [`WORDS_AHEAD_SECS`] ahead of it is no date): a phone left in
/// a drawer, or one that kept the words before they were issued anew
/// elsewhere, does not decide for ever. A forgotten device and the log a
/// re-creation made up do not count, nor this device's own row or an id
/// this install wrote under before: it tells by what it noted itself. The
/// device that keeps the words writes it, so a device that keeps none — a
/// computer brought the account by a link, the words kept on a phone —
/// learns whether the vault may be made anew on it (QA of rc.3,
/// 2026-12-11).
pub async fn words_shared_elsewhere(db: &sqlx::SqlitePool, now: u64) -> Option<bool> {
    let devices: Vec<StorageDevice> = settings::get_json(db, "sync_devices").await.unwrap_or_default();
    let since = now.saturating_sub(WORDS_CARD_SECS);
    let ahead = now.saturating_add(WORDS_AHEAD_SECS);
    let lately = |d: &StorageDevice| {
        [d.card_at, d.last_write_at]
            .into_iter()
            .flatten()
            .filter(|at| *at <= ahead)
            .max()
            .is_some_and(|at| at >= since)
    };
    devices
        .iter()
        .filter(|d| !d.own && !d.former_own && !d.carried && !d.forgotten)
        .filter(|d| d.key == DeviceKey::Confirmed && lately(d))
        .filter_map(|d| d.words_shared)
        .reduce(|a, b| a || b)
}

/// How long the word of a card on the shares of the twelve words counts
/// ([`words_shared_elsewhere`]): a week since it, or anything of its
/// device, was written. A device that runs writes its card every
/// [`CARD_REFRESH_SECS`].
pub const WORDS_CARD_SECS: u64 = 7 * 24 * 3600;

/// How far ahead of the clock of this device such a date may stand: the
/// clocks of two devices differ by minutes, not more.
pub const WORDS_AHEAD_SECS: u64 = 10 * 60;

/// How long a forget waits for a running cycle to end.
const FORGET_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

fn unreachable(id: &str, e: impl std::fmt::Display) -> AppError {
    eprintln!("sync: the forget of {id} did not read the vault: {e}");
    AppError::other(refusal::UNREACHABLE)
}

/// `sync_device_forget`: the device `id` goes into the forgets of this
/// device's card, with what the vault shows of it now, and is hidden from
/// the list of every device until it writes again. Nothing in the vault is
/// deleted. Refused by the words of [`refusal`], and while the app stands
/// still for the update the network asks for (`update_required`).
pub async fn forget(
    core: &Core,
    sync: &SyncManager,
    id: &str,
    confirm: bool,
    now: u64,
) -> CmdResult<()> {
    forget_within(core, sync, id, confirm, now, FORGET_WAIT).await
}

/// [`forget`], waiting `wait` for a running cycle.
async fn forget_within(
    core: &Core,
    sync: &SyncManager,
    id: &str,
    confirm: bool,
    now: u64,
    wait: std::time::Duration,
) -> CmdResult<()> {
    let db = &core.db;
    if !confirm {
        return Err(AppError::other(refusal::UNCONFIRMED));
    }
    if config::load_binding(db).await.is_none() {
        return Err(AppError::other(refusal::NOT_JOINED));
    }
    sync.halt()?;
    if id == config::device_id(db).await? {
        return Err(AppError::other(refusal::OWN));
    }
    // The slot of the cycle is held: a cycle that read the forgets before
    // this one would write a card without it and keep it as written.
    let _slot = sync
        .pause(wait)
        .await
        .ok_or_else(|| AppError::other(crate::join::ERR_SYNC_RUNNING))?;
    let engine = crate::cycle::open_engine(core)
        .await
        .map_err(|e| unreachable(id, e))?;
    let standing = standing(sync).await;
    let cfg = config::load_config(db).await;
    let survey = survey(&engine, db, &cfg.device_name, standing, true, true, now)
        .await
        .map_err(|e| unreachable(id, e))?;
    let Some(device) = survey.devices.iter().find(|d| d.id == id) else {
        return Err(AppError::other(refusal::NOT_LISTED));
    };
    let card = match survey.cards.get(id) {
        Some(CardRead::Card { card }) => Some(card),
        _ => None,
    };
    // An id this install used before holds nothing of its own.
    if !device.former_own {
        if device.key == DeviceKey::Confirmed {
            return Err(AppError::other(refusal::CONFIRMED));
        }
        // Without the record here a card that says «holds» cannot be told
        // from a confirmed one.
        if known_record(standing).is_none() && card.is_some_and(|c| c.held.is_some()) {
            return Err(AppError::other(refusal::CONFIRMED));
        }
    }
    let mut forgot = load_forgot(db).await;
    forgot.retain(|f| f.id != id);
    forgot.push(Forgot {
        id: id.to_string(),
        at: now,
        seq: survey.seqs.get(id).copied(),
        card_at: card.map(|c| c.at),
        written: survey.last_write.get(id).copied(),
    });
    trim_forgot(&mut forgot);
    settings::set_json(db, FORGOT_KEY, &forgot).await?;
    // The card goes now; one the storage refused goes with the next cycle
    // (it differs from the card written last).
    if let Err(e) = publish_card(&engine, db, sync, standing, now, true).await {
        eprintln!("sync: the card with the forget of {id} waits for the next cycle: {e}");
    }
    let devices = survey.devices.into_iter().map(|mut d| {
        if d.id == id {
            d.forgotten = true;
        }
        d
    });
    let json = serde_json::to_string(&devices.collect::<Vec<_>>()).map_err(AppError::other)?;
    settings::set(db, "sync_devices", &json).await?;
    Ok(())
}

/// The source the shell sets on the [`SyncManager`].
pub(crate) type Source = Arc<dyn PqSource>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cycle::housekeeping;
    use crate::{Host, Registry, SyncConfig};
    use std::any::{Any, TypeId};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;
    use veydan_core::{db, Directory};
    use veydan_sync::{LocalDir, LocalState, Op, Storage, Vmk};

    const HOUR: u64 = 60 * 60;

    /// The messenger of a test: the standing it is set to, the mark of
    /// its key, the copies it says it made.
    struct Messenger(Mutex<Option<PqStanding>>, Mutex<Option<String>>, Mutex<Option<CardCopies>>);

    impl Messenger {
        fn set(&self, standing: Option<PqStanding>) {
            *self.0.lock().unwrap() = standing;
        }
        /// The mark of the key of the secret it holds.
        fn mark(&self, mark: Option<&str>) {
            *self.1.lock().unwrap() = mark.map(str::to_string);
        }
        /// The copies of the secret it made.
        fn made(&self, copies: Option<CardCopies>) {
            *self.2.lock().unwrap() = copies;
        }
    }

    impl PqSource for Messenger {
        fn standing(&self) -> BoxFuture<'_, Option<PqStanding>> {
            let standing = *self.0.lock().unwrap();
            Box::pin(async move { standing })
        }
        fn held_mark(&self) -> BoxFuture<'_, Option<String>> {
            let mark = self.1.lock().unwrap().clone();
            Box::pin(async move { mark })
        }
        fn copies(&self) -> BoxFuture<'_, Option<CardCopies>> {
            let copies = *self.2.lock().unwrap();
            Box::pin(async move { copies })
        }
        fn build(&self) -> String {
            "space 5.3.0".into()
        }
    }

    struct NoStates;

    impl crate::States for NoStates {
        fn state(&self, _: TypeId) -> Option<&(dyn Any + Send + Sync)> {
            None
        }
    }

    /// What a storage of the tests saw and does: the reads of names and
    /// cards, the times of the server it gives each write, a card that does
    /// not come.
    #[derive(Default)]
    struct Server {
        gets: Mutex<Vec<String>>,
        times: Mutex<HashMap<String, u64>>,
        clock: AtomicU64,
        cards_down: AtomicBool,
    }

    impl Server {
        /// The reads of the list: the cards, and the names of the others
        /// (the name of a device is read by its own publish, before this).
        fn reads(&self, own: &str) -> usize {
            let gets = self.gets.lock().unwrap();
            let own_name = format!("devices/{own}/name.bin");
            gets.iter()
                .filter(|k| {
                    k.ends_with("/card.bin") || (k.ends_with("/name.bin") && **k != own_name)
                })
                .count()
        }
        fn forget_reads(&self) {
            self.gets.lock().unwrap().clear();
        }
    }

    /// A folder behind a server of the tests: `dated`, it tells the time of
    /// every write, as Veydan Cloud does.
    struct Served {
        inner: LocalDir,
        dated: bool,
        server: Arc<Server>,
    }

    #[async_trait::async_trait]
    impl Storage for Served {
        async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
            self.inner.list(prefix).await
        }
        async fn list_dated(
            &self,
            prefix: &str,
        ) -> veydan_sync::Result<Option<Vec<(String, u64)>>> {
            if !self.dated {
                return Ok(None);
            }
            let times = self.server.times.lock().unwrap().clone();
            let keys = self.inner.list(prefix).await?;
            Ok(Some(
                keys.into_iter()
                    .map(|k| {
                        let at = times.get(&k).copied().unwrap_or(1);
                        (k, at)
                    })
                    .collect(),
            ))
        }
        async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
            self.server.gets.lock().unwrap().push(key.to_string());
            if key.ends_with("/card.bin") && self.server.cards_down.load(Ordering::SeqCst) {
                return Err(SyncError::Storage("the server did not answer".into()));
            }
            self.inner.get(key).await
        }
        async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
            let at = 1_000 + self.server.clock.fetch_add(1, Ordering::SeqCst);
            self.server
                .times
                .lock()
                .unwrap()
                .insert(key.to_string(), at);
            self.inner.put(key, data).await
        }
        async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
            self.inner.delete(key).await
        }
    }

    /// A device of the tests over the vault in `folder`, bound to it,
    /// whose messenger says `standing`.
    struct Device {
        core: Core,
        sync: SyncManager,
        pq: Arc<Messenger>,
        engine: Engine,
        _dir: tempfile::TempDir,
    }

    const VAULT: &str = "vault-devices";

    async fn device(folder: &Path, standing: Option<PqStanding>) -> Device {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(
            &dir.path().join(db::DB_FILE),
            &[veydan_core::SCHEMA, crate::SCHEMA],
        )
        .await
        .unwrap();
        let core = Core::new(pool, dir.path().to_owned(), Directory::default());
        let cfg = SyncConfig {
            enabled: true,
            backend: "folder".into(),
            folder_path: folder.to_string_lossy().into_owned(),
            device_name: "this one".into(),
            ..SyncConfig::default()
        };
        config::save_config(&core.db, &cfg).await.unwrap();
        let sync = SyncManager::new(Registry::new());
        crate::join::bind(&core.db, sync.registry(), VAULT, &Vmk([7; 32]))
            .await
            .unwrap();
        let pq = Arc::new(Messenger(Mutex::new(standing), Mutex::new(None), Mutex::new(None)));
        sync.set_pq_source(pq.clone());
        let id = config::device_id(&core.db).await.unwrap();
        let engine = other(folder, &id);
        Device {
            core,
            sync,
            pq,
            engine,
            _dir: dir,
        }
    }

    /// Another device of the vault, by its engine alone.
    fn other(folder: &Path, id: &str) -> Engine {
        Engine::with_key(Box::new(LocalDir::new(folder)), &Vmk([7; 32]), VAULT, id)
    }

    /// A device of the vault behind the server of the tests.
    fn served(folder: &Path, id: &str, server: &Arc<Server>, dated: bool) -> Engine {
        let storage = Served {
            inner: LocalDir::new(folder),
            dated,
            server: server.clone(),
        };
        Engine::with_key(Box::new(storage), &Vmk([7; 32]), VAULT, id)
    }

    impl Device {
        fn id(&self) -> &str {
            self.engine.device_id()
        }

        /// The end of a cycle while the person looks at the status: the
        /// card, then the list, read anew.
        async fn housekeeping(&self) -> Vec<String> {
            self.status(true).await;
            self.cycle_end().await
        }

        /// The command `sync_status`, as a widget (`false`) or the screen
        /// of the devices (`true`) calls it.
        async fn status(&self, fresh_devices: bool) {
            crate::commands::status_asked(&self.core, &self.sync, fresh_devices)
                .await
                .unwrap();
        }

        /// The end of a cycle as the scheduler runs it.
        async fn cycle_end(&self) -> Vec<String> {
            let cfg = config::load_config(&self.core.db).await;
            let mut warnings = Vec::new();
            let host = Host::States(&NoStates);
            housekeeping(
                &host,
                &self.engine,
                &self.core.db,
                self.sync.registry(),
                &self.sync,
                &cfg,
                false,
                &mut warnings,
            )
            .await
            .unwrap();
            warnings
        }

        /// The list of the status.
        async fn listed(&self) -> BTreeMap<String, StorageDevice> {
            crate::cycle::status(&self.core, &self.sync)
                .await
                .unwrap()
                .storage_devices
                .into_iter()
                .map(|d| (d.id.clone(), d))
                .collect()
        }

        async fn forget(&self, id: &str, confirm: bool, at: u64) -> CmdResult<()> {
            forget(&self.core, &self.sync, id, confirm, at).await
        }
    }

    async fn card(engine: &Engine, held: Option<u32>, record: u32, at: u64) {
        engine
            .write_device_card(&DeviceCard::new(
                held,
                record,
                at,
                "space 5.3.0",
                Vec::new(),
            ))
            .await
            .unwrap();
    }

    async fn one_op(engine: &Engine, state: &mut LocalState, id: &str) {
        let hlc = veydan_sync::HlcClock::new(engine.device_id(), None).now();
        let op = Op {
            entity_type: "thing".into(),
            entity_id: id.into(),
            hlc,
            deleted: false,
            payload: serde_json::json!({}),
        };
        engine.push(state, vec![op]).await.unwrap();
    }

    fn word(r: CmdResult<()>) -> String {
        r.unwrap_err().to_string()
    }

    /// The card says which key the secret it holds gives (`held_fp`): two
    /// devices that made a secret each under one generation hold two
    /// keys, and the generation alone would tell them as one. Written
    /// beside `held` only, written again when the key changed under the
    /// same generation, and read into the list for the other devices —
    /// never for the device's own row. A card without it (a build before
    /// the field) reads as before.
    #[tokio::test]
    async fn a_card_says_which_key_its_device_holds() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(1))).await;
        me.pq.mark(Some("aa11"));
        let db = &me.core.db;
        let publish = |standing, at| publish_card(&me.engine, db, &me.sync, standing, at, false);
        assert!(publish(Some(PqStanding::Holds(1)), 1_000).await.unwrap());
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!((mine.held, mine.held_fp.as_deref()), (Some(1), Some("aa11")));
        // Another secret under the same generation: another key, a new card.
        me.pq.mark(Some("bb22"));
        assert!(publish(Some(PqStanding::Holds(1)), 1_001).await.unwrap(), "the key changed");
        assert!(!publish(Some(PqStanding::Holds(1)), 1_002).await.unwrap());
        // To be confirmed: no secret, no key named.
        assert!(publish(Some(PqStanding::Unconfirmed { record: 1 }), 1_003).await.unwrap());
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!((mine.held, mine.held_fp), (None, None));
        assert!(publish(Some(PqStanding::Holds(1)), 1_004).await.unwrap());

        // The others: one that names its key, one of a build before.
        let at = now();
        other(folder.path(), "names")
            .write_device_card(&DeviceCard::new(Some(1), 1, at, "space 5.3.0", Vec::new()).with_held_fp(Some("cc33".into())))
            .await
            .unwrap();
        card(&other(folder.path(), "old-build"), Some(1), 1, at).await;
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        let list = me.listed().await;
        assert_eq!((list["names"].generation, list["names"].held_fp.as_deref()), (Some(1), Some("cc33")));
        assert_eq!((list["old-build"].generation, list["old-build"].held_fp.as_deref()), (Some(1), None));
        assert_eq!(list[me.id()].held_fp, None, "the own row tells by the standing");
        let kept: Vec<serde_json::Value> = settings::get_json(db, "sync_devices").await.unwrap();
        let named = kept.iter().find(|d| d["id"] == "names").unwrap();
        assert_eq!(named["held_fp"], "cc33", "what the wrap of the vault reads");
        // And the date of the card, by which it counts as a copy of the
        // secret for 30 days and no longer (round 4 of pq/enable, D2).
        assert_eq!(named["card_at"], at);
    }

    /// F2 of the QA of 2026-12-10: a device the account was brought to
    /// (a link, a confirmation) knew nothing of the key backup and the
    /// twelve words made on the device before it, and said «none». The
    /// card of the device that made them says so; the others read it into
    /// the list and take the greatest of each (`account_copies`), and the
    /// copies of a device of their own never count.
    #[tokio::test]
    async fn the_copies_one_device_made_are_known_to_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(1))).await;
        let db = &me.core.db;
        let publish = |standing, at| publish_card(&me.engine, db, &me.sync, standing, at, false);
        assert!(publish(Some(PqStanding::Holds(1)), 1_000).await.unwrap());
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().copies, None, "none made yet");
        // This device writes the words: a new card says so.
        me.pq.made(Some(CardCopies { backup: None, escrow: Some(1) }));
        assert!(publish(Some(PqStanding::Holds(1)), 1_001).await.unwrap(), "a copy made is told");
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!(mine.copies, Some(CardCopies { backup: None, escrow: Some(1) }));
        // To be confirmed: no copy told.
        assert!(publish(Some(PqStanding::Unconfirmed { record: 1 }), 1_002).await.unwrap());
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().copies, None);
        assert!(publish(Some(PqStanding::Holds(1)), 1_003).await.unwrap());

        // Two others: the phone made a key backup of generation 1 and the
        // words without the secret, the laptop the words with it.
        let at = now();
        let with = |backup, escrow| DeviceCard::new(Some(1), 1, at, "space 5.3.0", Vec::new()).with_copies(Some(CardCopies { backup, escrow }));
        other(folder.path(), "phone").write_device_card(&with(Some(1), Some(0))).await.unwrap();
        other(folder.path(), "laptop").write_device_card(&with(None, Some(1))).await.unwrap();
        card(&other(folder.path(), "old-build"), Some(1), 1, at).await;
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        let list = me.listed().await;
        assert_eq!(list["phone"].copies, Some(CardCopies { backup: Some(1), escrow: Some(0) }));
        assert_eq!(list["old-build"].copies, None);
        assert_eq!(list[me.id()].copies, None, "the own row tells by the messenger itself");
        assert_eq!(account_copies(db).await, CardCopies { backup: Some(1), escrow: Some(1) });
        // The module of the escrow is woken when what a card says of the
        // escrow it wrote changed, and not by a cycle that changed nothing
        // (№3 of the review of 2026-12-12). Polled once: a word told waits
        // as a permit.
        let told = || {
            let mut notified = std::pin::pin!(escrow_told().notified());
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            std::future::Future::poll(notified.as_mut(), &mut cx).is_ready()
        };
        assert!(told(), "the escrows of the phone and the laptop are told");
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        assert!(!told(), "nothing new, nothing told");
        // The phone issued new words with the secret: its card says so,
        // though the greatest of all stays the laptop's.
        other(folder.path(), "phone").write_device_card(&with(Some(1), Some(1))).await.unwrap();
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        assert!(told(), "the phone's escrow changed");
        assert_eq!(account_copies(db).await, CardCopies { backup: Some(1), escrow: Some(1) });

        // A device alone in its vault: nothing known of the others.
        let alone = tempfile::tempdir().unwrap();
        let single = device(alone.path(), Some(PqStanding::Holds(1))).await;
        single.pq.made(Some(CardCopies { backup: Some(1), escrow: Some(1) }));
        assert_eq!(single.housekeeping().await, Vec::<String>::new());
        assert_eq!(account_copies(&single.core.db).await, CardCopies::default(), "its own copies are not another's");
    }

    /// QA of rc.3 (2026-12-11): the words kept on a phone, a computer
    /// brought the account by a link. The phone's card says whether shares
    /// of its words are out (noted by its look, written beside `held`
    /// alone); the computer reads it from the list (`words_shared_elsewhere`):
    /// one that says «out» wins, a forgotten device and its own row never
    /// count, and nothing is known while no card says anything.
    #[tokio::test]
    async fn the_device_that_keeps_the_words_tells_whether_their_shares_are_out() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(1))).await;
        let db = &me.core.db;
        let publish = |standing, at| publish_card(&me.engine, db, &me.sync, standing, at, false);
        assert!(publish(Some(PqStanding::Holds(1)), 1_000).await.unwrap());
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().words_shared, None, "nothing noted");
        note_words_shared(db, Some(false)).await;
        assert!(publish(Some(PqStanding::Holds(1)), 1_001).await.unwrap(), "the word of the shares is told at once");
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().words_shared, Some(false));
        assert!(!publish(Some(PqStanding::Holds(1)), 1_002).await.unwrap(), "the same card is not written again");
        // To be confirmed: nothing told of the words.
        assert!(publish(Some(PqStanding::Unconfirmed { record: 1 }), 1_003).await.unwrap());
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().words_shared, None);
        // The words let go here: nothing told.
        note_words_shared(db, None).await;
        assert!(publish(Some(PqStanding::Holds(1)), 1_004).await.unwrap());
        assert_eq!(me.engine.read_device_card(me.id()).await.unwrap().unwrap().words_shared, None);
        // Its own word never counts as another's.
        note_words_shared(db, Some(false)).await;
        assert!(publish(Some(PqStanding::Holds(1)), 1_005).await.unwrap());
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        assert_eq!(words_shared_elsewhere(db, now()).await, None);

        let at = now();
        let with = |shared| DeviceCard::new(Some(1), 1, at, "space 5.3.0", Vec::new()).with_words_shared(shared);
        other(folder.path(), "phone").write_device_card(&with(Some(false))).await.unwrap();
        card(&other(folder.path(), "old-build"), Some(1), 1, at).await;
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        let list = me.listed().await;
        assert_eq!(list["phone"].words_shared, Some(false));
        assert_eq!(list["old-build"].words_shared, None);
        assert_eq!(list[me.id()].words_shared, None, "the own row tells by what this device noted");
        assert_eq!(words_shared_elsewhere(db, now()).await, Some(false));
        // The look at the vault is woken when what the cards say changed,
        // and not by a cycle that changed nothing.
        // Polled once: a word told waits as a permit, none is not there.
        let told = || {
            let mut notified = std::pin::pin!(words_told().notified());
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            std::future::Future::poll(notified.as_mut(), &mut cx).is_ready()
        };
        assert!(told(), "the phone's word is told");
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        assert!(!told(), "nothing new, nothing told");
        // What the list kept of the phone's card is taken again while the
        // card is the same — and not when a build before the field kept it
        // (it dropped the field as it read the card).
        let strip = |form: u32| async move {
            let mut kept: Reads = settings::get_json(db, READS_KEY).await.unwrap();
            if let Some(Read { card: CardRead::Card { card }, .. }) = kept.devices.get_mut("phone") {
                card.words_shared = None;
            }
            kept.form = form;
            settings::set_json(db, READS_KEY, &kept).await.unwrap();
        };
        strip(READS_FORM).await;
        me.status(false).await;
        assert_eq!(me.cycle_end().await, Vec::<String>::new());
        assert_eq!(me.listed().await["phone"].words_shared, None, "the card kept is taken again");
        strip(0).await;
        me.status(false).await;
        assert_eq!(me.cycle_end().await, Vec::<String>::new());
        assert_eq!(me.listed().await["phone"].words_shared, Some(false), "kept by a build before the field: read again");
        // Another device says its words are, or may be, shared: that wins.
        other(folder.path(), "laptop").write_device_card(&with(Some(true))).await.unwrap();
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        assert_eq!(words_shared_elsewhere(db, now()).await, Some(true));
        assert!(told(), "the laptop's word is told");
        // The laptop is forgotten: its word goes with it.
        let mut devices: Vec<StorageDevice> = settings::get_json(db, "sync_devices").await.unwrap();
        devices.iter_mut().filter(|d| d.id == "laptop").for_each(|d| d.forgotten = true);
        settings::set_json(db, "sync_devices", &devices).await.unwrap();
        assert_eq!(words_shared_elsewhere(db, now()).await, Some(false));
        // A phone that has written nothing for a week, or holds no secret
        // of the record known here, decides nothing.
        let phone = |change: fn(&mut StorageDevice)| {
            let mut devices = devices.clone();
            devices.iter_mut().filter(|d| d.id == "phone").for_each(change);
            async move { settings::set_json(db, "sync_devices", &devices).await.unwrap() }
        };
        assert_eq!(list["phone"].key, DeviceKey::Confirmed);
        phone(|d| (d.card_at, d.last_write_at) = (d.card_at.map(|at| at - WORDS_CARD_SECS - 1), None)).await;
        assert_eq!(words_shared_elsewhere(db, now()).await, None);
        phone(|d| (d.card_at, d.last_write_at) = (d.card_at.map(|at| at - WORDS_CARD_SECS - 1), Some(now()))).await;
        assert_eq!(words_shared_elsewhere(db, now()).await, Some(false), "a write of lately counts");
        phone(|d| (d.card_at, d.last_write_at) = (Some(now() + WORDS_AHEAD_SECS + 60), None)).await;
        assert_eq!(words_shared_elsewhere(db, now()).await, None, "a date ahead is no date");
        phone(|d| d.key = DeviceKey::Unconfirmed).await;
        assert_eq!(words_shared_elsewhere(db, now()).await, None);
    }

    /// The list says the product and version each card names, its own row
    /// too: the settings tell by it whether every device of the vault runs
    /// a version that follows a re-encryption (row 233 of §11 of
    /// pq-plan.md). A device without a card, or whose card names none, has
    /// no build.
    #[tokio::test]
    async fn the_list_says_the_build_each_card_names() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(1))).await;
        let at = now();
        let named = |build: &str| DeviceCard::new(Some(1), 1, at, build, Vec::new());
        other(folder.path(), "phone").write_device_card(&named("Veydan Space 5.2.4")).await.unwrap();
        other(folder.path(), "laptop").write_device_card(&named("")).await.unwrap();
        other(folder.path(), "silent").publish_device_name("an old phone").await.unwrap();
        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        let list = me.listed().await;
        assert_eq!(list["phone"].build.as_deref(), Some("Veydan Space 5.2.4"));
        assert_eq!(list["laptop"].build, None, "a card that names no build");
        assert_eq!(list["silent"].build, None, "no card");
        assert_eq!(list[me.id()].build.as_deref(), Some("space 5.3.0"), "its own card");
    }

    /// The card of this device is written by the end of a cycle and reads
    /// back; the list tells each device by its card against the record
    /// this device knows.
    #[tokio::test]
    async fn a_card_is_written_and_read_back_and_the_list_tells_each_key() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        let at = now();
        card(&other(folder.path(), "holds"), Some(2), 2, at).await;
        card(&other(folder.path(), "later"), Some(3), 3, at).await;
        card(&other(folder.path(), "waits"), None, 2, at).await;
        card(&other(folder.path(), "behind"), Some(1), 1, at).await;
        other(folder.path(), "old-build")
            .publish_device_name("an old phone")
            .await
            .unwrap();
        let carried = format!("{CARRIED_PREFIX}0123456789abcdef");
        one_op(
            &other(folder.path(), &carried),
            &mut LocalState::default(),
            "t-1",
        )
        .await;
        // An id this install used before, whose card still says «holds».
        settings::set_json(&me.core.db, config::FORMER_DEVICES_KEY, &["before"])
            .await
            .unwrap();
        card(&other(folder.path(), "before"), Some(2), 2, at).await;

        assert_eq!(me.housekeeping().await, Vec::<String>::new());
        let mine = me
            .engine
            .read_device_card(me.id())
            .await
            .unwrap()
            .expect("a card");
        assert_eq!(
            (mine.held, mine.record, mine.build.as_str()),
            (Some(2), 2, "space 5.3.0")
        );
        assert!(mine.forgot.is_empty());

        let list = me.listed().await;
        let key = |id: &str| list[id].key;
        assert_eq!(key(me.id()), DeviceKey::Confirmed);
        assert!(list[me.id()].own && list[me.id()].name == "this one");
        assert_eq!(key("holds"), DeviceKey::Confirmed);
        assert_eq!(
            key("later"),
            DeviceKey::Confirmed,
            "a later generation than mine holds the key"
        );
        assert_eq!(key("waits"), DeviceKey::Unconfirmed);
        assert_eq!(key("behind"), DeviceKey::Unconfirmed);
        assert_eq!(
            (list["behind"].generation, list["behind"].card_at),
            (Some(1), Some(at))
        );
        assert_eq!(key("old-build"), DeviceKey::Unknown);
        assert_eq!(
            (list["old-build"].name.as_str(), list["old-build"].card_at),
            ("an old phone", None)
        );
        assert_eq!(key(&carried), DeviceKey::Unknown);
        assert!(list[&carried].carried && !list["holds"].carried);
        assert!(list["before"].former_own && !list["holds"].former_own);
        assert_eq!(
            key("before"),
            DeviceKey::Unknown,
            "an id of before is never confirmed"
        );
        assert!(
            list.values()
                .all(|d| !d.forgotten && d.last_write_at.is_none()),
            "a folder tells no times"
        );

        // Behind a record this device knows of, a card of the generation
        // before it holds no key; one that knows a later record than this
        // device is judged by it.
        me.pq.set(Some(PqStanding::Unconfirmed { record: 3 }));
        me.housekeeping().await;
        let list = me.listed().await;
        assert_eq!(list[me.id()].key, DeviceKey::Unconfirmed);
        assert_eq!(list["holds"].key, DeviceKey::Unconfirmed);
        assert_eq!(list["later"].key, DeviceKey::Confirmed);
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!(
            (mine.held, mine.record),
            (None, 3),
            "a change is written at once"
        );

        // A product without the messenger, or one whose messenger is not
        // up, knows no record: every other device is «unknown».
        me.sync.pq.write().unwrap().take();
        me.housekeeping().await;
        let list = me.listed().await;
        assert!(list.values().all(|d| d.key == DeviceKey::Unknown));
    }

    /// The record of the account unknown here (`Unconfirmed { record: 0 }`):
    /// the others are «unknown», this device is «unconfirmed», its card
    /// says so.
    #[tokio::test]
    async fn a_record_of_generation_0_tells_nobody_confirmed() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Unconfirmed { record: 0 })).await;
        card(&other(folder.path(), "holds"), Some(2), 2, 10).await;
        me.housekeeping().await;
        let list = me.listed().await;
        assert_eq!(
            (list[me.id()].key, list["holds"].key),
            (DeviceKey::Unconfirmed, DeviceKey::Unknown)
        );
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!((mine.held, mine.record), (None, 0));
    }

    /// An account without protection gets no new object in its vault; the
    /// card goes when it changes, 20 hours later, and when the clock went
    /// back; an account that lost its secret writes over its card once.
    #[tokio::test]
    async fn a_card_is_written_only_under_protection_on_a_change_or_its_time() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::None)).await;
        let db = &me.core.db;
        let card_of = || async { me.engine.read_device_card(me.id()).await.unwrap() };
        me.housekeeping().await;
        assert_eq!(card_of().await, None, "no secret: no card");
        me.pq.set(None);
        assert!(!publish_card(&me.engine, db, &me.sync, None, 100, false)
            .await
            .unwrap());
        assert_eq!(card_of().await, None, "the messenger not up: no card");
        let cards = LocalDir::new(folder.path()).list("devices/").await.unwrap();
        assert!(
            !cards.iter().any(|k| veydan_sync::card::is_card_key(k)),
            "{cards:?}"
        );

        let holds = Some(PqStanding::Holds(1));
        let publish = |standing, at| publish_card(&me.engine, db, &me.sync, standing, at, false);
        assert!(publish(holds, 100_000).await.unwrap());
        assert!(
            !publish(holds, 100_000 + CARD_REFRESH_SECS - 1)
                .await
                .unwrap(),
            "the same card, within its time"
        );
        assert!(
            publish(Some(PqStanding::Holds(2)), 100_001).await.unwrap(),
            "a change goes at once"
        );
        assert!(!publish(Some(PqStanding::Holds(2)), 100_002).await.unwrap());
        assert!(
            publish(Some(PqStanding::Holds(2)), 100_001 + CARD_REFRESH_SECS)
                .await
                .unwrap(),
            "20 hours later"
        );
        assert_eq!(card_of().await.unwrap().at, 100_001 + CARD_REFRESH_SECS);
        assert_eq!(CARD_REFRESH_SECS, 20 * HOUR);
        assert!(
            publish(Some(PqStanding::Holds(2)), 50_000).await.unwrap(),
            "a clock that went back"
        );
        // In another vault (a successor) the card is written again: the
        // card there says that this device opened it.
        let successor = Engine::with_key(
            Box::new(LocalDir::new(folder.path().join("next"))),
            &Vmk([8; 32]),
            "successor",
            me.id(),
        );
        assert!(publish_card(
            &successor,
            db,
            &me.sync,
            Some(PqStanding::Holds(2)),
            300,
            false
        )
        .await
        .unwrap());

        // The secret lost: the card that said «holds» is written over with
        // `held: null`, once.
        assert!(publish(Some(PqStanding::Holds(2)), 60_000).await.unwrap());
        assert!(publish(Some(PqStanding::None), 60_001).await.unwrap());
        assert_eq!(card_of().await.unwrap().held, None);
        assert!(
            !publish(Some(PqStanding::None), 60_002 + CARD_REFRESH_SECS)
                .await
                .unwrap(),
            "no more after that"
        );
    }

    /// A forget hides the device on every device until it writes again;
    /// nothing of the vault is deleted.
    #[tokio::test]
    async fn a_forget_hides_a_device_until_it_writes_again() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        let peer = device(folder.path(), Some(PqStanding::Holds(2))).await;
        let dead = other(folder.path(), "dead");
        let mut dead_log = LocalState::default();
        one_op(&dead, &mut dead_log, "t-1").await;
        card(&dead, None, 2, 1_000).await;
        me.housekeeping().await;
        let before = everything(folder.path()).await;

        me.forget("dead", true, 2_000).await.unwrap();
        assert!(me.listed().await["dead"].forgotten);
        let mine = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        let recorded = Forgot {
            id: "dead".into(),
            at: 2_000,
            seq: Some(1),
            card_at: Some(1_000),
            written: None,
        };
        assert_eq!(mine.forgot, vec![recorded]);
        // Nothing of the vault went: the log and the card of the device stay.
        let after = everything(folder.path()).await;
        assert!(
            before.keys().all(|k| after.contains_key(k)),
            "nothing is deleted"
        );
        // Another device reads the forget from the card.
        peer.housekeeping().await;
        assert!(peer.listed().await["dead"].forgotten);
        me.housekeeping().await;
        assert!(
            me.listed().await["dead"].forgotten,
            "no write since: it stays hidden"
        );

        // A new card of the device shows it again everywhere.
        card(&dead, None, 2, 1_500).await;
        peer.housekeeping().await;
        assert!(!peer.listed().await["dead"].forgotten);
        me.housekeeping().await;
        assert!(!me.listed().await["dead"].forgotten);
        assert!(
            load_forgot(&me.core.db).await.is_empty(),
            "the forget of a device that wrote again is dropped"
        );

        // So does a new file of its log.
        me.forget("dead", true, 4_000).await.unwrap();
        me.housekeeping().await;
        assert!(me.listed().await["dead"].forgotten);
        one_op(&dead, &mut dead_log, "t-2").await;
        me.housekeeping().await;
        assert!(!me.listed().await["dead"].forgotten);
    }

    /// No clock is held against another: a forgotten device whose clock
    /// runs far ahead stays hidden while it writes nothing, and one that
    /// writes again comes back however far ahead the forgetter's clock ran.
    #[tokio::test]
    async fn a_forget_holds_whatever_the_clocks_of_the_two_devices_say() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        let ahead = other(folder.path(), "ahead");
        card(&ahead, None, 2, now() + 365 * 24 * HOUR).await;
        me.housekeeping().await;
        me.forget("ahead", true, now()).await.unwrap();
        me.housekeeping().await;
        assert!(
            me.listed().await["ahead"].forgotten,
            "a card from the future is no write after the forget"
        );
        assert_eq!(
            load_forgot(&me.core.db).await.len(),
            1,
            "and the forget is not dropped"
        );

        let behind = other(folder.path(), "behind");
        card(&behind, None, 2, 10).await;
        me.housekeeping().await;
        me.forget("behind", true, now() + 365 * 24 * HOUR)
            .await
            .unwrap();
        me.housekeeping().await;
        assert!(me.listed().await["behind"].forgotten);
        card(&behind, None, 2, 11).await;
        me.housekeeping().await;
        assert!(
            !me.listed().await["behind"].forgotten,
            "a card written again, at any time of its clock"
        );
    }

    /// On a storage that tells the times of the server, a write the server
    /// dates after the forget brings the device back: an object that is
    /// neither its card nor its log (its name), told server against server.
    #[tokio::test]
    async fn a_write_the_server_dates_later_brings_the_device_back() {
        // The clock of the forgetter far behind the server, then far ahead:
        // neither says anything.
        for clock in [1, now() + 365 * 24 * HOUR] {
            let folder = tempfile::tempdir().unwrap();
            let server = Arc::new(Server::default());
            let mut me = device(folder.path(), Some(PqStanding::Holds(2))).await;
            me.engine = served(folder.path(), me.id(), &server, true);
            let dead = served(folder.path(), "dead", &server, true);
            card(&dead, None, 2, 10).await;
            me.cycle_end().await;
            let written = server.times.lock().unwrap()["devices/dead/card.bin"];
            let forget = Forgot {
                id: "dead".into(),
                at: clock,
                seq: None,
                card_at: Some(10),
                written: Some(written),
            };
            settings::set_json(&me.core.db, FORGOT_KEY, &[forget])
                .await
                .unwrap();
            me.cycle_end().await;
            assert!(me.listed().await["dead"].forgotten, "{clock}");
            assert_eq!(me.listed().await["dead"].last_write_at, Some(written));
            dead.publish_device_name("back again").await.unwrap();
            me.cycle_end().await;
            assert!(!me.listed().await["dead"].forgotten, "{clock}");
        }
    }

    /// The forgets kept on a move to the successor: the carry gives the
    /// logs new times of the server and the same seqs (a card, when there
    /// is one, goes with its own `at`; here there is none). Rebased, a
    /// forget there holds; with the times of before, every forgotten
    /// device would come back.
    #[tokio::test]
    async fn a_forget_holds_in_the_successor_once_rebased() {
        let folder = tempfile::tempdir().unwrap();
        let server = Arc::new(Server::default());
        let mut me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        me.engine = served(folder.path(), me.id(), &server, true);
        // The successor as the carry leaves it: the log of the dead device,
        // file 1, written by the carry just now; no card.
        let dead = served(folder.path(), "dead", &server, true);
        one_op(&dead, &mut LocalState::default(), "t-1").await;
        let before = Forgot {
            id: "dead".into(),
            at: 5,
            seq: Some(1),
            card_at: Some(4),
            written: Some(1),
        };
        settings::set_json(&me.core.db, FORGOT_KEY, std::slice::from_ref(&before))
            .await
            .unwrap();
        me.cycle_end().await;
        assert!(
            !me.listed().await["dead"].forgotten,
            "the times of the old server bring it back"
        );

        settings::set_json(&me.core.db, FORGOT_KEY, &rebased_forgot(vec![before]))
            .await
            .unwrap();
        me.cycle_end().await;
        assert!(
            me.listed().await["dead"].forgotten,
            "rebased, the forget holds"
        );
    }

    /// A device carried into a vault made anew lists there as it did in
    /// the vault before (QA 2026-12-10, R4-3): its last write is when it
    /// last wrote in the old vault, not when the carry wrote its objects,
    /// and its card is there with its own `at`, so its key is told. Once
    /// it moves and writes there itself, its own write is its last.
    #[tokio::test]
    async fn a_device_carried_into_a_vault_made_anew_keeps_its_last_write_and_its_card() {
        let (old_folder, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (was, server) = (Arc::new(Server::default()), Arc::new(Server::default()));
        let old_storage = |id: &str| {
            let storage = Served {
                inner: LocalDir::new(old_folder.path()),
                dated: true,
                server: was.clone(),
            };
            Engine::with_key(Box::new(storage), &Vmk([9; 32]), "vault-before", id)
        };
        // The vault before: a phone that wrote long ago, its log, its name
        // and its card.
        let phone = old_storage("phone");
        one_op(&phone, &mut LocalState::default(), "t-1").await;
        phone.publish_device_name("Phone").await.unwrap();
        card(&phone, Some(2), 2, 10).await;
        let last = *was.times.lock().unwrap().values().max().unwrap();

        // The carry, much later by the server.
        let mut me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        me.engine = served(folder.path(), me.id(), &server, true);
        server.clock.store(1_000_000, Ordering::SeqCst);
        let to = served(folder.path(), "carry", &server, true);
        let mut book = veydan_sync::carry::Book::default();
        veydan_sync::carry::round(&old_storage("carry"), &to, &mut book, &mut veydan_sync::carry::NoLedger, &mut |_| {})
            .await
            .unwrap();
        assert!(server.times.lock().unwrap()["devices/phone/log/00000001.bin"] > 1_000_000);
        me.cycle_end().await;
        let listed = me.listed().await;
        assert_eq!(listed["phone"].last_write_at, Some(last), "when it last wrote, not when it was carried");
        assert_eq!(listed["phone"].card_at, Some(10));
        assert_eq!(listed["phone"].key, DeviceKey::Confirmed);
        assert_eq!(listed["phone"].name, "Phone");

        // It moves and writes there itself.
        let moved = served(folder.path(), "phone", &server, true);
        card(&moved, Some(2), 2, 20).await;
        let own = server.times.lock().unwrap()["devices/phone/card.bin"];
        me.cycle_end().await;
        let listed = me.listed().await;
        assert_eq!(listed["phone"].last_write_at, Some(own));
        assert_eq!(listed["phone"].card_at, Some(20));
    }

    /// What this device judges to hold the key is never hidden, whoever
    /// forgot it.
    #[tokio::test]
    async fn a_device_judged_confirmed_here_is_never_hidden() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        card(&other(folder.path(), "holds"), Some(2), 2, 10).await;
        let forget = Forgot {
            id: "holds".into(),
            at: 1,
            seq: None,
            card_at: Some(10),
            written: None,
        };
        let theirs = DeviceCard::new(None, 1, 1, "", vec![forget]);
        other(folder.path(), "behind")
            .write_device_card(&theirs)
            .await
            .unwrap();
        me.housekeeping().await;
        let list = me.listed().await;
        assert_eq!(list["holds"].key, DeviceKey::Confirmed);
        assert!(!list["holds"].forgotten);
    }

    /// Every refusal of a forget, by its word.
    #[tokio::test]
    async fn a_forget_is_refused_by_its_words() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        card(&other(folder.path(), "holds"), Some(2), 2, now()).await;
        card(&other(folder.path(), "waits"), None, 2, now()).await;
        me.housekeeping().await;
        assert_eq!(
            word(me.forget("waits", false, 10).await),
            refusal::UNCONFIRMED
        );
        assert_eq!(word(me.forget(me.id(), true, 10).await), refusal::OWN);
        assert_eq!(
            word(me.forget("nobody", true, 10).await),
            refusal::NOT_LISTED
        );
        assert_eq!(word(me.forget("holds", true, 10).await), refusal::CONFIRMED);
        // A cycle that runs.
        let slot = me
            .sync
            .pause(std::time::Duration::from_secs(1))
            .await
            .unwrap();
        let busy = forget_within(
            &me.core,
            &me.sync,
            "waits",
            true,
            10,
            std::time::Duration::from_millis(10),
        )
        .await;
        assert_eq!(word(busy), crate::join::ERR_SYNC_RUNNING);
        drop(slot);
        // The app stands still for an update the network asks for.
        me.sync.stand_still(true);
        assert_eq!(
            word(me.forget("waits", true, 10).await),
            crate::STILL_FOR_UPDATE
        );
        me.sync.stand_still(false);
        assert!(
            load_forgot(&me.core.db).await.is_empty(),
            "nothing refused is kept"
        );
        me.forget("waits", true, 10).await.unwrap();

        // A storage that does not answer.
        let file = folder.path().join("not a folder");
        std::fs::write(&file, b"x").unwrap();
        let cut = device(&file, Some(PqStanding::Holds(2))).await;
        assert_eq!(
            word(cut.forget("waits", true, 10).await),
            refusal::UNREACHABLE
        );

        crate::join::leave(&me.core.db, me.sync.registry())
            .await
            .unwrap();
        assert_eq!(
            word(me.forget("waits", true, 10).await),
            refusal::NOT_JOINED
        );
    }

    /// Without the record here (the messenger not up, a product without
    /// it, a record of generation 0) a card that says «holds» cannot be
    /// told from a confirmed one: its forget is refused. One that says it
    /// holds nothing, or no card, may go; an id of before may go whatever
    /// its card says.
    #[tokio::test]
    async fn without_the_record_a_card_that_holds_is_not_forgotten() {
        for standing in [
            None,
            Some(PqStanding::None),
            Some(PqStanding::Unconfirmed { record: 0 }),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let me = device(folder.path(), standing).await;
            card(&other(folder.path(), "holds"), Some(2), 2, 10).await;
            card(&other(folder.path(), "waits"), None, 2, 10).await;
            other(folder.path(), "old-build")
                .publish_device_name("old")
                .await
                .unwrap();
            settings::set_json(&me.core.db, config::FORMER_DEVICES_KEY, &["before"])
                .await
                .unwrap();
            card(&other(folder.path(), "before"), Some(2), 2, 10).await;
            me.housekeeping().await;
            assert_eq!(
                me.listed().await["holds"].key,
                DeviceKey::Unknown,
                "{standing:?}"
            );
            assert_eq!(
                word(me.forget("holds", true, 10).await),
                refusal::CONFIRMED,
                "{standing:?}"
            );
            me.forget("waits", true, 10).await.unwrap();
            me.forget("old-build", true, 10).await.unwrap();
            me.forget("before", true, 10).await.unwrap();
            let forgotten: BTreeSet<String> = load_forgot(&me.core.db)
                .await
                .into_iter()
                .map(|f| f.id)
                .collect();
            assert_eq!(
                forgotten,
                ["before", "old-build", "waits"].map(String::from).into()
            );
        }
    }

    /// A card that did not come is no «no card»: «unknown» in the list,
    /// and the forget is refused as the vault not answering. A card that
    /// does not open (another ident) is «unknown».
    #[tokio::test]
    async fn a_card_that_does_not_come_or_open_is_unknown_and_never_none() {
        let folder = tempfile::tempdir().unwrap();
        let server = Arc::new(Server::default());
        let mut me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        me.engine = served(folder.path(), me.id(), &server, false);
        card(&other(folder.path(), "holds"), Some(2), 2, 10).await;
        // The card of «holds» under the name of «moved»: it does not open.
        let path = |id: &str| folder.path().join(format!("devices/{id}/card.bin"));
        std::fs::create_dir_all(path("moved").parent().unwrap()).unwrap();
        std::fs::copy(path("holds"), path("moved")).unwrap();
        server.cards_down.store(true, Ordering::SeqCst);
        assert!(me.housekeeping().await.is_empty());
        let list = me.listed().await;
        assert_eq!(list["holds"].key, DeviceKey::Unknown);
        assert_eq!(list["holds"].card_at, None);
        server.cards_down.store(false, Ordering::SeqCst);
        me.housekeeping().await;
        let list = me.listed().await;
        assert_eq!(
            list["holds"].key,
            DeviceKey::Confirmed,
            "read again once it comes"
        );
        assert_eq!(list["moved"].key, DeviceKey::Unknown);

        // The forget reads the vault itself (the folder of the config): a
        // card that does not come there is the vault not answering.
        let cut = device(folder.path(), Some(PqStanding::Holds(2))).await;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path("holds"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let refused = word(cut.forget("holds", true, 10).await);
        std::fs::set_permissions(path("holds"), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(refused, refusal::UNREACHABLE);
        cut.forget("moved", true, 10).await.unwrap();
    }

    /// On Veydan Cloud a name or a card is read only when the server dates
    /// it anew: a cycle after one that changed nothing reads none, however
    /// often the status was asked, by a widget or by the screen of the
    /// devices. Elsewhere they are read an hour after the last read, or
    /// after the screen of the devices asked (`sync_status` with
    /// `fresh_devices`); the widgets that ask the status at each of its
    /// events read nothing.
    #[tokio::test]
    async fn the_names_and_cards_are_read_again_only_when_they_change() {
        let folder = tempfile::tempdir().unwrap();
        for dated in [true, false] {
            let server = Arc::new(Server::default());
            let mut me = device(
                &folder.path().join(dated.to_string()),
                Some(PqStanding::Holds(2)),
            )
            .await;
            let vault = folder.path().join(dated.to_string());
            me.engine = served(&vault, me.id(), &server, dated);
            let peer = served(&vault, "peer", &server, dated);
            peer.publish_device_name("a phone").await.unwrap();
            card(&peer, Some(2), 2, 10).await;
            me.cycle_end().await;
            assert!(server.reads(me.id()) > 0);
            server.forget_reads();
            for _ in 0..3 {
                me.status(false).await;
                me.cycle_end().await;
            }
            assert_eq!(
                server.reads(me.id()),
                0,
                "dated {dated}: nothing changed, nothing is read"
            );
            assert_eq!(me.listed().await["peer"].key, DeviceKey::Confirmed);
            assert_eq!(me.listed().await["peer"].name, "a phone");
            if dated {
                me.housekeeping().await;
                assert_eq!(server.reads(me.id()), 0, "the times tell nothing new");
            }

            card(&peer, None, 2, 11).await;
            me.status(false).await;
            me.cycle_end().await;
            let seen = me.listed().await["peer"].key;
            match dated {
                true => {
                    assert_eq!(server.reads(me.id()), 1, "only the card written anew");
                    assert_eq!(seen, DeviceKey::Unconfirmed);
                }
                false => {
                    assert_eq!(server.reads(me.id()), 0, "within the hour");
                    me.housekeeping().await;
                    assert!(server.reads(me.id()) > 0, "the screen of the devices asked");
                    assert_eq!(me.listed().await["peer"].key, DeviceKey::Unconfirmed);
                }
            }
        }
    }

    /// A leave writes over the card that said «holds»; the settings of the
    /// cards go with the binding.
    #[tokio::test]
    async fn a_leave_withdraws_the_card_and_clears_what_the_cards_kept() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), Some(PqStanding::Holds(2))).await;
        card(&other(folder.path(), "waits"), None, 2, 10).await;
        me.housekeeping().await;
        me.forget("waits", true, 10).await.unwrap();
        for key in [FORGOT_KEY, CARD_KEY, READS_KEY] {
            assert!(settings::get(&me.core.db, key).await.is_some(), "{key}");
        }
        // Not while the app stands still for an update.
        me.sync.stand_still(true);
        withdraw_card(&me.core, &me.sync, 15).await;
        let kept = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!(kept.held, Some(2));
        me.sync.stand_still(false);
        withdraw_card(&me.core, &me.sync, 20).await;
        let last = me.engine.read_device_card(me.id()).await.unwrap().unwrap();
        assert_eq!((last.held, last.record, last.at), (None, 2, 20));
        assert_eq!(last.forgot.len(), 1);
        crate::join::leave(&me.core.db, me.sync.registry())
            .await
            .unwrap();
        for key in [FORGOT_KEY, CARD_KEY, READS_KEY] {
            assert_eq!(settings::get(&me.core.db, key).await, None, "{key}");
        }
    }

    /// The list a build before the cards kept reads, every new field at
    /// its default.
    #[tokio::test]
    async fn a_list_kept_by_a_build_before_the_cards_reads() {
        let folder = tempfile::tempdir().unwrap();
        let me = device(folder.path(), None).await;
        let kept = format!(
            r#"[{{"id":"{}","name":"","own":true}},{{"id":"pc","name":"PC","own":false}}]"#,
            me.id()
        );
        settings::set(&me.core.db, "sync_devices", &kept)
            .await
            .unwrap();
        let list = me.listed().await;
        assert_eq!(list.len(), 2);
        assert_eq!(list[me.id()].name, "this one");
        let pc = &list["pc"];
        assert_eq!(
            (
                pc.name.as_str(),
                pc.key,
                pc.generation,
                pc.card_at,
                pc.last_write_at
            ),
            ("PC", DeviceKey::Unknown, None, None, None)
        );
        assert!(!pc.former_own && !pc.carried && !pc.forgotten);
    }

    #[test]
    fn the_key_of_a_card_against_the_record_known_here() {
        let card = |held, record| DeviceCard::new(held, record, 1, "", Vec::new());
        assert_eq!(
            key_of(Some(&card(Some(2), 2)), Some(2)),
            DeviceKey::Confirmed
        );
        assert_eq!(
            key_of(Some(&card(Some(2), 2)), Some(3)),
            DeviceKey::Unconfirmed
        );
        assert_eq!(
            key_of(Some(&card(Some(2), 3)), Some(2)),
            DeviceKey::Unconfirmed,
            "it knows its own record is later"
        );
        assert_eq!(
            key_of(Some(&card(None, 0)), Some(1)),
            DeviceKey::Unconfirmed
        );
        assert_eq!(key_of(Some(&card(Some(2), 2)), None), DeviceKey::Unknown);
        assert_eq!(key_of(None, Some(2)), DeviceKey::Unknown);
    }

    async fn everything(folder: &Path) -> BTreeMap<String, Vec<u8>> {
        let storage = LocalDir::new(folder);
        let mut out = BTreeMap::new();
        for key in storage.list("").await.unwrap() {
            out.insert(key.clone(), storage.get(&key).await.unwrap().unwrap());
        }
        out
    }
}
