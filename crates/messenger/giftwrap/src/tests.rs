// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

use super::*;
use nostr::nips::nip59::UnwrappedGift;
use veydan_pq::AccountSecret;

fn kem_of(byte: u8) -> KemSecret {
    AccountSecret::from_bytes([byte; 32]).kem()
}

fn rumor(author: &Keys, receiver: &PublicKey, text: &str) -> UnsignedEvent {
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, text).tag(Tag::public_key(*receiver)).finalize_unsigned(author.public_key());
    rumor.ensure_id();
    rumor
}

/// A key made of a label, for the golden wrap: nothing secret is written
/// anywhere, the label is the whole of it.
fn labelled(label: &str) -> [u8; 32] {
    Sha256::digest(label.as_bytes()).into()
}

fn resigned(event: &Event, content: String) -> Event {
    EventBuilder::new(event.kind, content)
        .tags(event.tags.clone().to_vec())
        .custom_created_at(event.created_at)
        .finalize(&Keys::generate())
        .unwrap()
}

#[test]
fn a_hybrid_wrap_does_not_open_with_the_nsec_alone_and_opens_with_the_secret_beside_it() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    let sent = rumor(&alice, &bob.public_key(), "for the two keys");
    let wrap = gift_wrap(&alice, &bob.public_key(), Some(kem.public_key()), sent.clone(), vec![]).unwrap();
    assert_eq!(wrap.kind, Kind::GiftWrap);
    assert!(wrap.verify().is_ok());
    assert!(is_hybrid(&wrap.content));

    // The nsec alone: every way a client without the secret has.
    assert_eq!(open(&bob, None, &wrap).unwrap_err(), Unopened::Sealed);
    assert!(UnwrappedGift::from_gift_wrap(&bob, &wrap).is_err(), "nostr's own unwrap");
    assert!(nip44::decrypt(bob.secret_key(), &wrap.pubkey, &wrap.content).is_err(), "NIP-44 over the content");
    // The nsec and the secret of another account, or of another generation.
    assert_eq!(open(&bob, Some(&kem_of(2)), &wrap).unwrap_err(), Unopened::Sealed);
    // The secret without the nsec.
    assert_eq!(open(&Keys::generate(), Some(&kem), &wrap).unwrap_err(), Unopened::Sealed);

    // Both.
    let opened = open(&bob, Some(&kem), &wrap).unwrap();
    assert!(opened.hybrid);
    assert_eq!(opened.sender, alice.public_key());
    assert_eq!(opened.rumor.id, sent.id);
    assert_eq!(opened.rumor.content, "for the two keys");
    // The seal alone, for the proof of a report: the very seal alice signed.
    let seal = open_outer(&bob, Some(&kem), &wrap).unwrap();
    assert_eq!((seal.kind, seal.pubkey), (Kind::Seal, alice.public_key()));
    assert!(seal.verify().is_ok());
}

#[test]
fn without_a_key_of_the_receiver_the_wrap_is_the_one_of_nip59() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let sent = rumor(&alice, &bob.public_key(), "as it always was");
    let extra = vec![Tag::parse(["silent", "1"]).unwrap()];
    let wrap = gift_wrap(&alice, &bob.public_key(), None, sent.clone(), extra).unwrap();
    assert!(!is_hybrid(&wrap.content));
    assert!(wrap.content.starts_with('A'), "NIP-44 v2: the first byte is 0x02");
    // The outside is what nostr's builder makes: the extra tags, then `p`.
    let tags: Vec<Vec<String>> = wrap.tags.iter().map(|t| t.clone().to_vec()).collect();
    assert_eq!(tags, vec![vec!["silent".to_string(), "1".into()], vec!["p".into(), bob.public_key().to_hex()]]);
    let now = Timestamp::now().as_secs();
    assert!(wrap.created_at.as_secs() <= now && wrap.created_at.as_secs() + TWEAK_SECS >= now);
    assert_ne!(wrap.pubkey, alice.public_key(), "a one-time key signs the outside");

    // A client that knows nothing of the layer opens it.
    let theirs = UnwrappedGift::from_gift_wrap(&bob, &wrap).expect("nostr's own unwrap");
    assert_eq!((theirs.sender, theirs.rumor.id), (alice.public_key(), sent.id));
    // And so does this crate, with or without a key of its own.
    for kem in [None, Some(kem_of(1))] {
        let opened = open(&bob, kem.as_ref(), &wrap).unwrap();
        assert!(!opened.hybrid);
        assert_eq!((opened.sender, opened.rumor.id), (alice.public_key(), sent.id));
    }
    assert!(matches!(open(&Keys::generate(), None, &wrap), Err(Unopened::Refused(_))));
}

