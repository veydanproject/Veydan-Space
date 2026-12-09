// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Notes of channels on the wire (internal/communities-wire.md §7): a
//! rumor sealed and gift-wrapped by NIP-59. Built and opened by the one
//! builder of the messenger's gift wraps (`messenger_giftwrap`), without
//! the messenger's services: a note to a keeper is wrapped to the keeper's
//! own key, which the messenger never holds.
//!
//! The outer layer is the messenger's in both of its forms
//! (internal/pq-plan.md §3, task 6): hybrid with ML-KEM-768 when the
//! messenger holds a post-quantum key of the receiver, NIP-44 when the
//! relays said that the receiver has no key record (decision D5). The key
//! is asked of the messenger's keyring ([`PqKeyring`], lent by the app,
//! the runtime's in the SDK) for every wrap; a key held gives the hybrid
//! form and nothing else, and a seal or an answer that fails is the
//! failure of the send, never NIP-44 in its place (decision D4).
//!
//! Silence is not «no record» (row 138 of §11 of the plan, round 4): a
//! note goes by the word of the relays as a message does. While they
//! have said nothing of the receiver nothing is built
//! (`pq_peer_key_unknown`, of my own account `pq_own_key_unknown`), and
//! the sender tries again: the row of the outbox after the first wait
//! of a row every time (`outbox::row_failed`), a command by the hand
//! that gave it. [`note_by_word`] and [`own_note`]
//! build every note the engine sends; [`note_held`] is for the one note
//! that carries nothing and that nobody sends again, the wake of a
//! keeper (the tests `no_classic_wrap_leaves_the_channels` and
//! `only_the_wake_takes_what_is_held`).
//!
//! Two rumor kinds: 30079 for a note to somebody else (`channel.*`,
//! `keeper.master`), 30078 for a note to my own devices
//! (`own.channel_keys`).

use messenger_core::envelope::{KIND_OWN_RUMOR, KIND_PEER_NOTE_RUMOR};
use messenger_core::outbound::WireEvent;
use messenger_core::{EventId, MessengerError, PubKey, Result};
pub use messenger_giftwrap::{is_hybrid, Held, KemPublicKey, KemSecret, KeyFuture, PqKeyring, SealError, Unopened};
use messenger_giftwrap::Kems;
use nostr::key::Keys;
use nostr::prelude::*;
use std::sync::Arc;

/// The rumor of a note to somebody else.
pub const KIND_NOTE: u16 = KIND_PEER_NOTE_RUMOR;
/// The rumor of a note to my own devices.
pub const KIND_OWN: u16 = KIND_OWN_RUMOR;
/// The kind of a gift wrap.
pub const KIND_WRAP: u16 = 1059;

fn crypto(e: impl std::fmt::Display) -> MessengerError {
    MessengerError::Crypto(e.to_string())
}

fn sealing(e: SealError) -> MessengerError {
    match e {
        SealError::TooLong(n) => MessengerError::Invalid(format!("a note of {n} bytes does not fit the event of a wrap")),
        SealError::Failed(why) => MessengerError::Crypto(format!("the note was not sealed: {why}")),
        // The refusal of the messenger under its own code, as a message
        // has it: the page tells it from a failure.
        SealError::NoWord(code) => MessengerError::Invalid(code),
    }
}

/// Whether `e` is the refusal of a note the relays have said nothing
/// for yet ([`PEER_KEY_UNKNOWN`], [`OWN_KEY_UNKNOWN`]): tried again
/// later, never a failure of the note.
pub fn is_no_word(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == PEER_KEY_UNKNOWN || code == OWN_KEY_UNKNOWN)
}

/// The relays have not said whether the receiver of a note has a key
/// record: the code of the messenger (`messenger_dm::PEER_KEY_UNKNOWN`).
pub const PEER_KEY_UNKNOWN: &str = "pq_peer_key_unknown";
/// The same of my own account (`messenger_dm::OWN_KEY_UNKNOWN`).
pub const OWN_KEY_UNKNOWN: &str = "pq_own_key_unknown";