#[test]
fn a_wrap_of_another_client_opens_as_before() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let sent = rumor(&alice, &bob.public_key(), "from a client without the layer");
    let seal = nostr::nips::nip59::GiftWrapSealBuilder::new(sent.clone(), bob.public_key()).finalize(&alice).unwrap();
    let once = Keys::generate();
    let content = nip44::encrypt(once.secret_key(), &bob.public_key(), seal.as_json(), nip44::Version::V2).unwrap();
    let wrap = EventBuilder::new(Kind::GiftWrap, content).tag(Tag::public_key(bob.public_key())).finalize(&once).unwrap();
    for kem in [None, Some(kem_of(1))] {
        let opened = open(&bob, kem.as_ref(), &wrap).unwrap();
        assert!(!opened.hybrid);
        assert_eq!((opened.sender, opened.rumor.id), (alice.public_key(), sent.id));
    }
}

#[test]
fn the_hybrid_layer_costs_1452_characters_and_changes_nothing_else() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    assert_eq!(HYBRID_OVERHEAD_CHARS, 1452);
    for len in [1usize, 100, 5_000, 32 * 1024] {
        let text = "x".repeat(len);
        let classic = gift_wrap(&alice, &bob.public_key(), None, rumor(&alice, &bob.public_key(), &text), vec![]).unwrap();
        let hybrid = gift_wrap(&alice, &bob.public_key(), Some(kem.public_key()), rumor(&alice, &bob.public_key(), &text), vec![]).unwrap();
        assert_eq!(hybrid.content.len(), classic.content.len() + HYBRID_OVERHEAD_CHARS, "a text of {len} bytes");
        assert_eq!(hybrid.tags, classic.tags);
        assert_eq!(hybrid.kind, classic.kind);
    }
}

/// A stand-in seal whose JSON is `want` bytes: its content is padded.
fn seal_of_len(author: &Keys, want: usize) -> Event {
    let base = EventBuilder::new(Kind::Seal, "").finalize(author).unwrap().as_json().len();
    let seal = EventBuilder::new(Kind::Seal, "A".repeat(want - base)).finalize(author).unwrap();
    assert_eq!(seal.as_json().len(), want);
    seal
}

/// What a wrap holds is the JSON of the seal, and both forms hold the
/// same: 81920 bytes, the most whose wrap is an event a relay takes. One
/// byte more is refused in both — never one form in place of the other.
#[test]
fn both_forms_hold_a_seal_of_81920_bytes_and_neither_one_byte_more() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    assert_eq!((MAX_EVENT_BYTES, MAX_SEAL_BYTES), (131_072, 81_920));
    assert_eq!(MAX_SEAL_BYTES, veydan_pq::wrap::MAX_PLAINTEXT);
    let tags = || vec![Tag::public_key(bob.public_key())];
    let wrap = |seal: &Event, kem: Option<&KemPublicKey>| outer(&Keys::generate(), &bob.public_key(), kem, seal, Kind::GiftWrap, tags(), Timestamp::now());

    let largest = seal_of_len(&alice, MAX_SEAL_BYTES);
    let classic = wrap(&largest, None).unwrap();
    let hybrid = wrap(&largest, Some(kem.public_key())).unwrap();
    assert_eq!(classic.content.len(), 109_324);
    assert_eq!(hybrid.content.len(), 110_776);
    assert_eq!(hybrid.content.len(), classic.content.len() + HYBRID_OVERHEAD_CHARS);
    assert!(!is_hybrid(&classic.content) && is_hybrid(&hybrid.content));
    // The whole events, as a relay weighs them: some 111 KB of 128 KiB.
    for event in [&classic, &hybrid] {
        let bytes = event.as_json().len();
        assert!((109_000..112_000).contains(&bytes) && bytes <= MAX_EVENT_BYTES, "{bytes}");
    }
    // Each opens to the very seal, the NIP-44 one for a client without
    // the layer too.
    assert_eq!(open_outer(&bob, Some(&kem), &hybrid).unwrap(), largest);
    assert_eq!(open_outer(&bob, None, &classic).unwrap(), largest);
    assert_eq!(nip44::decrypt(bob.secret_key(), &classic.pubkey, &classic.content).unwrap(), largest.as_json());
    assert_eq!(open_outer(&bob, None, &hybrid).unwrap_err(), Unopened::Sealed);

    // The seals the hybrid form did not hold before the extended length
    // (over 65535 bytes) and the NIP-44 form did: now both.
    for len in [65_535, 65_536, 65_537, 70_000, MAX_SEAL_BYTES - 1] {
        let seal = seal_of_len(&alice, len);
        let classic = wrap(&seal, None).unwrap();
        let hybrid = wrap(&seal, Some(kem.public_key())).unwrap();
        assert_eq!(hybrid.content.len(), classic.content.len() + HYBRID_OVERHEAD_CHARS, "{len}");
        assert_eq!(open_outer(&bob, Some(&kem), &hybrid).unwrap(), seal, "{len}");
        assert_eq!(open_outer(&bob, None, &classic).unwrap(), seal, "{len}");
    }

    // One byte more: refused with a key and without. NIP-44 would make
    // of it a content of 131168 characters, more than a whole event,
    // which a relay answers `invalid: event too large`.
    let over = seal_of_len(&alice, MAX_SEAL_BYTES + 1);
    for to in [None, Some(kem.public_key())] {
        let refused = wrap(&over, to).unwrap_err();
        assert!(matches!(refused, SealError::TooLong(n) if n == MAX_SEAL_BYTES + 1), "{refused}");
    }
    let content = nip44::encrypt(Keys::generate().secret_key(), &bob.public_key(), over.as_json(), nip44::Version::V2).unwrap();
    assert_eq!(content.len(), 131_168);
    assert!(content.len() > MAX_EVENT_BYTES, "so nothing that fits an event is refused");
}

/// The rule is of the event: a seal within its bound under tags that
/// make the event too large is refused the same way, in both forms.
#[test]
fn a_wrap_whose_event_would_be_over_the_limit_of_a_relay_is_not_built() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    let largest = seal_of_len(&alice, MAX_SEAL_BYTES);
    let tags = |extra: usize| {
        let mut tags = vec![Tag::public_key(bob.public_key())];
        tags.extend((0..extra).map(|i| Tag::parse(["x".to_string(), format!("{i:0>1000}")]).unwrap()));
        tags
    };
    for to in [None, Some(kem.public_key())] {
        // Eighteen tags of a kilobyte still fit beside the largest seal.
        let fits = outer(&Keys::generate(), &bob.public_key(), to, &largest, Kind::GiftWrap, tags(18), Timestamp::now()).unwrap();
        assert!(fits.as_json().len() <= MAX_EVENT_BYTES);
        // Twenty-two do not.
        let refused = outer(&Keys::generate(), &bob.public_key(), to, &largest, Kind::GiftWrap, tags(22), Timestamp::now()).unwrap_err();
        assert!(matches!(refused, SealError::TooLong(n) if n == MAX_SEAL_BYTES), "{refused}");
    }
    // The very edge, for one form: the last event that fits and the first
    // that does not differ by one character of a tag.
    let edge = |value: usize| {
        let tags = vec![Tag::public_key(bob.public_key()), Tag::parse(["x".to_string(), "v".repeat(value)]).unwrap()];
        outer(&Keys::generate(), &bob.public_key(), None, &largest, Kind::GiftWrap, tags, Timestamp::from_secs(1_800_000_000))
    };
    let base = edge(1).unwrap().as_json().len();
    let room = MAX_EVENT_BYTES - base;
    assert_eq!(edge(1 + room).unwrap().as_json().len(), MAX_EVENT_BYTES);
    assert!(matches!(edge(2 + room), Err(SealError::TooLong(_))));
}