fn wire(event: Event) -> Result<WireEvent> {
    Ok(WireEvent { id: EventId::parse(&event.id.to_hex()).ok_or_else(|| crypto("event id"))?, json: serde_json::to_value(&event)? })
}

fn rumor(from: &Keys, kind: u16, to: PublicKey, content: &str, created_at: i64) -> UnsignedEvent {
    let mut r = EventBuilder::new(Kind::from(kind), content)
        .tag(Tag::public_key(to))
        .custom_created_at(Timestamp::from_secs(created_at.max(0) as u64))
        .finalize_unsigned(from.public_key());
    r.ensure_id();
    r
}

/// The mark on the outside of the wrap of every note of the channels,
/// `["channel", "1"]`, as the messenger's `pushtags::CHANNEL` and the push
/// plugin's `Keeper.kt` name it.
pub const PUSH_MARK: &str = "channel";

/// Whether the outside of `wrap` carries [`PUSH_MARK`]: a note of the
/// channels, whatever it holds (no key is needed to tell).
pub fn is_marked(wrap: &serde_json::Value) -> bool {
    wrap["tags"].as_array().is_some_and(|t| t.iter().any(|t| t[0] == PUSH_MARK && t[1] == "1"))
}

/// The keyring of the messenger a service seals and opens with: none in
/// the tools and the tests that play a client without the layer, whose
/// notes go under NIP-44 (the app lends its own, the module does not run
/// without it).
pub type Pq = Option<Arc<dyn PqKeyring>>;

/// A note from `from` to `to`, by the word of the relays about `to`
/// ([`PqKeyring::seal_key_by_word`]): hybrid to a key the messenger
/// holds of `to` (the relays asked first, a few seconds at most), NIP-44
/// only when the relays said that `to` has no key record, and an error
/// with neither ([`is_no_word`]): nothing is built, and the sender tries
/// again. Every note to somebody goes this way — the keys of a channel
/// and the secret of its link (`channel.issue`, `channel.upload_keys`,
/// `channel.ticket`, `channel.ticket_use`, `keeper.master`), the state of
/// its keeper (`keeper.handover`), the words a person typed
/// (`channel.request`, `channel.level_request`, the reasons of the
/// answers), and the rest with them: no note leaves under NIP-44 because
/// a relay was silent. Without a keyring (the tools and the tests that
/// play a client without the layer) there is nobody to ask: NIP-44.
pub async fn note_by_word(pq: &Pq, from: &Keys, to: &PubKey, content: &str, created_at: i64) -> Result<WireEvent> {
    let kem = key_by_word(pq, to).await?;
    wrap_note(from, to, kem.as_ref(), content, created_at)
}

/// Whether [`note_by_word`] to `to` can be built now: asked before
/// anything the note is to tell of is put anywhere (the state of a
/// keeper on the hosts, the row of a request to be let in).
pub async fn word_for(pq: &Pq, to: &PubKey) -> Result<()> {
    key_by_word(pq, to).await.map(|_| ())
}

async fn key_by_word(pq: &Pq, to: &PubKey) -> Result<Option<KemPublicKey>> {
    let Some(pq) = pq else { return Ok(None) };
    let to = PublicKey::from_hex(to.as_hex()).map_err(crypto)?;
    pq.seal_key_by_word(&to).await.map_err(sealing)
}

/// A note to my own devices ([`wrap_own`]), by the word of the relays
/// about my own account, said in this session: hybrid to the key of my
/// account, NIP-44 when they said it has no record, an error with
/// neither (`pq_own_key_unknown`; the keys of my channels go in such a
/// note, `own.channel_keys`). The messenger waits for that word once, a
/// few seconds at most (decision D23).
pub async fn own_note(pq: &Pq, keys: &Keys, content: &str, created_at: i64) -> Result<WireEvent> {
    let me = PubKey::parse(&keys.public_key().to_hex()).ok_or_else(|| crypto("my key"))?;
    let kem = key_by_word(pq, &me).await?;
    wrap_own(keys, kem.as_ref(), content, created_at)
}