/// The size of a message is the size of its rumor: the JSON of a rumor
/// of 57344 bytes is the largest whose seal a wrap holds, in either form.
#[test]
fn the_largest_rumor_is_57344_bytes_in_both_forms() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    assert_eq!(MAX_RUMOR_BYTES, 57_344);
    let rumor_of_len = |want: usize| {
        let base = rumor(&alice, &bob.public_key(), "").as_json().len();
        let r = rumor(&alice, &bob.public_key(), &"r".repeat(want - base));
        assert_eq!(r.as_json().len(), want);
        r
    };
    for to in [None, Some(kem.public_key())] {
        let sent = rumor_of_len(MAX_RUMOR_BYTES);
        let seal = seal_of(&alice, &bob.public_key(), sent.clone()).unwrap();
        assert!((76_000..78_000).contains(&seal.as_json().len()), "{}", seal.as_json().len());
        let wrap = gift_wrap(&alice, &bob.public_key(), to, sent.clone(), vec![Tag::parse(["silent", "1"]).unwrap()]).unwrap();
        let bytes = wrap.as_json().len();
        assert!((102_000..112_000).contains(&bytes), "{bytes}");
        let opened = open(&bob, Some(&kem), &wrap).unwrap();
        assert_eq!((opened.hybrid, opened.rumor.id), (to.is_some(), sent.id));
        assert_eq!(opened.rumor.content.len(), sent.content.len());

        let over = rumor_of_len(MAX_RUMOR_BYTES + 1);
        let seal = seal_of(&alice, &bob.public_key(), over.clone()).unwrap();
        assert!(seal.as_json().len() > MAX_SEAL_BYTES, "{}", seal.as_json().len());
        let refused = gift_wrap(&alice, &bob.public_key(), to, over, vec![]).unwrap_err();
        assert!(matches!(refused, SealError::TooLong(n) if n > MAX_SEAL_BYTES), "{refused}");
    }
}

#[test]
fn junk_framed_as_hybrid_waits_and_junk_that_is_not_is_refused() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    let wrap = gift_wrap(&alice, &bob.public_key(), Some(kem.public_key()), rumor(&alice, &bob.public_key(), "hi"), vec![]).unwrap();

    // A content changed under the signature: the signature does not hold.
    // (The last character is one of the mac, any of the 64: another one.)
    let mut forged = serde_json::to_value(&wrap).unwrap();
    let other = if wrap.content.ends_with('A') { 'B' } else { 'A' };
    forged["content"] = serde_json::Value::String(format!("{}{other}", &wrap.content[..wrap.content.len() - 1]));
    let forged: Event = serde_json::from_value(forged).unwrap();
    assert_eq!(open(&bob, Some(&kem), &forged).unwrap_err(), Unopened::Refused("the signature of the wrap does not hold"));

    // The same bytes signed by another one-time key, and a garbled copy
    // signed anew: framed as hybrid, opened by nothing. Not told from a
    // wrap to another key of mine, so they wait — and never panic.
    let moved = resigned(&wrap, wrap.content.clone());
    assert_eq!(open(&bob, Some(&kem), &moved).unwrap_err(), Unopened::Sealed);
    let mut garbled = wrap.content.clone().into_bytes();
    let middle = garbled.len() / 2;
    garbled[middle] = if garbled[middle] == b'A' { b'B' } else { b'A' };
    let garbled = resigned(&wrap, String::from_utf8(garbled).unwrap());
    assert!(is_hybrid(&garbled.content));
    assert_eq!(open(&bob, Some(&kem), &garbled).unwrap_err(), Unopened::Sealed);
    assert_eq!(open(&bob, None, &garbled).unwrap_err(), Unopened::Sealed);

    // Cut short of the frame it is no hybrid content, and no NIP-44 either.
    for cut in [0usize, 1, 40, 1_000] {
        let short = resigned(&wrap, wrap.content[..cut].to_string());
        assert!(!is_hybrid(&short.content), "{cut}");
        assert!(matches!(open(&bob, Some(&kem), &short), Err(Unopened::Refused(_))), "{cut}");
    }
    // Not base64 at all, of the length of a real one.
    let noise = resigned(&wrap, "U".to_string() + &"!".repeat(wrap.content.len() - 1));
    assert!(matches!(open(&bob, Some(&kem), &noise), Err(Unopened::Refused(_) | Unopened::Sealed)));

    // A wrap to another account, opened by somebody who holds a secret too.
    let carol = Keys::generate();
    assert_eq!(open(&carol, Some(&kem_of(3)), &wrap).unwrap_err(), Unopened::Sealed);
}

#[test]
fn what_is_inside_must_be_a_signed_seal_whose_signer_wrote_the_rumor() {
    let (alice, bob, mallory) = (Keys::generate(), Keys::generate(), Keys::generate());
    let kem = kem_of(1);
    let tags = || vec![Tag::public_key(bob.public_key())];
    for to in [None, Some(kem.public_key())] {
        // A signed event that is no seal.
        let note = EventBuilder::new(Kind::TextNote, "not a seal").finalize(&alice).unwrap();
        let wrap = outer(&Keys::generate(), &bob.public_key(), to, &note, Kind::GiftWrap, tags(), Timestamp::now()).unwrap();
        assert_eq!(open(&bob, Some(&kem), &wrap).unwrap_err(), Unopened::Refused("not a seal"));
        // A seal by mallory around a rumor that names alice as its author.
        let seal = seal_of(&mallory, &bob.public_key(), rumor(&alice, &bob.public_key(), "not hers")).unwrap();
        let wrap = outer(&Keys::generate(), &bob.public_key(), to, &seal, Kind::GiftWrap, tags(), Timestamp::now()).unwrap();
        assert_eq!(open(&bob, Some(&kem), &wrap).unwrap_err(), Unopened::Refused("rumor author does not match seal signer"));
        // A seal whose signature was cut off.
        let seal = seal_of(&alice, &bob.public_key(), rumor(&alice, &bob.public_key(), "hers")).unwrap();
        let mut unsigned = serde_json::to_value(&seal).unwrap();
        unsigned["sig"] = serde_json::Value::String("00".repeat(64));
        let content = match to {
            Some(kem) => {
                let once = Keys::generate();
                let content = veydan_pq::wrap::seal(once.secret_key(), &bob.public_key().xonly().unwrap(), kem, &unsigned.to_string()).unwrap();
                EventBuilder::new(Kind::GiftWrap, content).tags(tags()).finalize(&once).unwrap()
            }
            None => {
                let once = Keys::generate();
                let content = nip44::encrypt(once.secret_key(), &bob.public_key(), unsigned.to_string(), nip44::Version::V2).unwrap();
                EventBuilder::new(Kind::GiftWrap, content).tags(tags()).finalize(&once).unwrap()
            }
        };
        assert_eq!(open(&bob, Some(&kem), &content).unwrap_err(), Unopened::Refused("the signature of the seal does not hold"));
    }
}

#[test]
fn a_wrap_under_another_kind_opens_only_as_that_kind() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let typing = Kind::from(21059u16);
    let mut r = EventBuilder::new(Kind::from(10014u16), "").tag(Tag::public_key(bob.public_key())).finalize_unsigned(alice.public_key());
    r.ensure_id();
    let seal = seal_of(&alice, &bob.public_key(), r).unwrap();
    let wrap = outer(&Keys::generate(), &bob.public_key(), None, &seal, typing, vec![Tag::public_key(bob.public_key())], Timestamp::now()).unwrap();
    assert!(!is_hybrid(&wrap.content));
    assert_eq!(open_kind(&bob, None, &wrap, 21059).unwrap().sender, alice.public_key());
    assert_eq!(open(&bob, None, &wrap).unwrap_err(), Unopened::Refused("not a wrap of this kind"));
}

#[test]
fn the_slot_names_the_key_by_its_generation_and_its_public_half() {
    let slot = PqSlot::default();
    assert!(slot.get().is_none() && slot.tag().is_none());
    let shared = slot.clone();
    slot.set(Some(Held::new(kem_of(1), 1)));
    let first = shared.tag().expect("the clone sees it");
    assert!(first.starts_with("1:") && first.len() == 2 + 16, "{first}");
    assert_eq!(Held::new(kem_of(1), 1).tag, first, "the same key, the same name");
    assert_ne!(Held::new(kem_of(1), 2).tag, first, "another generation");
    assert_ne!(Held::new(kem_of(2), 1).tag, first, "another key");
    slot.set(None);
    assert!(shared.get().is_none());
}