/// A note from `from` to `to` sealed to the key the messenger holds of
/// `to` now, asking nobody ([`PqKeyring::seal_key`] without a wait):
/// NIP-44 when it holds none, whatever the relays would say. Only for a
/// note that carries no key, no secret and no word of a person, and that
/// nobody sends again when it is refused: the wake of a keeper
/// (`channel.wake`, the module's `wake.rs`), which names the channel
/// and nothing else and is late or lost if it waits. Everything else is
/// [`note_by_word`].
pub async fn note_held(pq: &Pq, from: &Keys, to: &PubKey, content: &str, created_at: i64) -> Result<WireEvent> {
    let kem = match pq {
        Some(pq) => pq.seal_key(&PublicKey::from_hex(to.as_hex()).map_err(crypto)?, false).await.map_err(sealing)?,
        None => None,
    };
    wrap_note(from, to, kem.as_ref(), content, created_at)
}

/// A note from `from` to `to`: rumor 30079, sealed by `from`, wrapped to
/// `to` (hybrid when `kem`, the post-quantum key of `to`, is given),
/// marked [`PUSH_MARK`] outside. No note of the channels is read as a
/// message, and the recipient's push server pushes an unmarked wrap to
/// its key as a direct message: a join to the keeper's inbox (the owner's
/// key, wire §3 `inbox`) rang "New message" (ROO-633), so did an answer
/// to an invitation to the one who invited (ROO-645). Marked, the push is
/// the keeper's: shown to nobody, the app takes a turn.
///
/// For the tests and the tools, which play a client: the app builds its
/// notes by [`note_by_word`], which asks the keyring for `kem`.
pub fn wrap_note(from: &Keys, to: &PubKey, kem: Option<&KemPublicKey>, content: &str, created_at: i64) -> Result<WireEvent> {
    let receiver = PublicKey::from_hex(to.as_hex()).map_err(crypto)?;
    let r = rumor(from, KIND_NOTE, receiver, content, created_at);
    marked(from, &receiver, kem, r)
}

/// The one gift wrap of the channels: `messenger_giftwrap::gift_wrap`,
/// [`PUSH_MARK`] outside and then `p`, as NIP-59 builders put them.
fn marked(from: &Keys, receiver: &PublicKey, kem: Option<&KemPublicKey>, rumor: UnsignedEvent) -> Result<WireEvent> {
    let mark = Tag::parse([PUSH_MARK, "1"]).map_err(crypto)?;
    wire(messenger_giftwrap::gift_wrap(from, receiver, kem, rumor, vec![mark]).map_err(sealing)?)
}

/// A note to my own devices: rumor 30078, sealed and wrapped to my key
/// (and to `kem`, the post-quantum key of my account, when given), marked
/// as [`wrap_note`]: my push server would push it to my other phone as a
/// direct message. For the tests and the tools, as [`wrap_note`]; the
/// app builds by [`own_note`].
pub fn wrap_own(keys: &Keys, kem: Option<&KemPublicKey>, content: &str, created_at: i64) -> Result<WireEvent> {
    let me = keys.public_key();
    let r = rumor(keys, KIND_OWN, me, content, created_at);
    marked(keys, &me, kem, r)
}

/// A note opened: who sealed it (the seal's signature, which the rumor's
/// author must match), its kind, its content and its date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    /// The id of the rumor, made again from what it holds: the same on
    /// every copy and every wrap of one note (a replay, a second relay,
    /// the door of the messenger), new for a note sent again.
    pub id: String,
    pub sender: PubKey,
    pub kind: u16,
    pub content: String,
    pub created_at: i64,
}