const GOLDEN: &str = include_str!("../golden/hybrid-wrap-v1.json");

/// Decision D21: a wrap sealed to the key of an earlier generation opens
/// with the keys a device kept of it, after the key of now; the keys are
/// for opening alone, and when none opens the answer is the one answer.
#[test]
fn a_wrap_sealed_to_an_earlier_key_opens_with_what_the_device_kept_of_it() {
    let (alice, bob) = (Keys::generate(), Keys::generate());
    let sent = rumor(&alice, &bob.public_key(), "sealed before the secret changed");
    let to_first = gift_wrap(&alice, &bob.public_key(), Some(kem_of(1).public_key()), sent.clone(), vec![]).unwrap();
    let to_second = gift_wrap(&alice, &bob.public_key(), Some(kem_of(2).public_key()), sent.clone(), vec![]).unwrap();
    let to_third = gift_wrap(&alice, &bob.public_key(), Some(kem_of(3).public_key()), sent.clone(), vec![]).unwrap();

    // The secret of now alone: what was sealed to the one before waits.
    let now = Held::new(kem_of(3), 3);
    assert_eq!(open(&bob, now.kems(), &to_first).unwrap_err(), Unopened::Sealed);
    assert_eq!(open(&bob, Kems::of(Some(&now)), &to_third).unwrap().rumor.id, sent.id);

    // With the two before it: each of the three opens, by `open`, by
    // `open_kind` and as far as the seal.
    let held = Held::with_earlier(kem_of(3), 3, vec![(kem_of(2), 2), (kem_of(1), 1)]);
    for (wrap, earlier) in [(&to_first, true), (&to_second, true), (&to_third, false)] {
        let opened = open(&bob, held.kems(), wrap).unwrap();
        assert!(opened.hybrid);
        assert_eq!(opened.earlier, earlier, "the wrap says whether a key of before opened it");
        assert_eq!((opened.sender, opened.rumor.id), (alice.public_key(), sent.id));
        assert_eq!(open_kind(&bob, Kems::of(Some(&held)), wrap, KIND_GIFT_WRAP).unwrap().rumor.id, sent.id);
        assert_eq!(open_outer(&bob, held.kems(), wrap).unwrap().pubkey, alice.public_key());
    }
    // A key that is none of them, junk under the frame, another nsec:
    // the same answer, however many keys were tried.
    let other = gift_wrap(&alice, &bob.public_key(), Some(kem_of(9).public_key()), sent.clone(), vec![]).unwrap();
    assert_eq!(open(&bob, held.kems(), &other).unwrap_err(), Unopened::Sealed);
    assert_eq!(open(&Keys::generate(), held.kems(), &to_first).unwrap_err(), Unopened::Sealed);
    // No key at all.
    assert_eq!(open(&bob, Kems::of(None), &to_first).unwrap_err(), Unopened::Sealed);
    assert!(Kems::of(None).is_empty() && Kems::NONE.iter().next().is_none());
    assert_eq!(held.kems().iter().count(), 3);
    // A NIP-44 wrap opens whatever is held.
    let classic = gift_wrap(&alice, &bob.public_key(), None, sent.clone(), vec![]).unwrap();
    let opened = open(&bob, held.kems(), &classic).unwrap();
    assert!(!opened.hybrid && !opened.earlier);
    // The keys of before with no key of now (none such is held today):
    // whatever opens is a key of before.
    let only_before = Kems { current: None, earlier: std::slice::from_ref(&held.earlier[1]), replaced: &[] };
    assert!(open(&bob, only_before, &to_first).unwrap().earlier);

    // What names the keys held names every one of them, the key of now
    // first: any change of the set is another name.
    assert_eq!(Held::new(kem_of(3), 3).tag, now.tag);
    assert_eq!(held.tag, format!("{}+{}+{}", now.tag, Held::new(kem_of(2), 2).tag, Held::new(kem_of(1), 1).tag));
    assert_ne!(Held::with_earlier(kem_of(3), 3, vec![(kem_of(2), 2)]).tag, held.tag);
    let slot = PqSlot::default();
    slot.set(Some(Held::with_earlier(kem_of(3), 3, vec![(kem_of(2), 2), (kem_of(1), 1)])));
    assert_eq!(slot.tag(), Some(held.tag.clone()));
}