/// Opens a gift wrap with `keys` and no post-quantum key; `Err` when it is
/// not for them or does not hold together (a hybrid wrap among them).
pub fn open(keys: &Keys, wrap: &serde_json::Value) -> Result<Opened> {
    open_held(keys, None, wrap).map_err(crypto)
}

/// Opens a gift wrap with `keys` and the post-quantum keys `held` of this
/// device, in either form. [`Unopened::Sealed`]: a hybrid wrap this device
/// cannot open now (no secret of the account, or not the one it was sealed
/// to) — to be kept until the secret comes, never dropped as foreign.
pub fn open_held(keys: &Keys, held: Option<&Held>, wrap: &serde_json::Value) -> std::result::Result<Opened, Unopened> {
    let event: Event = serde_json::from_value(wrap.clone()).map_err(|_| Unopened::Refused("not an event"))?;
    if event.kind.as_u16() != KIND_WRAP {
        return Err(Unopened::Refused("not a gift wrap"));
    }
    // The seal says who sealed; a rumor that names somebody else is a
    // forgery of its author (checked there).
    let u = messenger_giftwrap::open(keys, Kems::of(held), &event)?;
    let mut rumor = u.rumor.clone();
    rumor.id = None;
    rumor.ensure_id();
    Ok(Opened {
        id: rumor.id.map(|i| i.to_hex()).unwrap_or_default(),
        sender: PubKey::parse(&u.sender.to_hex()).ok_or(Unopened::Refused("sender"))?,
        kind: u.rumor.kind.as_u16(),
        content: u.rumor.content.clone(),
        created_at: u.rumor.created_at.as_secs() as i64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(k: &Keys) -> PubKey {
        PubKey::parse(&k.public_key().to_hex()).unwrap()
    }

    #[test]
    fn a_note_opens_for_its_receiver_only() {
        let (a, b, c) = (Keys::generate(), Keys::generate(), Keys::generate());
        let w = wrap_note(&a, &pk(&b), None, "{\"v\":1,\"t\":\"channel.leave\"}", 1_760_000_000).unwrap();
        let o = open(&b, &w.json).unwrap();
        assert_eq!((o.sender, o.kind, o.created_at), (pk(&a), KIND_NOTE, 1_760_000_000));
        assert!(o.content.contains("channel.leave"));
        assert!(open(&c, &w.json).is_err());
        assert!(!w.json.to_string().contains("channel.leave"), "nothing of it on the outside");
        let own = wrap_own(&a, None, "{}", 5).unwrap();
        assert_eq!(open(&a, &own.json).unwrap().kind, KIND_OWN);
    }

    /// Every note of the channels carries the mark of the push outside, to
    /// a keeper or to a person, and to my own devices, and opens as any
    /// note: none is read as a message, and an unmarked one is pushed as a
    /// direct message ("New message" for `channel.invite_reply`, ROO-645).
    #[test]
    fn every_note_is_marked_outside() {
        use crate::wire::{
            T_ADMIT, T_INVITE, T_INVITE_REPLY, T_ISSUE, T_JOIN, T_KEEPER_HANDOVER, T_KEEPER_MASTER, T_LEAVE, T_LEVEL_REQUEST, T_LEVEL_RESOLVE, T_MISSED, T_NOT_LET_IN,
            T_REBUNDLE, T_REJECTED, T_REQUEST, T_TICKET, T_TICKET_REQUEST, T_TICKET_USE, T_TRANSFER_DECLINE, T_TRANSFER_OFFER, T_UPLOAD_KEYS,
        };
        let (a, b) = (Keys::generate(), Keys::generate());
        let mark = |w: &WireEvent| w.json["tags"].as_array().unwrap().iter().filter(|t| t[0] == PUSH_MARK).cloned().collect::<Vec<_>>();
        let all = [
            T_JOIN, T_REQUEST, T_INVITE, T_INVITE_REPLY, T_ADMIT, T_REJECTED, T_ISSUE, T_REBUNDLE, T_NOT_LET_IN, T_MISSED, T_LEAVE, T_KEEPER_MASTER,
            T_LEVEL_REQUEST, T_LEVEL_RESOLVE, T_KEEPER_HANDOVER, T_TRANSFER_OFFER, T_TRANSFER_DECLINE, T_TICKET_REQUEST, T_TICKET, T_TICKET_USE, T_UPLOAD_KEYS,
        ];
        for t in all {
            let content = format!("{{\"v\":1,\"t\":\"{t}\"}}");
            let w = wrap_note(&a, &pk(&b), None, &content, 1_760_000_000).unwrap();
            assert_eq!(mark(&w), vec![serde_json::json!([PUSH_MARK, "1"])], "{t}");
            assert!(open(&b, &w.json).unwrap().content.contains(t));
            let own = wrap_own(&a, None, &content, 1_760_000_000).unwrap();
            assert_eq!(mark(&own), vec![serde_json::json!([PUSH_MARK, "1"])], "own {t}");
        }
    }

    /// A keyring that answers `key` for everybody, or fails.
    struct Ring(Option<KemPublicKey>, bool);

    impl PqKeyring for Ring {
        fn seal_key<'a>(&'a self, _whom: &'a PublicKey, _wait: bool) -> KeyFuture<'a> {
            let (key, fail) = (self.0.clone(), self.1);
            Box::pin(async move {
                if fail {
                    return Err(SealError::Failed("the store does not read".into()));
                }
                Ok(key)
            })
        }
        fn seal_key_by_word<'a>(&'a self, whom: &'a PublicKey) -> KeyFuture<'a> {
            self.seal_key(whom, true)
        }
        fn held(&self) -> Option<Arc<Held>> {
            None
        }
    }

    /// A keyring that holds no key and whose relays say nothing: the
    /// word is not here, of anybody.
    struct Silent;

    impl PqKeyring for Silent {
        fn seal_key<'a>(&'a self, _whom: &'a PublicKey, _wait: bool) -> KeyFuture<'a> {
            Box::pin(async { Ok(None) })
        }
        fn seal_key_by_word<'a>(&'a self, _whom: &'a PublicKey) -> KeyFuture<'a> {
            Box::pin(async { Err(SealError::NoWord(PEER_KEY_UNKNOWN.into())) })
        }
        fn held(&self) -> Option<Arc<Held>> {
            None
        }
    }

    /// Row 138, round 4: while the relays have said nothing of the
    /// receiver no note is built, to somebody or to my own devices, and
    /// the refusal is the messenger's code, told from a failure; only the
    /// note that takes what is held (the wake) is built, under NIP-44.
    #[tokio::test]
    async fn a_note_is_not_built_into_the_silence_of_the_relays() {
        let (a, b) = (Keys::generate(), Keys::generate());
        let pq: Pq = Some(Arc::new(Silent));
        let refused = note_by_word(&pq, &a, &pk(&b), "{\"v\":1,\"t\":\"channel.issue\"}", 1).await.unwrap_err();
        assert!(is_no_word(&refused) && matches!(&refused, MessengerError::Invalid(code) if code == PEER_KEY_UNKNOWN), "{refused}");
        assert!(is_no_word(&word_for(&pq, &pk(&b)).await.unwrap_err()));
        assert!(is_no_word(&own_note(&pq, &a, "{}", 1).await.unwrap_err()));
        let wake = note_held(&pq, &a, &pk(&b), "{\"v\":1,\"t\":\"channel.wake\"}", 1).await.unwrap();
        assert!(!is_hybrid(wake.json["content"].as_str().unwrap()));
        let failing: Pq = Some(Arc::new(Ring(None, true)));
        assert!(!is_no_word(&note_by_word(&failing, &a, &pk(&b), "{}", 1).await.unwrap_err()), "a failure is no refusal");
    }

    fn secret(byte: u8) -> KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    /// To a receiver whose key the keyring holds a note and a note of mine
    /// are hybrid: the nsec alone opens neither, the secret does, to the
    /// same rumor, sender and mark. Without a key, NIP-44 that a NIP-59
    /// reader opens. A keyring that fails builds nothing, and no keyring
    /// at all (the tools) is NIP-44.
    #[tokio::test]
    async fn a_note_is_hybrid_to_a_key_held_and_nip44_to_none() {
        let (a, b) = (Keys::generate(), Keys::generate());
        let kem = secret(3);
        let held = Held::new(secret(3), 1);
        let pq: Pq = Some(Arc::new(Ring(Some(kem.public_key().clone()), false)));
        let w = note_by_word(&pq, &a, &pk(&b), "{\"v\":1,\"t\":\"channel.leave\"}", 1_760_000_000).await.unwrap();
        assert!(is_hybrid(w.json["content"].as_str().unwrap()));
        assert!(is_marked(&w.json));
        assert!(open(&b, &w.json).is_err(), "not with the nsec alone");
        assert_eq!(open_held(&b, None, &w.json).err(), Some(Unopened::Sealed), "a hybrid wrap waits");
        let o = open_held(&b, Some(&held), &w.json).unwrap();
        assert_eq!((o.sender, o.kind, o.created_at), (pk(&a), KIND_NOTE, 1_760_000_000));
        assert!(open_held(&Keys::generate(), Some(&held), &w.json).is_err(), "nor with the secret and another nsec");
        let own = own_note(&pq, &a, "{}", 5).await.unwrap();
        assert!(is_hybrid(own.json["content"].as_str().unwrap()));
        assert_eq!(open_held(&a, Some(&held), &own.json).unwrap().kind, KIND_OWN);

        for pq in [Some(Arc::new(Ring(None, false)) as Arc<dyn PqKeyring>), None] {
            let held = note_held(&pq, &a, &pk(&b), "{\"t\":\"channel.wake\"}", 1_760_000_000).await.unwrap();
            assert!(!is_hybrid(held.json["content"].as_str().unwrap()));
            let w = note_by_word(&pq, &a, &pk(&b), "{\"t\":\"channel.leave\"}", 1_760_000_000).await.unwrap();
            assert!(!is_hybrid(w.json["content"].as_str().unwrap()));
            let event: Event = serde_json::from_value(w.json.clone()).unwrap();
            let gift = nostr::nips::nip59::UnwrappedGift::from_gift_wrap(&b, &event).unwrap();
            assert_eq!(gift.sender, a.public_key());
            assert_eq!(w.json["tags"], serde_json::json!([[PUSH_MARK, "1"], ["p", b.public_key().to_hex()]]));
        }

        let failing: Pq = Some(Arc::new(Ring(Some(kem.public_key().clone()), true)));
        assert!(note_by_word(&failing, &a, &pk(&b), "{}", 1).await.is_err(), "nothing sealed, NIP-44 neither");
        assert!(note_held(&failing, &a, &pk(&b), "{}", 1).await.is_err());
        assert!(own_note(&failing, &a, "{}", 1).await.is_err());
    }

    /// The bounds of a note are those of every wrap of the messenger, the
    /// same in both forms: a rumor of `MAX_RUMOR_BYTES` goes hybrid within
    /// the event a relay takes, one past it is refused before anything
    /// goes, in either form.
    #[test]
    fn a_note_is_bounded_as_every_wrap_in_both_forms() {
        let (a, b) = (Keys::generate(), Keys::generate());
        let kem = secret(4);
        // The JSON of the rumor around the content: the content alone is
        // made to fill it to the bound.
        let probe = rumor(&a, KIND_NOTE, b.public_key(), "", 1_760_000_000).as_json().len();
        let fits = "x".repeat(messenger_giftwrap::MAX_RUMOR_BYTES - probe);
        for key in [Some(kem.public_key()), None] {
            let w = wrap_note(&a, &pk(&b), key, &fits, 1_760_000_000).unwrap();
            let bytes = w.json.to_string().len();
            assert!(bytes <= messenger_giftwrap::MAX_EVENT_BYTES, "{bytes}");
            println!("MEASURED the largest note, {}: {bytes} bytes", if key.is_some() { "hybrid" } else { "NIP-44" });
            let over = "x".repeat(messenger_giftwrap::MAX_RUMOR_BYTES - probe + 1);
            assert!(matches!(wrap_note(&a, &pk(&b), key, &over, 1_760_000_000), Err(MessengerError::Invalid(_))));
        }
    }

    /// The code of the engine, the module and the SDK outside this file
    /// and the tests: each file with what stands before its test module.
    fn sources() -> Vec<(std::path::PathBuf, String)> {
        fn skipped(path: &std::path::Path) -> bool {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name == "notes.rs" || name == "testkit.rs" || name.ends_with("_tests.rs") || name.starts_with("scenarios") || path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "bin" | "bench" | "target")))
        }
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") && !skipped(&path) {
                    out.push(path);
                }
            }
        }
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let roots = [here.join("src"), here.join("../src"), here.join("../../../sdk/src"), here.join("../../../sdk/vbridge/src")];
        let mut files = Vec::new();
        for root in &roots {
            walk(root, &mut files);
        }
        assert!(files.len() > 60, "the sources are here: {}", files.len());
        assert!(files.iter().any(|f| f.ends_with("wake.rs")) && files.iter().any(|f| f.ends_with("channels_host.rs")), "the module and the SDK are read");
        files
            .into_iter()
            .map(|path| {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let code = text.split("#[cfg(test)]\nmod ").next().unwrap_or("").to_string();
                (path, code)
            })
            .collect()
    }

    /// No note of the channels leaves but by the one builder, which asks
    /// the keyring of the messenger: the sources of the engine, the module
    /// and the SDK that runs the engine are read for the builders of a
    /// gift wrap and for a bare NIP-44 outside `notes.rs`. Tests, the
    /// testkit and the tools of the command line play clients and are not
    /// read.
    #[test]
    fn no_classic_wrap_leaves_the_channels() {
        const BUILDERS: [&str; 9] = [
            "GiftWrapBuilder",
            "UnwrappedGift",
            "EventBuilder::gift_wrap",
            "messenger_giftwrap::gift_wrap",
            "messenger_giftwrap::outer",
            "nip44::encrypt",
            "nip44::decrypt",
            "wrap_note(",
            "wrap_own(",
        ];
        let mut found = Vec::new();
        for (path, code) in sources() {
            for line in code.lines() {
                let line = line.split("//").next().unwrap_or("");
                for b in BUILDERS {
                    if line.contains(b) && !line.contains(&format!("fn {b}")) {
                        found.push(format!("{}: {}", path.display(), line.trim()));
                    }
                }
            }
        }
        assert!(found.is_empty(), "a gift wrap built past `notes::note_by_word` / `notes::own_note`:\n{}", found.join("\n"));
    }

    /// Row 138, round 4: [`note_held`] seals to what the messenger holds
    /// and goes under NIP-44 when it holds nothing, whatever the relays
    /// would say. One note is built so, the wake of a keeper in the
    /// module's `wake.rs`; nothing else in the engine, the module or the
    /// SDK names it, and a note that carries anything is
    /// [`note_by_word`].
    #[test]
    fn only_the_wake_takes_what_is_held() {
        let mut found = Vec::new();
        for (path, code) in sources() {
            for line in code.lines() {
                let line = line.split("//").next().unwrap_or("");
                if line.contains("note_held(") || line.contains(".seal_key(") {
                    found.push(format!("{}: {}", path.display(), line.trim()));
                }
            }
        }
        assert_eq!(found.len(), 1, "one note takes what is held, the wake:\n{}", found.join("\n"));
        assert!(found[0].contains("wake.rs") && found[0].contains("note_held("), "{found:?}");
    }
}