fn golden_keys() -> (Keys, Keys, KemSecret) {
    let key = |label: &str| Keys::new(SecretKey::from_slice(&labelled(label)).unwrap());
    (
        key("veydan giftwrap golden v1: the author"),
        key("veydan giftwrap golden v1: the receiver"),
        AccountSecret::from_bytes(labelled("veydan giftwrap golden v1: the pqs of the receiver")).kem(),
    )
}

/// A hybrid wrap made once and kept: what a later version of this code, of
/// `veydan-pq` or of `nostr` must still open. The keys are made of labels
/// (see `golden_keys`), so the file holds an event and nothing secret.
#[test]
fn the_golden_hybrid_wrap_opens_to_its_rumor() {
    let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
    let (author, receiver, kem) = golden_keys();
    assert_eq!(golden["receiver_pubkey"], receiver.public_key().to_hex());
    assert_eq!(golden["kem_public_base64_sha256"], hex::encode(Sha256::digest(kem.public_key().to_base64().as_bytes())));
    let wrap: Event = serde_json::from_value(golden["wrap"].clone()).unwrap();
    assert_eq!(wrap.kind, Kind::GiftWrap);
    assert!(is_hybrid(&wrap.content));
    assert_eq!(wrap.content.len() as u64, golden["content_chars"].as_u64().unwrap());
    assert_eq!(open(&receiver, None, &wrap).unwrap_err(), Unopened::Sealed);
    assert!(UnwrappedGift::from_gift_wrap(&receiver, &wrap).is_err());
    let opened = open(&receiver, Some(&kem), &wrap).unwrap();
    assert!(opened.hybrid);
    assert_eq!(opened.sender, author.public_key());
    assert_eq!(opened.sender.to_hex(), golden["sender_pubkey"]);
    assert_eq!(opened.rumor.compute_id().to_hex(), golden["rumor_id"]);
    assert_eq!(opened.rumor.kind.as_u16() as u64, golden["rumor_kind"].as_u64().unwrap());
    assert_eq!(opened.rumor.content, golden["rumor_content"]);
    assert_eq!(opened.rumor.created_at.as_secs(), golden["rumor_created_at"].as_u64().unwrap());
}

/// Writes the golden wrap anew. By hand, on a change of the format only:
///   cargo test --manifest-path crates/messenger/Cargo.toml -p messenger-giftwrap write_the_golden -- --ignored
#[test]
#[ignore = "writes golden/hybrid-wrap-v1.json; run by hand on a format change"]
fn write_the_golden_hybrid_wrap() {
    let (author, receiver, kem) = golden_keys();
    let content = r#"{"t":"text","text":"The golden message of the hybrid wrap."}"#;
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, content)
        .tag(Tag::public_key(receiver.public_key()))
        .custom_created_at(Timestamp::from_secs(1_796_000_000))
        .finalize_unsigned(author.public_key());
    rumor.ensure_id();
    let wrap = gift_wrap(&author, &receiver.public_key(), Some(kem.public_key()), rumor.clone(), vec![Tag::parse(["silent", "1"]).unwrap()]).unwrap();
    let golden = serde_json::json!({
        "note": "A hybrid gift wrap (kind 1059, outer layer veydan_pq::wrap, first byte 0x50) made once by messenger-giftwrap. The keys of the author and of the receiver and the post-quantum secret of the receiver are sha256 of the labels in src/tests.rs (golden_keys): nothing here is secret. Changes only with the format. Regenerate: cargo test --manifest-path crates/messenger/Cargo.toml -p messenger-giftwrap write_the_golden -- --ignored",
        "sender_pubkey": author.public_key().to_hex(),
        "receiver_pubkey": receiver.public_key().to_hex(),
        "kem_public_base64_sha256": hex::encode(Sha256::digest(kem.public_key().to_base64().as_bytes())),
        "rumor_id": rumor.compute_id().to_hex(),
        "rumor_kind": 14,
        "rumor_created_at": 1_796_000_000u64,
        "rumor_content": content,
        "content_chars": wrap.content.len(),
        "wrap": wrap,
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/hybrid-wrap-v1.json");
    std::fs::write(path, serde_json::to_string_pretty(&golden).unwrap() + "\n").unwrap();
}
